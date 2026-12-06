from __future__ import annotations

import json
from collections.abc import Callable, Mapping
from pathlib import Path
from typing import Annotated, Any, Literal

from pydantic import Field, model_validator

from .budget import B06ConflictError
from .contracts import canonical_sha256
from .config import (
    MAX_CONTEXT_WINDOW_TOKENS,
    MAX_TECHNICAL_SLOT_VALUE,
    MIN_CONTEXT_WINDOW_TOKENS,
    MODEL_ROLES,
    SETTING_EFFECTS,
    ConfigError,
    LegacyRouteResolver,
    SettingEffectCategory,
    StrictConfigModel,
    WorkbenchV2Settings,
    atomic_write_json,
    migrate_legacy_settings,
    path_lock,
    read_json_object,
    validate_json_value,
)
from .identity_contracts import SHA256_PATTERN
from .model_options import (
    BUNDLED_APPROVAL_MODEL_REF,
    ModelOptionCatalog,
    ModelOptionError,
    PublicModelOptionCatalog,
    ResolvedModelOption,
)
from .name_catalog import NameCatalog, NameCatalogHealth


CONTROL_SETTINGS_SCHEMA_VERSION: Literal["2.0"] = "2.0"
CONTROL_SETTINGS_AUTHORITY_KIND: Literal[
    "workbench_control_settings_authority"
] = "workbench_control_settings_authority"
MAX_SETTINGS_APPLY_RECEIPTS = 4_096
_ModelChoice = Literal["default_main_model_ref", "default_approval_model_ref", "role_default_model_refs", "allowed_child_model_refs"]
_MODEL_CHOICE_FIELDS: tuple[_ModelChoice, ...] = (
    "default_main_model_ref", "default_approval_model_ref", "role_default_model_refs", "allowed_child_model_refs",
)


class ControlSettingsError(ConfigError):
    pass


class SettingsPatchInvalid(ControlSettingsError):
    pass


class SettingsModelUnavailable(ControlSettingsError):
    pass


class SettingsAuthorityExceeded(ControlSettingsError):
    pass


class SettingsRevisionConflict(ControlSettingsError):
    def __init__(self, *, expected_revision: int, current_revision: int) -> None:
        self.expected_revision = expected_revision
        self.current_revision = current_revision
        super().__init__("settings expected revision does not match current revision")


class SettingsIdempotencyConflict(ControlSettingsError):
    def __init__(self, *, command_ref: str) -> None:
        self.command_ref = command_ref
        super().__init__("settings command identity is bound to another request")


class SettingsReceiptCapacityExhausted(ControlSettingsError):
    pass


class SettingChange(StrictConfigModel):
    field_name: str
    effect_category: SettingEffectCategory


class SettingsApplyReceipt(StrictConfigModel):
    schema_version: Literal["2.0"] = CONTROL_SETTINGS_SCHEMA_VERSION
    expected_revision: int = Field(ge=1, strict=True)
    previous_revision: int = Field(ge=1, strict=True)
    settings_revision: int = Field(ge=1, strict=True)
    changes: tuple[SettingChange, ...]

    @property
    def changed(self) -> bool:
        return bool(self.changes)

    @model_validator(mode="after")
    def validate_revision_transition(self) -> "SettingsApplyReceipt":
        if self.expected_revision != self.previous_revision:
            raise ValueError("settings receipt does not bind its CAS revision")
        expected_result = self.previous_revision + (1 if self.changes else 0)
        if self.settings_revision != expected_result:
            raise ValueError("settings receipt revision transition is invalid")
        names = [item.field_name for item in self.changes]
        if len(names) != len(set(names)):
            raise ValueError("settings receipt changes must be unique")
        if any(
            SETTING_EFFECTS.get(item.field_name) is not item.effect_category
            for item in self.changes
        ):
            raise ValueError("settings receipt change boundary is invalid")
        return self


class DurableSettingsApplyReceipt(StrictConfigModel):
    schema_version: Literal["2.0"] = CONTROL_SETTINGS_SCHEMA_VERSION
    command_ref: str = Field(
        min_length=80,
        max_length=80,
        pattern=r"^control-command:[0-9a-f]{64}$",
    )
    request_sha256: str = Field(pattern=SHA256_PATTERN)
    applied_at_unix_ms: int = Field(ge=0, strict=True)
    result: SettingsApplyReceipt


class ControlSettingsAuthorityDocument(StrictConfigModel):
    schema_version: Literal["2.0"] = CONTROL_SETTINGS_SCHEMA_VERSION
    document_kind: Literal["workbench_control_settings_authority"] = (
        CONTROL_SETTINGS_AUTHORITY_KIND
    )
    settings: WorkbenchV2Settings
    canonical_model_choices: dict[_ModelChoice, Annotated[str, Field(pattern=SHA256_PATTERN)]] = Field(
        default_factory=dict, max_length=4, repr=False, exclude_if=lambda value: not value,
    )
    apply_receipts: tuple[DurableSettingsApplyReceipt, ...] = Field(
        default=(),
        max_length=MAX_SETTINGS_APPLY_RECEIPTS,
    )

    @model_validator(mode="after")
    def validate_receipts(self) -> "ControlSettingsAuthorityDocument":
        command_refs = [item.command_ref for item in self.apply_receipts]
        if len(command_refs) != len(set(command_refs)):
            raise ValueError("settings authority contains duplicate command receipts")
        if any(
            item.result.settings_revision > self.settings.revision
            for item in self.apply_receipts
        ):
            raise ValueError("settings receipt is ahead of the authority snapshot")
        return self


class ControlSettingDescriptor(StrictConfigModel):
    field_name: str
    writable: bool
    effect_category: SettingEffectCategory
    default_json: str
    minimum: int | None = Field(default=None, strict=True)
    maximum: int | None = Field(default=None, strict=True)


class ControlSettingsCatalog(StrictConfigModel):
    schema_version: Literal["2.0"] = CONTROL_SETTINGS_SCHEMA_VERSION
    catalog_revision: int = Field(default=1, ge=1, strict=True)
    settings_revision: int = Field(ge=1, strict=True)
    settings: tuple[ControlSettingDescriptor, ...]


class ControlSettingsSnapshot(StrictConfigModel):
    schema_version: Literal["2.0"] = CONTROL_SETTINGS_SCHEMA_VERSION
    settings: WorkbenchV2Settings
    model_options: PublicModelOptionCatalog
    name_catalog: NameCatalogHealth


SettingsValidator = Callable[[WorkbenchV2Settings], None]


class WorkbenchV2SettingsStore:
    """Revisioned settings writer; all user/Beichen control uses this CAS path."""

    def __init__(
        self,
        config_dir: str | Path,
        *,
        legacy_route_resolver: LegacyRouteResolver | None = None,
        require_canonical_model_choices: bool = False,
    ) -> None:
        self.config_dir = Path(config_dir).resolve()
        self.settings_path = self.config_dir / "settings.json"
        self._legacy_route_resolver = legacy_route_resolver
        self._require_canonical_model_choices = require_canonical_model_choices
        self._lock = path_lock(self.settings_path)
        self._awaiting_first_furnace_catalog = False

    def initialize(
        self,
        initial: WorkbenchV2Settings | None = None,
        *,
        _bundled_approval_catalog: ModelOptionCatalog | None = None,
        _awaiting_first_furnace_catalog: bool = False,
    ) -> WorkbenchV2Settings:
        with self._lock:
            if self.settings_path.exists():
                return self.load()
            authority = (
                self._new_authority_with_bundled_reviewer(_bundled_approval_catalog)
                if initial is None and _bundled_approval_catalog is not None
                else self._new_authority(initial or WorkbenchV2Settings())
            )
            self._write_authority(authority)
            self._awaiting_first_furnace_catalog = (
                _awaiting_first_furnace_catalog and initial is None and _bundled_approval_catalog is None
            )
            return self._effective_settings(authority)

    def _finish_bundled_approval_bootstrap(self, catalog: ModelOptionCatalog) -> None:
        """Complete fresh initialization only on its first trusted catalog publication."""
        with self._lock:
            if not self._awaiting_first_furnace_catalog:
                return
            self._awaiting_first_furnace_catalog = False
            authority = self._load_authority()
            # Even an explicit null at r1 leaves a receipt. Never backfill a
            # control authority that has accepted an owner's settings command.
            if authority != self._new_authority(WorkbenchV2Settings()):
                return
            seeded = self._new_authority_with_bundled_reviewer(catalog)
            if seeded.settings.default_approval_model_ref is not None:
                self._write_authority(seeded.model_copy(update={
                    "settings": seeded.settings.model_copy(update={"revision": authority.settings.revision + 1}),
                }))

    @staticmethod
    def _new_authority_with_bundled_reviewer(catalog: ModelOptionCatalog) -> ControlSettingsAuthorityDocument:
        from .approval_review import require_approval_model

        reference = BUNDLED_APPROVAL_MODEL_REF
        try:
            require_approval_model(catalog, reference)
        except ModelOptionError:
            return WorkbenchV2SettingsStore._new_authority(WorkbenchV2Settings())
        return ControlSettingsAuthorityDocument(
            settings=WorkbenchV2Settings(default_approval_model_ref=reference),
            canonical_model_choices={"default_approval_model_ref": canonical_sha256(reference)},
        )

    def load(self) -> WorkbenchV2Settings:
        if not self.settings_path.exists():
            raise ControlSettingsError("Workbench v2 settings are not initialized")
        return self._effective_settings(self._load_authority())

    def _effective_settings(self, authority: ControlSettingsAuthorityDocument) -> WorkbenchV2Settings:
        stored = authority.settings
        if not self._require_canonical_model_choices:
            return stored
        # A matching logical ID alone cannot carry the authority of a retired
        # private channel. Project old values without rewriting them on load.
        defaults = WorkbenchV2Settings()
        projected = stored.model_dump(mode="json")
        return stored.model_copy(update={
            field: getattr(defaults, field) for field in _MODEL_CHOICE_FIELDS
            if authority.canonical_model_choices.get(field) != canonical_sha256(projected.get(field))
        })

    def apply_patch(
        self,
        patch: Mapping[str, Any],
        *,
        expected_revision: int,
        validator: SettingsValidator | None = None,
    ) -> tuple[WorkbenchV2Settings, SettingsApplyReceipt]:
        self._validate_patch_input(patch, expected_revision=expected_revision)

        with self._lock:
            authority = self._load_authority()
            current = authority.settings
            if current.revision != expected_revision:
                raise SettingsRevisionConflict(
                    expected_revision=expected_revision,
                    current_revision=current.revision,
                )
            replacement, receipt = self._materialize_patch(
                authority,
                patch,
                expected_revision=expected_revision,
                validator=validator,
            )
            if receipt.changed:
                self._write_authority(replacement)
            return self._effective_settings(replacement), receipt

    def apply_control_patch(
        self,
        patch: Mapping[str, Any],
        *,
        expected_revision: int,
        command_ref: str,
        request_sha256: str,
        applied_at_unix_ms: int,
        validator: SettingsValidator | None = None,
    ) -> tuple[WorkbenchV2Settings, DurableSettingsApplyReceipt, bool]:
        if (
            type(command_ref) is not str
            or len(command_ref) != 80
            or not command_ref.startswith("control-command:")
        ):
            raise ControlSettingsError("settings command reference is invalid")
        if (
            type(request_sha256) is not str
            or len(request_sha256) != 64
            or any(character not in "0123456789abcdef" for character in request_sha256)
        ):
            raise ControlSettingsError("settings request digest is invalid")
        if type(applied_at_unix_ms) is not int or applied_at_unix_ms < 0:
            raise ControlSettingsError("settings command time is invalid")
        self._validate_patch_input(patch, expected_revision=expected_revision)

        with self._lock:
            authority = self._load_authority()
            for receipt in authority.apply_receipts:
                if receipt.command_ref != command_ref:
                    continue
                if receipt.request_sha256 != request_sha256:
                    raise SettingsIdempotencyConflict(command_ref=command_ref)
                return self._effective_settings(authority), receipt, True
            if len(authority.apply_receipts) >= MAX_SETTINGS_APPLY_RECEIPTS:
                raise SettingsReceiptCapacityExhausted(
                    "settings apply receipt capacity is exhausted"
                )

            current = authority.settings
            if current.revision != expected_revision:
                raise SettingsRevisionConflict(
                    expected_revision=expected_revision,
                    current_revision=current.revision,
                )
            replacement, result = self._materialize_patch(
                authority,
                patch,
                expected_revision=expected_revision,
                validator=validator,
            )
            durable = DurableSettingsApplyReceipt(
                command_ref=command_ref,
                request_sha256=request_sha256,
                applied_at_unix_ms=applied_at_unix_ms,
                result=result,
            )
            self._write_authority(
                replacement.model_copy(
                    update={
                        "apply_receipts": (*authority.apply_receipts, durable),
                    }
                )
            )
            return self._effective_settings(replacement), durable, False

    def _validate_patch_input(
        self,
        patch: Mapping[str, Any],
        *,
        expected_revision: int,
    ) -> None:
        if type(expected_revision) is not int or expected_revision < 1:
            raise SettingsPatchInvalid("expected_revision must be a positive integer")
        if not isinstance(patch, Mapping):
            raise SettingsPatchInvalid("settings patch must be an object")
        unknown = set(patch) - set(SETTING_EFFECTS)
        if unknown:
            raise SettingsPatchInvalid("unknown Workbench v2 settings")

    def _materialize_patch(
        self,
        authority: ControlSettingsAuthorityDocument,
        patch: Mapping[str, Any],
        *,
        expected_revision: int,
        validator: SettingsValidator | None,
    ) -> tuple[ControlSettingsAuthorityDocument, SettingsApplyReceipt]:
        current = self._effective_settings(authority)
        candidate_payload = current.model_dump(mode="json")
        candidate_payload.update(dict(patch))
        candidate_payload["revision"] = current.revision + 1
        try:
            candidate = validate_json_value(WorkbenchV2Settings, candidate_payload)
        except ConfigError as error:
            raise SettingsPatchInvalid("Workbench settings patch is invalid") from error
        changed_fields = tuple(
            field
            for field in SETTING_EFFECTS
            if field in patch and (
                getattr(current, field) != getattr(candidate, field)
                or getattr(authority.settings, field) != getattr(candidate, field)
            )
        )
        replacement = authority
        if changed_fields:
            if validator is not None:
                validator(candidate)
            # Copy only the explicit patch into durable state. Dormant legacy
            # refs (and prior receipts) survive unrelated settings changes.
            persisted = authority.settings.model_copy(update={
                "revision": candidate.revision, **{field: getattr(candidate, field) for field in changed_fields},
            })
            choices = dict(authority.canonical_model_choices)
            validated_choices = candidate.model_dump(mode="json")
            for field in _MODEL_CHOICE_FIELDS:
                if field not in changed_fields:
                    continue
                if self._require_canonical_model_choices and validator is not None:
                    choices[field] = canonical_sha256(validated_choices.get(field))
                else:
                    choices.pop(field, None)
            replacement = authority.model_copy(update={"settings": persisted, "canonical_model_choices": choices})
        return replacement, SettingsApplyReceipt(
            expected_revision=expected_revision,
            previous_revision=current.revision,
            settings_revision=replacement.settings.revision,
            changes=tuple(
                SettingChange(
                    field_name=field,
                    effect_category=SETTING_EFFECTS[field],
                )
                for field in changed_fields
            ),
        )

    def _load_authority(self) -> ControlSettingsAuthorityDocument:
        payload = read_json_object(self.settings_path)
        if payload.get("document_kind") == CONTROL_SETTINGS_AUTHORITY_KIND:
            try:
                return validate_json_value(ControlSettingsAuthorityDocument, payload)
            except ConfigError as error:
                raise ControlSettingsError(
                    "Workbench v2 settings authority is invalid"
                ) from error
        if payload.get("schema_version") == "2.0":
            try:
                settings = validate_json_value(WorkbenchV2Settings, payload)
            except ConfigError as error:
                raise ControlSettingsError("Workbench v2 settings are invalid") from error
            return self._new_authority(settings)
        try:
            settings = migrate_legacy_settings(
                payload,
                route_resolver=self._legacy_route_resolver,
            )
        except ConfigError as error:
            raise ControlSettingsError("legacy Workbench settings are invalid") from error
        return self._new_authority(settings)

    @staticmethod
    def _new_authority(settings: WorkbenchV2Settings) -> ControlSettingsAuthorityDocument:
        return ControlSettingsAuthorityDocument(settings=settings)

    def _write_authority(self, authority: ControlSettingsAuthorityDocument) -> None:
        atomic_write_json(self.settings_path, authority.model_dump(mode="json"))


class ControlSettingsService:
    def __init__(
        self,
        store: WorkbenchV2SettingsStore,
        model_options: ModelOptionCatalog,
        name_catalog: NameCatalog,
        *,
        settings_preflight: Callable[[WorkbenchV2Settings], None] | None = None,
    ) -> None:
        if settings_preflight is not None and not callable(settings_preflight):
            raise ControlSettingsError("settings preflight is not callable")
        self._store = store
        self._model_options = model_options
        self._name_catalog = name_catalog
        self._settings_preflight = settings_preflight

    def snapshot(
        self,
        *,
        reserved_name_refs: tuple[str, ...] = (),
    ) -> ControlSettingsSnapshot:
        settings = self._store.load()
        return ControlSettingsSnapshot(
            settings=settings,
            model_options=self._model_options.public_projection(
                settings_revision=settings.revision
            ),
            name_catalog=self._name_catalog.health(
                reserved_name_refs=reserved_name_refs
            ),
        )

    def catalog(self) -> ControlSettingsCatalog:
        settings = self._store.load()
        defaults = WorkbenchV2Settings()
        descriptors = (
            _descriptor("default_main_model_ref", defaults.default_main_model_ref),
            _descriptor("default_approval_model_ref", defaults.default_approval_model_ref),
            _descriptor(
                "role_default_model_refs",
                defaults.role_default_model_refs.model_dump(mode="json"),
            ),
            _descriptor(
                "allowed_child_model_refs",
                list(defaults.allowed_child_model_refs),
            ),
            _descriptor(
                "child_model_selection_policy",
                defaults.child_model_selection_policy.value,
            ),
            _descriptor(
                "default_reasoning_option_ref",
                defaults.default_reasoning_option_ref,
            ),
            _descriptor(
                "active_main_slots",
                defaults.active_main_slots,
                minimum=1,
                maximum=MAX_TECHNICAL_SLOT_VALUE,
            ),
            _descriptor(
                "child_slots_per_main",
                defaults.child_slots_per_main,
                minimum=0,
                maximum=MAX_TECHNICAL_SLOT_VALUE,
            ),
            _descriptor(
                "compression_target_tokens",
                defaults.compression_target_tokens,
                minimum=MIN_CONTEXT_WINDOW_TOKENS,
                maximum=MAX_CONTEXT_WINDOW_TOKENS,
            ),
            _descriptor(
                "agent_name_display_locale",
                defaults.agent_name_display_locale.value,
            ),
        )
        return ControlSettingsCatalog(
            settings_revision=settings.revision,
            settings=descriptors,
        )

    def apply(
        self,
        patch: Mapping[str, Any],
        *,
        expected_revision: int,
    ) -> tuple[ControlSettingsSnapshot, SettingsApplyReceipt]:
        _settings, receipt = self._store.apply_patch(
            patch,
            expected_revision=expected_revision,
            validator=self._validate_settings,
        )
        return self.snapshot(), receipt

    def apply_control(
        self,
        patch: Mapping[str, Any],
        *,
        expected_revision: int,
        command_ref: str,
        request_sha256: str,
        applied_at_unix_ms: int,
    ) -> tuple[DurableSettingsApplyReceipt, bool]:
        _settings, receipt, replayed = self._store.apply_control_patch(
            patch,
            expected_revision=expected_revision,
            command_ref=command_ref,
            request_sha256=request_sha256,
            applied_at_unix_ms=applied_at_unix_ms,
            validator=self._validate_settings,
        )
        return receipt, replayed

    def resolve_main_route(self) -> ResolvedModelOption:
        settings = self._store.load()
        if settings.default_main_model_ref is None:
            raise ControlSettingsError("default MainAgent model is not configured")
        return self._model_options.resolve(
            settings.default_main_model_ref,
            settings_revision=settings.revision,
        )

    def resolve_role_route(self, role: str) -> ResolvedModelOption:
        settings = self._store.load()
        reference = settings.role_default_model_refs.for_role(role)
        if reference is None:
            raise ControlSettingsError("default role model is not configured")
        return self._model_options.resolve(
            reference,
            settings_revision=settings.revision,
        )

    def resolve_child_route(self, model_option_ref: str) -> ResolvedModelOption:
        settings = self._store.load()
        if model_option_ref not in settings.allowed_child_model_refs:
            raise ControlSettingsError("model option is not allowed for ChildAgent")
        return self._model_options.resolve(
            model_option_ref,
            settings_revision=settings.revision,
        )

    def _validate_model_references(self, settings: WorkbenchV2Settings) -> None:
        try:
            if settings.default_main_model_ref is not None:
                self._model_options.ensure_configurable(
                    settings.default_main_model_ref,
                    role="chat",
                )
            if settings.default_approval_model_ref is not None:
                from .approval_review import require_approval_model

                require_approval_model(self._model_options, settings.default_approval_model_ref)
            for role in MODEL_ROLES:
                reference = settings.role_default_model_refs.for_role(role)
                if reference is not None:
                    self._model_options.ensure_configurable(reference, role=role)
            for reference in settings.allowed_child_model_refs:
                self._model_options.ensure_configurable(reference, role="chat")
        except ModelOptionError as error:
            raise SettingsModelUnavailable(
                "settings contain an unavailable logical model option"
            ) from error

    def _validate_settings(self, settings: WorkbenchV2Settings) -> None:
        self._validate_model_references(settings)
        if self._settings_preflight is None:
            return
        try:
            self._settings_preflight(settings)
        except ControlSettingsError:
            raise
        except B06ConflictError as error:
            raise SettingsAuthorityExceeded(
                "settings exceed the sealed Workbench authority"
            ) from error
        except Exception as error:
            raise ControlSettingsError(
                "settings preflight is unavailable"
            ) from error


def _descriptor(
    field_name: str,
    default: Any,
    *,
    minimum: int | None = None,
    maximum: int | None = None,
) -> ControlSettingDescriptor:
    return ControlSettingDescriptor(
        field_name=field_name,
        writable=True,
        effect_category=SETTING_EFFECTS[field_name],
        default_json=json.dumps(
            default,
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
            allow_nan=False,
        ),
        minimum=minimum,
        maximum=maximum,
    )


__all__ = [
    "CONTROL_SETTINGS_SCHEMA_VERSION",
    "CONTROL_SETTINGS_AUTHORITY_KIND",
    "MAX_SETTINGS_APPLY_RECEIPTS",
    "ControlSettingsAuthorityDocument",
    "ControlSettingDescriptor",
    "ControlSettingsCatalog",
    "ControlSettingsError",
    "ControlSettingsService",
    "ControlSettingsSnapshot",
    "DurableSettingsApplyReceipt",
    "SettingChange",
    "SettingsApplyReceipt",
    "SettingsAuthorityExceeded",
    "SettingsIdempotencyConflict",
    "SettingsModelUnavailable",
    "SettingsPatchInvalid",
    "SettingsReceiptCapacityExhausted",
    "SettingsRevisionConflict",
    "WorkbenchV2SettingsStore",
]
