"""Private desktop-owner notes; not part of Task or Control settings."""

from __future__ import annotations

import re
from pathlib import Path
from typing import Annotated, Literal

from pydantic import Field, StringConstraints, field_validator

from .config import ConfigError, StrictConfigModel, atomic_write_json, path_lock, read_json_object, validate_json_value
from .contracts import canonical_sha256
from .identity_contracts import REFERENCE_PATTERN, SHA256_PATTERN
from .provider_management import provider_model_option_ref


GET_CHILD_MODEL_NOTES = "llm.management.child_model_notes.get"
SET_CHILD_MODEL_NOTES = "llm.management.child_model_notes.set"
CHILD_MODEL_NOTE_OPERATIONS = frozenset((GET_CHILD_MODEL_NOTES, SET_CHILD_MODEL_NOTES))

_MAX_NOTES = 256
_MAX_REVISION = (1 << 53) - 1  # The desktop frontend uses JSON numbers.
_Revision = Annotated[int, Field(ge=1, le=_MAX_REVISION)]
_CatalogRevision = Annotated[int, Field(ge=1, le=(1 << 63) - 1)]
_CatalogDigest = Annotated[str, Field(pattern=SHA256_PATTERN)]
_ModelRef = Annotated[str, Field(pattern=REFERENCE_PATTERN)]
_RouteId = Annotated[str, Field(pattern=r"^[\x21-\x7e]{1,128}$")]
_Note = Annotated[str, StringConstraints(strip_whitespace=True, max_length=240)]
_Notes = Annotated[dict[_ModelRef, _Note], Field(max_length=_MAX_NOTES)]


class ChildModelNotesConflict(ConfigError):
    pass


class ChildModelNotesUnavailable(ConfigError):
    pass


class ChildModelNotesInvalid(ConfigError):
    pass


class RegisteredChatModels(StrictConfigModel):
    """Native projection of the registered catalog, including disabled routes."""

    catalog_revision: _CatalogRevision
    registered_chat_models: tuple[tuple[_RouteId, _RouteId], ...] = Field(max_length=256 * 128)

    @field_validator("registered_chat_models")
    @classmethod
    def distinct_pairs(cls, pairs):
        if len(set(pairs)) != len(pairs):
            raise ValueError("registered chat model pairs must be unique")
        return pairs

    def model_refs(self) -> frozenset[str]:
        refs = (provider_model_option_ref(*pair) for pair in self.registered_chat_models)
        return frozenset(ref for ref in refs if re.fullmatch(REFERENCE_PATTERN, ref) is not None)


class GetChildModelNotes(StrictConfigModel):
    catalog: RegisteredChatModels | None = None


def _normalized(notes: dict[str, str]) -> dict[str, str]:
    if any("\x00" in note for note in notes.values()):
        raise ValueError("child model notes may not contain NUL")
    return {ref: note for ref, note in sorted(notes.items()) if note}


class SetChildModelNotes(GetChildModelNotes):
    expected_revision: _Revision
    notes: _Notes = Field(repr=False)
    enabled: bool | None = None

    @field_validator("notes")
    @classmethod
    def normalize_notes(cls, notes):
        return _normalized(notes)


class _NotesDocument(StrictConfigModel):
    schema_version: Literal["1.0"] = "1.0"
    revision: _Revision = 1
    enabled: bool = True
    notes: _Notes = Field(default_factory=dict, repr=False)
    observed_catalog: tuple[_CatalogRevision, _CatalogDigest] | None = None

    @field_validator("notes")
    @classmethod
    def normalize_notes(cls, notes):
        return _normalized(notes)

    def reply(self) -> dict:
        return {"revision": self.revision, "enabled": self.enabled, "notes": dict(self.notes)}


class ChildModelNotesAuthority:
    def __init__(self, data_root: Path):
        self._path = data_root / "v2_control" / "child_model_notes.json"
        self._lock = path_lock(self._path)
        self._observed: tuple[int, str] | None = None

    def snapshot(self, catalog: RegisteredChatModels | None = None) -> dict:
        with self._lock:
            current, _ = self._reconcile(self._load(), catalog)
            return current.reply()

    def replace(self, request: SetChildModelNotes, *, available_refs: frozenset[str] | None) -> dict:
        with self._lock:
            current, registered = self._reconcile(self._load(), request.catalog)
            if request.expected_revision != current.revision:
                raise ChildModelNotesConflict("child model notes revision changed")
            enabled = current.enabled if request.enabled is None else request.enabled
            notes_changed = request.notes != current.notes
            if not notes_changed and enabled == current.enabled:
                return current.reply()
            edited = {ref for ref, note in request.notes.items() if current.notes.get(ref) != note}
            if (notes_changed and registered is None) or (edited and available_refs is None):
                raise ChildModelNotesUnavailable("child model catalog is unavailable")
            if edited and not edited <= registered & available_refs:
                raise ChildModelNotesInvalid("child model note refers to a non-selectable chat model")
            return self._save(current, request.notes, enabled=enabled).reply()

    def enabled(self) -> bool:
        try:
            with self._lock:
                return self._load().enabled
        except (ConfigError, OSError):
            return False  # Unreadable owner preferences cannot authorize new child effects.

    def prompt_snapshot(self, model_refs: tuple[str, ...]) -> tuple[tuple[str, str], ...]:
        try:
            with self._lock:
                notes = self._load().notes
        except (ConfigError, OSError):
            # Optional guidance must not make an admitted chat unavailable.
            return ()
        return tuple((ref, notes[ref]) for ref in sorted(set(model_refs) & notes.keys()))

    def _load(self) -> _NotesDocument:
        if not self._path.exists():
            return _NotesDocument()
        return validate_json_value(_NotesDocument, read_json_object(self._path))

    def _reconcile(self, current: _NotesDocument, catalog: RegisteredChatModels | None):
        if catalog is None:
            return current, None
        refs = catalog.model_refs()
        observed = (catalog.catalog_revision, canonical_sha256(sorted(refs)))
        # Absence from an unavailable or older catalog is not deletion proof.
        for previous in (self._observed, current.observed_catalog):
            if previous is not None and (observed[0] < previous[0]
                    or (observed[0] == previous[0] and observed != previous)):
                return current, None
        self._observed = observed
        remaining = {ref: note for ref, note in current.notes.items() if ref in refs}
        return (current if remaining == current.notes else self._save(current, remaining)), refs

    def _save(self, current: _NotesDocument, notes: dict[str, str], *, enabled: bool | None = None) -> _NotesDocument:
        if current.revision >= _MAX_REVISION:
            raise ChildModelNotesUnavailable("child model notes revision limit reached")
        updated = _NotesDocument(revision=current.revision + 1, notes=notes,
                                 enabled=current.enabled if enabled is None else enabled,
                                 observed_catalog=self._observed or current.observed_catalog)
        atomic_write_json(self._path, updated.model_dump(mode="json"))
        return updated
