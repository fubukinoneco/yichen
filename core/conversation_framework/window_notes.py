"""Native conversation-owner tool for one bounded work note per window."""

from __future__ import annotations

from contextvars import ContextVar
from dataclasses import dataclass, replace
from time import monotonic_ns
from typing import Literal

from pydantic import Field, field_validator

from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveBinding
from core.yichen_llm_workbench.v2.agent_runtime.window_note import (
    MAX_WINDOW_NOTE_BYTES, WINDOW_NOTE_FENCE_FIELD, WINDOW_NOTE_REF, checked_note_text,
    window_note_argument,
)
from core.yichen_llm_workbench.v2.contracts import canonical_sha256
from core.yichen_llm_workbench.v2.conversations.history import _load_json, _regular
from core.yichen_llm_workbench.v2.store.store import _atomic_write_bytes, _read_pinned_regular_file

from .contracts import FrameworkError
from .storage import STORAGE_FAILURES, canonical, digest
from .tools import _AgentBackend, _tool_bundle
from .wire import Digest, ObjectId, StrictModel


_AUTHORITY = "conversation.framework.window-note.execution"
_STAGE = "conversation.framework.window_notes"
_MAX_RECORDS = 8192
_MAX_STORE_BYTES = 8 * 1024 * 1024
_PRE_WRITE_DENIALS = frozenset("conversation.framework." + reason for reason in (
    "actor_denied", "binding_denied", "session_denied", "window_note_denied", "directory_capacity",
))


class WindowNoteRecord(StrictModel):
    text: str = Field(repr=False)
    owner_sha256: Digest
    project_id: ObjectId
    parent_project_id: ObjectId | None = None
    turn_id: ObjectId
    turn_epoch: ObjectId
    attempt_ref: str = Field(pattern=r"^attempt-[a-f0-9]{32}$")
    request_sha256: Digest
    dispatch_event_id: ObjectId

    @field_validator("text")
    @classmethod
    def valid_text(cls, text: str) -> str:
        return checked_note_text(text)


class _WindowNotesDocument(StrictModel):
    version: Literal[1] = 1
    notes: dict[ObjectId, WindowNoteRecord] = Field(default_factory=dict, max_length=_MAX_RECORDS, repr=False)


class WindowNoteStore:
    """Optional owner record, outside both the strict legacy catalog and the event journal."""

    def __init__(self, owner):
        self._owner = owner
        self._file = owner.root / "window-notes-v1.json"
        self._rows: dict[str, WindowNoteRecord] = {}
        self._unreadable = False
        self._uncertain: set[str] = set()
        owner._catalog.ensure_open()
        try:
            self._rows = _WindowNotesDocument.model_validate(_load_json(
                _read_pinned_regular_file(self._file, max_bytes=_MAX_STORE_BYTES))).notes
        except FileNotFoundError:
            return
        except (*STORAGE_FAILURES, ValueError):
            self._unreadable = True
            return
        self._discard_legacy_deletions()

    @property
    def writable(self):
        return not self._unreadable and not self._uncertain

    def readable(self, conversation_id):
        return not self._unreadable and conversation_id not in self._uncertain

    def current(self, conversation_id):
        return self._rows.get(conversation_id) if self.readable(conversation_id) else None

    def save(self, conversation_id, note):
        self._commit({**self._rows, conversation_id: note}, {conversation_id})

    def retire(self, conversation_id):
        if self._unreadable or conversation_id in self._uncertain:
            raise FrameworkError("storage_result_unknown")
        if conversation_id in self._rows:
            self._commit({key: note for key, note in self._rows.items() if key != conversation_id}, {conversation_id})

    def _discard_legacy_deletions(self):
        state = self._owner._catalog.state
        unowned = self._rows.keys() - state.sessions.keys()
        if not unowned:
            return
        sessions = {item.conversation_id for item in state.mutations.values()
                    if item.state == "done" and item.operation == "session.delete"}
        projects = {item.project_id for item in state.mutations.values()
                    if item.state == "done" and item.operation == "project.delete"}
        removed = {key for key in unowned if key in sessions or self._rows[key].project_id in projects
                   or self._rows[key].parent_project_id in projects}
        if removed:
            try:
                self._commit({key: note for key, note in self._rows.items() if key not in removed}, removed)
            except FrameworkError:
                pass  # These IDs are already unusable, including when private cleanup is uncertain.

    def _commit(self, rows, changed):
        self._owner._catalog.ensure_open()
        if not self.writable:
            raise FrameworkError("storage_result_unknown")
        if len(rows) > _MAX_RECORDS:
            raise FrameworkError("directory_capacity")
        raw = canonical(_WindowNotesDocument(notes=rows).model_dump(mode="json", exclude_none=True))
        if len(raw) > _MAX_STORE_BYTES:
            raise FrameworkError("directory_capacity")
        try:
            try:
                _regular(self._file)
            except FileNotFoundError:
                pass
            _atomic_write_bytes(self._file, raw, stage=_STAGE)
            self._owner._catalog.ensure_open()
        except (*STORAGE_FAILURES, FrameworkError) as error:
            self._uncertain.update(changed)
            raise FrameworkError("storage_result_unknown") from error
        self._rows = rows


@dataclass(frozen=True, slots=True)
class _Dispatch:
    binding: InteractiveBinding
    execution_id: str
    turn_id: str
    turn_epoch: str
    arguments_sha256: str
    attempt_ref: str | None = None
    request_sha256: str | None = None
    event_id: str | None = None


_dispatch = ContextVar("conversation_window_note_dispatch", default=None)


def run_window_note_effect(effect, turn, call, *, record, authorize_dispatch):
    proof = _Dispatch(turn.binding, turn.execution_id, turn.turn_id, turn.turn_epoch, canonical_sha256(call.arguments))
    marker = _dispatch.set(None)
    issued = False

    def authorize():
        nonlocal issued
        if (issued or call.descriptor_ref != WINDOW_NOTE_REF or type(proof.binding) is not InteractiveBinding
                or WINDOW_NOTE_REF not in proof.binding.tool_refs or authorize_dispatch() is not True):
            return False
        issued = True
        _dispatch.set(proof)
        return True

    try:
        return effect(turn, call, record=record, authorize_dispatch=authorize)
    finally:
        _dispatch.reset(marker)


def bind_window_note_history(payload, *, attempt_id, event_id):
    proof = _dispatch.get()
    if (proof is None or proof.attempt_ref is not None or payload.get("attempt_ref") != attempt_id
            or payload.get("execution_id") != proof.execution_id or payload.get("descriptor_ref") != WINDOW_NOTE_REF
            or canonical_sha256(payload.get("arguments")) != proof.arguments_sha256):
        raise FrameworkError("window_note_denied")
    request_sha = payload["request_sha256"]
    _dispatch.set(replace(proof, attempt_ref=attempt_id, request_sha256=request_sha, event_id=event_id))
    return {WINDOW_NOTE_FENCE_FIELD: request_sha}


def note_owner_sha(session, workspace_id):
    return digest([WINDOW_NOTE_REF, workspace_id, session.owner_id, session.project_id,
                   session.conversation_id, session.agent_uid, session.owner_epoch])


def note_record(proof, owner_sha256, text, *, project):
    return WindowNoteRecord(text=text, owner_sha256=owner_sha256, turn_id=proof.turn_id, turn_epoch=proof.turn_epoch,
        attempt_ref=proof.attempt_ref, request_sha256=proof.request_sha256, dispatch_event_id=proof.event_id,
        project_id=project.project_id, parent_project_id=project.parent_project_id)


def matching_note_dispatch(history, conversation_id, note):
    expected = {"effect_id": note.attempt_ref, "turn_id": note.turn_id, "turn_epoch": note.turn_epoch,
                "state": "dispatching", WINDOW_NOTE_FENCE_FIELD: note.request_sha256}
    entry = history.pending_effect_dispatch(conversation_id, event_id=note.dispatch_event_id)
    return entry is not None and all(entry["payload"].get(key) == value for key, value in expected.items())


class _WindowNoteBackend:
    descriptor_ref = WINDOW_NOTE_REF

    def __init__(self, save):
        self._save = save

    def query(self, request, *, context):
        context.assert_request(request)
        return None  # An unmeasured write is recovered by the native owner, never re-executed.

    reconcile = query

    def execute(self, request, *, context):
        context.assert_request(request)
        context.execution_control().assert_current_authority(allow_observation=False)
        started = monotonic_ns()
        proof = _dispatch.get()
        _dispatch.set(None)

        def result(**fields):
            return _AgentBackend._outcome(request, started, prefix="conversation-window-note",
                                          authority_ref=_AUTHORITY, **fields)

        if (proof is None or request.source_artifacts or request.descriptor_ref != WINDOW_NOTE_REF
                or (proof.execution_id, proof.attempt_ref, proof.request_sha256, proof.arguments_sha256) != (
                    request.execution_id, request.attempt_ref, request.request_sha256, canonical_sha256(request.arguments))):
            return result(code="conversation.framework.window_note_denied")
        if context.is_cancelled():
            return result(code="conversation.framework.window_note_cancelled", cancelled=True)
        try:
            text = window_note_argument(request.arguments)
        except ValueError:
            return result(code="conversation.framework.window_note_denied")
        try:
            note = self._save(proof, text, current=lambda: not context.is_cancelled())
        except FrameworkError as error:
            if error.code not in _PRE_WRITE_DENIALS:
                raise
            return result(code=error.code)
        return result(payload={"state": "saved" if note.text else "cleared"},
                      effect_ref="window-note-receipt:" + note.request_sha256)


def create_window_note_bundle(*, checked_at_unix_ms, save):
    return _tool_bundle(checked_at_unix_ms=checked_at_unix_ms, backend=_WindowNoteBackend(save),
        name="Update this window's work note",
        description=("Replace this window's complete work note only when goals, user corrections, constraints, "
                     "unresolved work or evidence references change. Keep it brief. An empty string clears it. "
                     f"Limit: {MAX_WINDOW_NOTE_BYTES} UTF-8 bytes as a JSON string. "
                     "Do not store secrets or permissions. This grants no file access and affects no other window."),
        schema={"type": "object", "properties": {"note": {"type": "string", "maxLength": MAX_WINDOW_NOTE_BYTES}},
                "required": ["note"], "additionalProperties": False},
        permission="conversation.framework.window-note", authority_ref=_AUTHORITY,
        sandbox_ref="conversation.framework.catalog-only.v1", reservation_bytes=4096)
