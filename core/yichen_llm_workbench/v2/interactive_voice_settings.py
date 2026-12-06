"""Owner-local Workbench voice preferences; never a Task or Control setting."""

from __future__ import annotations

from collections.abc import Callable
from pathlib import Path
from typing import Annotated, Literal

from pydantic import Field

from .agent_runtime.contracts import InteractiveError
from .config import ConfigError, StrictConfigModel, atomic_write_json, path_lock, read_json_object, validate_json_value
from .identity_contracts import REFERENCE_PATTERN
from .model_options import ModelOptionCatalog, ModelOptionError, PRIVATE_ROUTE_IDENTIFIER_PATTERN


GET_VOICE_SETTINGS = "llm.interactive.voice.settings.get"
SET_VOICE_SETTINGS = "llm.interactive.voice.settings.set"
VOICE_SETTINGS_OPERATIONS = frozenset((GET_VOICE_SETTINGS, SET_VOICE_SETTINGS))
VOICE_ROLES = ("speech_to_text", "text_to_speech")

_MAX_REVISION = (1 << 53) - 1
_Revision = Annotated[int, Field(ge=1, le=_MAX_REVISION)]
_VoiceRole = Literal["speech_to_text", "text_to_speech"]
_ModelRef = Annotated[str, Field(pattern=REFERENCE_PATTERN)]
_RouteId = Annotated[str, Field(pattern=PRIVATE_ROUTE_IDENTIFIER_PATTERN)]


class VoiceSettingsError(InteractiveError):
    def __init__(self, reason: str):
        super().__init__("llm.interactive.voice.settings_" + reason)


class _EnabledRoles(StrictConfigModel):
    speech_to_text: bool
    text_to_speech: bool


class _VoicePreferences(StrictConfigModel):
    enabled: _EnabledRoles
    # Absent means inherit. Explicit null means no model, even when the shared
    # owner has a default or legacy Workbench Control retains a concrete ref.
    model_overrides: dict[_VoiceRole, _ModelRef | None]


class SetVoiceSettings(_VoicePreferences):
    expected_revision: _Revision


class GetVoiceSettings(StrictConfigModel):
    pass


class VoiceSettingsSnapshot(_VoicePreferences):
    schema_version: Literal["1.0"] = "1.0"
    revision: _Revision = 1

    def enabled_for(self, role: str) -> bool:
        return role in VOICE_ROLES and getattr(self.enabled, role)

    def model_ref(self, role: str, legacy: str | None, shared: Callable[[], str | None]) -> str | None:
        if not self.enabled_for(role):
            return None
        if role in self.model_overrides:
            return self.model_overrides[role]
        return legacy if legacy is not None else shared()

    def reply(self, shared_defaults: dict[str, str | None]) -> dict:
        return {**self.model_dump(mode="json"), "shared_model_refs": shared_defaults}


class SharedVoiceDefaults(StrictConfigModel):
    """Only registry pairs from the native role observation, not Beichen switches."""

    speech_to_text: tuple[_RouteId, _RouteId] | None = None
    text_to_speech: tuple[_RouteId, _RouteId] | None = None

    def model_ref(self, role: str, catalog: ModelOptionCatalog | None) -> str | None:
        pair = getattr(self, role) if role in VOICE_ROLES else None
        if pair is None or catalog is None:
            return None
        try:
            ref = catalog.resolve_legacy_route(*pair)
            if ref is not None:
                catalog.ensure_configurable(ref, role=role, require_enabled=False)
            return ref
        except ModelOptionError:
            return None


class VoiceSettingsAuthority:
    def __init__(self, data_root: Path):
        self._path = data_root / "v2_control" / "interactive_voice_settings.json"
        self._lock = path_lock(self._path)

    def snapshot(self) -> VoiceSettingsSnapshot:
        try:
            with self._lock:
                return self._load()
        except (ConfigError, OSError) as error:
            raise VoiceSettingsError("unavailable") from error

    def enabled(self, role: str) -> bool:
        try:
            return self.snapshot().enabled_for(role)
        except VoiceSettingsError:
            return False

    def replace(self, request: SetVoiceSettings, catalog: ModelOptionCatalog | None) -> VoiceSettingsSnapshot:
        try:
            with self._lock:
                current = self._load()
                if request.expected_revision != current.revision:
                    raise VoiceSettingsError("conflict")
                if request.enabled == current.enabled and request.model_overrides == current.model_overrides:
                    return current
                for role, ref in request.model_overrides.items():
                    if ref is not None and current.model_overrides.get(role) != ref:
                        if catalog is None:
                            raise VoiceSettingsError("unavailable")
                        if not catalog.ensure_configurable(ref, role=role).selectable:
                            raise VoiceSettingsError("model_unavailable")
                if current.revision >= _MAX_REVISION:
                    raise VoiceSettingsError("unavailable")
                updated = VoiceSettingsSnapshot(revision=current.revision + 1, enabled=request.enabled,
                                                model_overrides=request.model_overrides)
                atomic_write_json(self._path, updated.model_dump(mode="json"))
                return updated
        except ModelOptionError as error:
            raise VoiceSettingsError("model_unavailable") from error
        except (ConfigError, OSError) as error:
            raise VoiceSettingsError("unavailable") from error

    def _load(self) -> VoiceSettingsSnapshot:
        if not self._path.exists():
            return VoiceSettingsSnapshot(enabled=_EnabledRoles(speech_to_text=False, text_to_speech=False),
                                         model_overrides={})
        return validate_json_value(VoiceSettingsSnapshot, read_json_object(self._path))
