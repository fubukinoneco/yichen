from __future__ import annotations

import json
import hashlib
import os
import tempfile
import threading
from pathlib import Path
from typing import Protocol

from pydantic import ValidationError

from ..contracts import (
    CapabilitySwitches,
    CapabilityKind,
    PersonaState,
    ResolvedWorkMode,
    WorkModeDefinition,
    WorkModeSelectionSource,
)
from ..errors import (
    HUB_PERSONA_STATE_INVALID,
    HUB_PERSONA_STATE_SAVE_FAILED,
    HUB_WORK_MODE_NOT_FOUND,
    HubRuntimeError,
)


def default_persona_state_path() -> Path:
    return (
        Path(__file__).resolve().parents[3]
        / "runtime_state"
        / "beichen_persona.json"
    )


def _default_persona_template_path() -> Path:
    return Path(__file__).with_name("config") / "default_persona.json"


class PersonaStateStore(Protocol):
    def snapshot_with_static_revision(self) -> tuple[PersonaState, str]:
        ...

    def snapshot(self) -> PersonaState:
        ...

    def update_personality(self, content: str) -> PersonaState:
        ...

    def reset_personality(self) -> PersonaState:
        ...

    def list_work_modes(self) -> tuple[WorkModeDefinition, ...]:
        ...

    def resolve_work_mode(
        self,
        scope_key: str,
        requested_mode_id: int | None = None,
    ) -> ResolvedWorkMode:
        ...

    def switch_work_mode(
        self,
        scope_key: str,
        mode_id: int,
        *,
        source: WorkModeSelectionSource,
    ) -> ResolvedWorkMode:
        ...

    def capability_allowed(
        self,
        mode_id: int,
        kind: CapabilityKind,
        capability_name: str,
    ) -> bool:
        ...

    def set_capability_enabled(
        self,
        mode_id: int,
        kind: CapabilityKind,
        capability_name: str,
        enabled: bool,
    ) -> PersonaState:
        ...

    def static_revision(self) -> str:
        ...

    def replace_governed_static_state(
        self,
        state: PersonaState,
        *,
        expected_base_revision: str,
        work_mode_selection: tuple[str, int] | None = None,
    ) -> tuple[PersonaState, bool, str]:
        ...


class JsonPersonaStateStore:
    def __init__(
        self,
        path: str | Path | None = None,
        *,
        max_personality_characters: int = 32768,
        max_work_mode_prompt_characters: int = 32768,
    ) -> None:
        self.path = Path(path or default_persona_state_path()).resolve()
        self._max_personality_characters = max_personality_characters
        self._max_work_mode_prompt_characters = (
            max_work_mode_prompt_characters
        )
        self._lock = threading.RLock()
        self._state = self._load_or_initialize()

    def snapshot(self) -> PersonaState:
        with self._lock:
            return self._state.model_copy(deep=True)

    def snapshot_with_static_revision(self) -> tuple[PersonaState, str]:
        with self._lock:
            return self._state.model_copy(deep=True), _persona_static_revision(self._state)

    def migration_static_snapshot(self) -> tuple[dict[str, object], str]:
        """Static content only; current tool grants and session choices stay local."""
        with self._lock:
            return _persona_static_payload(self._state), _persona_static_revision(self._state)

    def static_revision(self) -> str:
        with self._lock:
            return _persona_static_revision(self._state)

    def governed_history_paths(self) -> tuple[Path, Path]:
        suffix = self.path.suffix or ".json"
        stem = self.path.name[: -len(suffix)] if self.path.suffix else self.path.name
        return (
            self.path.with_name(f"{stem}.previous-1{suffix}"),
            self.path.with_name(f"{stem}.previous-2{suffix}"),
        )

    def replace_governed_static_state(
        self,
        state: PersonaState,
        *,
        expected_base_revision: str,
        work_mode_selection: tuple[str, int] | None = None,
    ) -> tuple[PersonaState, bool, str]:
        """Install governed static content while preserving runtime selections.

        Governed content includes appearance and work-mode definitions. An
        explicitly supplied selection may change one validated scope in the
        same commit; other active selections and capability switches stay intact.
        """

        validated = PersonaState.model_validate(state.model_dump(mode="python"))
        with self._lock:
            current = self._state
            allowed_active = dict(current.active_work_modes)
            if work_mode_selection is not None:
                scope, mode_id = work_mode_selection
                allowed_active[scope] = mode_id
            if validated.active_work_modes != allowed_active:
                raise ValueError("persona.active_work_modes_change_forbidden")
            current_modes = {mode.mode_id: mode for mode in current.work_modes}
            target_modes = {mode.mode_id: mode for mode in validated.work_modes}
            for mode_id in current_modes.keys() & target_modes.keys():
                current_mode = current_modes[mode_id]
                target_mode = target_modes[mode_id]
                if (
                    target_mode.tools != current_mode.tools
                    or target_mode.plugins != current_mode.plugins
                    or target_mode.skills != current_mode.skills
                ):
                    raise ValueError("persona.capability_switch_change_forbidden")
            defaults = CapabilitySwitches()
            for mode_id in target_modes.keys() - current_modes.keys():
                target_mode = target_modes[mode_id]
                if (
                    target_mode.tools != defaults
                    or target_mode.plugins != defaults
                    or target_mode.skills != defaults
                ):
                    raise ValueError("persona.capability_switch_change_forbidden")

            target_revision = _persona_static_revision(validated)
            if (
                target_revision == _persona_static_revision(current)
                and validated.active_work_modes == current.active_work_modes
            ):
                return current.model_copy(deep=True), False, target_revision
            if expected_base_revision != _persona_static_revision(current):
                raise ValueError("persona.base_revision_mismatch")

            self._write_governed(validated)
            self._state = validated
            return validated.model_copy(deep=True), True, target_revision

    def reload(self) -> PersonaState:
        with self._lock:
            self._state = self._read()
            return self._state.model_copy(deep=True)

    def update_personality(self, content: str) -> PersonaState:
        if len(content) > self._max_personality_characters:
            raise ValueError("personality content exceeds the configured limit")
        with self._lock:
            return self._replace(
                self._state.model_copy(update={"personality": content})
            )

    def reset_personality(self) -> PersonaState:
        return self.update_personality("")

    def list_work_modes(self) -> tuple[WorkModeDefinition, ...]:
        with self._lock:
            return tuple(
                sorted(
                    self._state.work_modes,
                    key=lambda mode: mode.mode_id,
                )
            )

    def get_work_mode(self, mode_id: int) -> WorkModeDefinition:
        with self._lock:
            return self._find_mode(self._state, mode_id)

    def upsert_work_mode(
        self,
        definition: WorkModeDefinition,
    ) -> PersonaState:
        if len(definition.prompt) > self._max_work_mode_prompt_characters:
            raise ValueError("work mode prompt exceeds the configured limit")
        with self._lock:
            modes = [
                mode
                for mode in self._state.work_modes
                if mode.mode_id != definition.mode_id
            ]
            modes.append(definition)
            modes.sort(key=lambda mode: mode.mode_id)
            return self._replace(
                self._state.model_copy(update={"work_modes": modes})
            )

    def resolve_work_mode(
        self,
        scope_key: str,
        requested_mode_id: int | None = None,
    ) -> ResolvedWorkMode:
        if not scope_key.strip():
            raise ValueError("work mode scope key cannot be empty")
        with self._lock:
            if requested_mode_id is not None:
                source = WorkModeSelectionSource.EXPLICIT_EVENT
                mode_id = requested_mode_id
            elif scope_key in self._state.active_work_modes:
                source = WorkModeSelectionSource.SESSION
                mode_id = self._state.active_work_modes[scope_key]
            else:
                source = WorkModeSelectionSource.DEFAULT
                mode_id = 1
            mode = self._find_mode(self._state, mode_id)
            if self._state.active_work_modes.get(scope_key) != mode_id:
                active = dict(self._state.active_work_modes)
                active[scope_key] = mode_id
                self._replace(
                    self._state.model_copy(
                        update={"active_work_modes": active}
                    )
                )
            return ResolvedWorkMode(
                scope_key=scope_key,
                definition=mode,
                source=source,
            )

    def switch_work_mode(
        self,
        scope_key: str,
        mode_id: int,
        *,
        source: WorkModeSelectionSource,
    ) -> ResolvedWorkMode:
        if not scope_key.strip():
            raise ValueError("work mode scope key cannot be empty")
        if source not in {
            WorkModeSelectionSource.LLM_ACTION,
            WorkModeSelectionSource.USER_ACTION,
            WorkModeSelectionSource.EXPLICIT_EVENT,
        }:
            raise ValueError("switch source must represent an explicit action")
        with self._lock:
            mode = self._find_mode(self._state, mode_id)
            active = dict(self._state.active_work_modes)
            active[scope_key] = mode_id
            self._replace(
                self._state.model_copy(update={"active_work_modes": active})
            )
            return ResolvedWorkMode(
                scope_key=scope_key,
                definition=mode,
                source=source,
            )

    def set_capability_enabled(
        self,
        mode_id: int,
        kind: CapabilityKind,
        capability_name: str,
        enabled: bool,
    ) -> PersonaState:
        if not capability_name.strip():
            raise ValueError("capability name cannot be empty")
        with self._lock:
            mode = self._find_mode(self._state, mode_id)
            field_name = {
                CapabilityKind.TOOL: "tools",
                CapabilityKind.PLUGIN: "plugins",
                CapabilityKind.SKILL: "skills",
            }[kind]
            switches = getattr(mode, field_name)
            overrides = dict(switches.overrides)
            overrides[capability_name] = enabled
            updated_mode = mode.model_copy(
                update={
                    field_name: switches.model_copy(
                        update={"overrides": overrides}
                    )
                }
            )
            return self.upsert_work_mode(updated_mode)

    def capability_allowed(
        self,
        mode_id: int,
        kind: CapabilityKind,
        capability_name: str,
    ) -> bool:
        return self.get_work_mode(mode_id).allows(kind, capability_name)

    def _load_or_initialize(self) -> PersonaState:
        if self.path.exists():
            return self._read()
        try:
            with _default_persona_template_path().open(
                "r", encoding="utf-8"
            ) as handle:
                state = PersonaState.model_validate(json.load(handle))
        except (OSError, json.JSONDecodeError, ValidationError) as exc:
            raise HubRuntimeError(
                HUB_PERSONA_STATE_INVALID,
                "The Beichen default persona template is invalid.",
            ) from exc
        self._write(state)
        return state

    def _read(self) -> PersonaState:
        try:
            with self.path.open("r", encoding="utf-8") as handle:
                return PersonaState.model_validate(json.load(handle))
        except (OSError, json.JSONDecodeError, ValidationError) as exc:
            raise HubRuntimeError(
                HUB_PERSONA_STATE_INVALID,
                "The Beichen persona state is invalid.",
            ) from exc

    def _replace(self, state: PersonaState) -> PersonaState:
        validated = PersonaState.model_validate(
            state.model_dump(mode="python")
        )
        self._write(validated)
        self._state = validated
        return validated.model_copy(deep=True)

    def _write(self, state: PersonaState) -> None:
        encoded = _encode_persona_state(state)
        self._atomic_write_bytes(self.path, encoded)

    def _write_governed(self, state: PersonaState) -> None:
        previous_1, previous_2 = self.governed_history_paths()
        if previous_1.exists():
            self._atomic_write_bytes(previous_2, previous_1.read_bytes())
        if self.path.exists():
            self._atomic_write_bytes(previous_1, self.path.read_bytes())
        self._atomic_write_bytes(self.path, _encode_persona_state(state))

    @staticmethod
    def _atomic_write_bytes(path: Path, content: bytes) -> None:
        path.parent.mkdir(parents=True, exist_ok=True)
        temporary_path: Path | None = None
        try:
            with tempfile.NamedTemporaryFile(
                "wb",
                dir=path.parent,
                prefix=f".{path.name}.",
                suffix=".tmp",
                delete=False,
            ) as handle:
                temporary_path = Path(handle.name)
                handle.write(content)
                handle.flush()
                os.fsync(handle.fileno())
            os.replace(temporary_path, path)
        except OSError as exc:
            if temporary_path is not None:
                temporary_path.unlink(missing_ok=True)
            raise HubRuntimeError(
                HUB_PERSONA_STATE_SAVE_FAILED,
                "The Beichen persona state could not be saved.",
            ) from exc

    @staticmethod
    def _find_mode(
        state: PersonaState,
        mode_id: int,
    ) -> WorkModeDefinition:
        for mode in state.work_modes:
            if mode.mode_id == mode_id:
                return mode
        raise HubRuntimeError(
            HUB_WORK_MODE_NOT_FOUND,
            f"Work mode {mode_id} does not exist.",
        )


def _encode_persona_state(state: PersonaState) -> bytes:
    return (
        json.dumps(
            state.model_dump(mode="json"),
            ensure_ascii=False,
            indent=2,
        )
        + "\n"
    ).encode("utf-8")


def _persona_static_payload(state: PersonaState) -> dict[str, object]:
    payload = {
        "schema_version": state.schema_version,
        "personality": state.personality,
        "work_modes": [
            {
                "mode_id": mode.mode_id,
                "title": mode.title,
                "prompt": mode.prompt,
            }
            for mode in sorted(state.work_modes, key=lambda item: item.mode_id)
        ],
    }
    if state.appearance is not None:
        payload["appearance"] = state.appearance.model_dump(mode="json")
    return payload


def _persona_static_revision(state: PersonaState) -> str:
    encoded = json.dumps(
        _persona_static_payload(state),
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8")
    return hashlib.sha256(encoded).hexdigest()
