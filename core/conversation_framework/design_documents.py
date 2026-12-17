"""The local design window's logical sessions and scoped document authority."""

from __future__ import annotations

import json
from collections import OrderedDict
from dataclasses import dataclass
from time import time_ns
from typing import Literal
from uuid import uuid4

from pydantic import Field, field_validator, model_validator

from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveBinding, ObjectId, valid_object_id

from .contracts import FrameworkActor, FrameworkError
from .design_document_store import DesignDocumentStore
from . import design_materials as materials
from .design_settings import (
    SETTINGS_GET, SETTINGS_SAVE, DesignSettingsGet, DesignSettingsSave, read_settings, save_settings, settings_response,
)
from .storage import (
    DESIGN_CREATE_DOMAIN, DESIGN_SESSION_CREATE_DOMAIN, MAX_DESIGN_SESSIONS, STORAGE_FAILURES,
    canonical, design_create_key, design_session_create_key, digest,
)
from .wire import SessionCreate, StrictModel, Title


DesignFormat = Literal["chat", "docx", "pptx"]
MAX_FILES = 32
MAX_PAGES = 200
MAX_PAGE_BYTES = 12 * 1024
MAX_PAGE_WIRE_BYTES = 15 * 1024
MAX_READ_PAGES = 4
MAX_READ_BYTES = 20 * 1024
MAX_WRITE_PAGES = 16
MAX_WRITE_BYTES = 48 * 1024
_MAX_TITLE_WIRE_BYTES = 384
_MAX_INTEGER = 2**53 - 1
_LIST_SIZE = 24
_CURSOR_LIMIT = 32

LIST = "conversation.framework.design.list"
CREATE = "conversation.framework.design.create"
VIEW = "conversation.framework.design.view"
SESSION = "conversation.framework.design.session"
SESSIONS_LIST = "conversation.framework.design.sessions.list"
SESSIONS_CREATE = "conversation.framework.design.sessions.create"
SELECT = "conversation.framework.design.select"
OPERATIONS = frozenset({LIST, CREATE, VIEW, SESSION, SESSIONS_LIST, SESSIONS_CREATE, SELECT,
                        SETTINGS_GET, SETTINGS_SAVE, *materials.MATERIAL_OPERATIONS})
READ_OPERATIONS = frozenset({LIST, VIEW, SESSION, SESSIONS_LIST, SETTINGS_GET, *materials.MATERIAL_READS})

DESIGN_REFS = {
    "workbench.common.design-inspect.v1": "inspect",
    "workbench.common.design-read-pages.v1": "read_pages",
    "workbench.common.design-create-file.v1": "create_file",
    "workbench.common.design-write-pages.v1": "write_pages",
}


def _wire_size(value: object) -> int:
    return len(json.dumps(value, ensure_ascii=True, separators=(",", ":"), allow_nan=False))


def _text(value: str, *, body: bool = False) -> str:
    if any(ord(char) < 32 and (not body or char not in "\t\r\n") for char in value):
        raise ValueError("invalid design text")
    value.encode("utf-8")
    return value if body else value.strip()


def _file_title(value: str) -> str:
    value = _text(value)
    if not value or _wire_size(value) > _MAX_TITLE_WIRE_BYTES:
        raise ValueError("invalid design file title")
    return value


class DesignPage(StrictModel):
    title: str = Field(max_length=128)
    body: str = Field(max_length=MAX_PAGE_BYTES)

    @model_validator(mode="after")
    def bounded_page(self):
        title, body = _text(self.title), _text(self.body, body=True)
        if (not title and not body.strip() or len(body.encode("utf-8")) > MAX_PAGE_BYTES
                or _wire_size({"title": title, "body": body}) > MAX_PAGE_WIRE_BYTES):
            raise ValueError("invalid or oversized design page")
        self.title = title
        return self


class DesignFileInfo(StrictModel):
    file_id: ObjectId
    title: str = Field(min_length=1, max_length=128)
    format: DesignFormat
    revision: int = Field(ge=1, le=_MAX_INTEGER)
    page_count: int = Field(ge=1, le=MAX_PAGES)
    updated_at_ms: int = Field(ge=0, le=_MAX_INTEGER)

    _check_title = field_validator("title")(_file_title)


class DesignList(StrictModel):
    cursor: ObjectId | None = None


class DesignSession(StrictModel):
    project_id: ObjectId
    conversation_id: ObjectId
    owner_epoch: int = Field(ge=0, le=_MAX_INTEGER)


class DesignSessionCreate(DesignSession, Title):
    pass


class DesignView(DesignSession):
    known_file_id: ObjectId | None = None
    known_revision: int | None = Field(default=None, ge=1, le=_MAX_INTEGER)

    @model_validator(mode="after")
    def exact_known_version(self):
        if (self.known_file_id is None) != (self.known_revision is None):
            raise ValueError("known design file and revision must be supplied together")
        return self


class DesignSelect(DesignSession):
    file_id: ObjectId


class DesignMaterialTarget(DesignSession):
    ref: materials.MaterialRef


class DesignMaterialRead(DesignMaterialTarget):
    offset: int = Field(ge=0, lt=materials.VIDEO_LIMIT, multiple_of=materials.VIDEO_CHUNK)


class DesignInspect(StrictModel):
    pass


class DesignReadPages(StrictModel):
    file_id: ObjectId
    expected_revision: int = Field(ge=1, le=_MAX_INTEGER)
    start_page: int = Field(ge=1, le=MAX_PAGES)
    page_count: int = Field(ge=1, le=MAX_READ_PAGES)


class DesignCreateFile(StrictModel):
    selection_ref: ObjectId
    title: str = Field(min_length=1, max_length=128)
    format: DesignFormat
    pages: list[DesignPage] = Field(min_length=1, max_length=MAX_WRITE_PAGES)

    _check_title = field_validator("title")(_file_title)


class DesignWritePages(StrictModel):
    file_id: ObjectId
    expected_revision: int = Field(ge=1, le=_MAX_INTEGER)
    write_token: ObjectId
    start_page: int = Field(ge=1, le=MAX_PAGES + 1)
    delete_count: int = Field(ge=0, le=MAX_PAGES)
    pages: list[DesignPage] = Field(max_length=MAX_WRITE_PAGES)

    @model_validator(mode="after")
    def nonempty_change(self):
        if not self.pages and not self.delete_count:
            raise ValueError("empty page change")
        return self


class _WriteResult(StrictModel):
    file: DesignFileInfo
    active_file_id: ObjectId
    write_token: ObjectId


DESIGN_TOOL_MODELS = {
    "inspect": DesignInspect,
    "read_pages": DesignReadPages,
    "create_file": DesignCreateFile,
    "write_pages": DesignWritePages,
}
_UI_MODELS = {LIST: DesignList, CREATE: Title, VIEW: DesignView, SESSION: DesignSession, SELECT: DesignSelect,
              SESSIONS_LIST: DesignSession, SESSIONS_CREATE: DesignSessionCreate,
              SETTINGS_GET: DesignSettingsGet, SETTINGS_SAVE: DesignSettingsSave,
              materials.MATERIAL_LIST: DesignSession, materials.MATERIAL_SELECT: DesignSession,
              materials.MATERIAL_REMOVE: DesignMaterialTarget, materials.MATERIAL_READ: DesignMaterialRead}


def design_tool_arguments(action, arguments):
    model = DESIGN_TOOL_MODELS.get(action)
    if model is None:
        raise FrameworkError("design_arguments_invalid")
    try:
        request = model.model_validate(arguments)
        size = len(canonical(arguments)) if isinstance(request, (DesignCreateFile, DesignWritePages)) else 0
    except (ValueError, TypeError) as error:
        raise FrameworkError("design_arguments_invalid") from error
    if size > MAX_WRITE_BYTES:
        raise FrameworkError("design_limit_exceeded")
    return request


def _owner_key(workspace_id, subject_id):
    return digest(["conversation.design.owner.v1", workspace_id, subject_id])


@dataclass(frozen=True, slots=True)
class _DesignKey:
    owner_key: str
    session_key: str

    @classmethod
    def from_session(cls, project, session):
        owner = _owner_key(project.workspace_id, session.owner_id)
        return cls(owner, digest(["conversation.design.session.v1", owner, project.project_id, session.conversation_id]))


@dataclass(frozen=True, slots=True)
class _Window:
    active_file_id: str | None
    selection_ref: str
    updated_at_ms: int = 0


@dataclass(frozen=True, slots=True)
class _ListCursor:
    actor: FrameworkActor
    ordered: tuple[tuple[str, str], ...]
    offset: int


def _now(previous=0):
    return max(previous, time_ns() // 1_000_000)


_FILE_FIELDS = "file_id", "title", "format", "revision", "page_count", "updated_at_ms"
_FILE_COLUMNS = ", ".join(_FILE_FIELDS)


def _file_info(row):
    try:
        return DesignFileInfo.model_validate({name: row[name] for name in _FILE_FIELDS}).model_dump()
    except ValueError as error:
        raise FrameworkError("design_storage_unavailable") from error


def _file(db, key, file_id):
    row = None if db is None else db.execute(
        f"SELECT {_FILE_COLUMNS}, build_selection_ref FROM design_files WHERE session_key=? AND file_id=?",
        (key.session_key, file_id),
    ).fetchone()
    if row is None:
        raise FrameworkError("design_file_not_found")
    return _file_info(row), row["build_selection_ref"]


def _window(db, key):
    row = None if db is None else db.execute(
        "SELECT owner_key, active_file_id, selection_ref, updated_at_ms FROM design_windows WHERE session_key=?",
        (key.session_key,),
    ).fetchone()
    if row is None:
        return _Window(None, digest(["conversation.design.empty.v1", key.session_key])[:32])
    if (row["owner_key"] != key.owner_key or not valid_object_id(row["active_file_id"])
            or not valid_object_id(row["selection_ref"]) or type(row["updated_at_ms"]) is not int
            or not 0 <= row["updated_at_ms"] <= _MAX_INTEGER):
        raise FrameworkError("design_storage_unavailable")
    return _Window(row["active_file_id"], row["selection_ref"], row["updated_at_ms"])


def _files(db, key, window):
    rows = [] if db is None else db.execute(
        f"SELECT {_FILE_COLUMNS} FROM design_files WHERE session_key=? ORDER BY updated_at_ms DESC, file_id LIMIT ?",
        (key.session_key, MAX_FILES + 1),
    ).fetchall()
    files = [_file_info(row) for row in rows]
    if (len(files) > MAX_FILES or (window.active_file_id is None) != (not files)
            or files and window.active_file_id not in {row["file_id"] for row in files}):
        raise FrameworkError("design_storage_unavailable")
    return files


def _pages(db, key, file_id, start, count):
    rows = db.execute(
        "SELECT number, title, body FROM design_pages WHERE session_key=? AND file_id=? AND number>=? AND number<? ORDER BY number",
        (key.session_key, file_id, start, start + count),
    )
    pages = []
    try:
        for row in rows:
            if row["number"] != start + len(pages):
                raise ValueError("design page gap")
            pages.append(DesignPage(title=row["title"], body=row["body"]).model_dump())
        if len(pages) != count:
            raise ValueError("design page count mismatch")
    except ValueError as error:
        raise FrameworkError("design_storage_unavailable") from error
    return pages


def _write_token(key, window, file_id, build_selection):
    if file_id != window.active_file_id and build_selection != window.selection_ref:
        return None
    return digest(["conversation.design.write.v1", key.session_key, window.selection_ref, file_id])[:32]


class DesignDocuments:
    def __init__(self, host):
        self._host = host
        self._store = DesignDocumentStore(host.root)
        self._marker_generation = None
        self._markers: dict[tuple[str, str], str] = {}
        self._cursors: OrderedDict[str, _ListCursor] = OrderedDict()

    def _design_markers(self):
        state = self._host._catalog.state
        if self._marker_generation != state.generation:
            self._markers = state.design_session_anchors()
            self._marker_generation = state.generation
        return self._markers

    def contains(self, project_id, conversation_id) -> bool:
        """Called under the framework owner guard; existence is not authorisation."""
        return (project_id, conversation_id) in self._design_markers()

    def _owned(self, actor, project_id, conversation_id, *, owner_epoch=None):
        if not self.contains(project_id, conversation_id):
            raise FrameworkError("session_denied")
        project, session = self._host._session(actor, project_id, conversation_id, "read")
        if (project.owner_id != actor.subject_id or session.owner_id != actor.subject_id
                or owner_epoch is not None and session.owner_epoch != owner_epoch):
            raise FrameworkError("session_denied")
        return project, session

    def _anchor(self, project, session):
        anchor_id = self._design_markers().get((project.project_id, session.conversation_id))
        if anchor_id is None:
            raise FrameworkError("session_denied")
        return self._host._catalog.state.sessions[anchor_id]

    def allows_session_create(self, actor, project, request, key):
        if (not actor.core_admin or actor.subject_id != project.owner_id or actor.workspace_id != project.workspace_id
                or self._host._bound_actor(actor.subject_id, actor.workspace_id) is not actor):
            return False
        state = self._host._catalog.state
        return any(project_id == project.project_id and session_id == anchor_id
                   and state.sessions[anchor_id].state == "open"
                   and key == design_session_create_key(actor.workspace_id, actor.subject_id,
                       project_id, anchor_id, request.mutation_id)
                   for (project_id, session_id), anchor_id in self._design_markers().items())

    def allows(self, context) -> bool:
        if (context.beichen_cards or not self._host._local_host_command_context(context)
                or not self.contains(context.scope.project_id, context.scope.conversation_id)):
            return False
        try:
            project, session = self._host._bound_scope(context, "send")
        except (FrameworkError, *STORAGE_FAILURES):
            return False
        return project.owner_id == session.owner_id == context.actor.subject_id

    def selected_template_prompt(self, actor):
        _, settings = read_settings(self._store, _owner_key(actor.workspace_id, actor.subject_id))
        return settings.active_prompt()

    def _ui_actor(self):
        host = self._host
        host._open()
        actor = host._request_actor()
        if type(actor) is not FrameworkActor or not actor.core_admin or host._bound_actor(actor.subject_id, actor.workspace_id) is not actor:
            raise FrameworkError("actor_denied")
        return actor

    def dispatch(self, operation, payload):
        host = self._host
        try:
            model = _UI_MODELS.get(operation)
            if model is None:
                raise FrameworkError("operation_unsupported")
            request = model.model_validate(payload)
        except ValueError as error:
            raise FrameworkError("request_invalid") from error
        try:
            if operation == materials.MATERIAL_SELECT:
                return self._select_material(request)
            with host._guard:
                actor = self._ui_actor()
                if operation == LIST:
                    return self._list(actor, request)
                if operation == CREATE:
                    return self._create(actor, request)
                if operation in {SETTINGS_GET, SETTINGS_SAVE}:
                    key = _owner_key(actor.workspace_id, actor.subject_id)
                    current = (read_settings(self._store, key) if operation == SETTINGS_GET
                               else save_settings(self._store, key, request))
                    return settings_response(*current)
                project, session = self._owned(actor, request.project_id, request.conversation_id, owner_epoch=request.owner_epoch)
                if operation == SESSION:
                    # Desktop-only proof for the exact design, not a sidebar listing or a document read.
                    return host._session_view(actor, project, session)
                anchor = self._anchor(project, session)
                if operation in {SESSIONS_LIST, SESSIONS_CREATE}:
                    if session.conversation_id != anchor.conversation_id:
                        raise FrameworkError("session_denied")
                    if operation == SESSIONS_LIST:
                        return self._list_sessions(actor, project, anchor)
                    return self._create_session(actor, project, anchor, request)
                if operation in materials.MATERIAL_OPERATIONS:
                    key = _DesignKey.from_session(project, anchor)
                    return self._material_operation(key, operation, request)
                return self._view(actor, project, anchor, request)
        except FrameworkError as error:
            mapped = {
                "conversation.framework.design_storage_unavailable": "storage_unavailable",
                "conversation.framework.design_result_unknown": "storage_result_unknown",
                "conversation.framework.design_file_not_found": "session_denied",
            }.get(error.code)
            if mapped is None:
                raise
            raise FrameworkError(mapped) from error

    def _select_material(self, request):
        host = self._host

        def scope(actor):
            project, session = self._owned(actor, request.project_id, request.conversation_id,
                                           owner_epoch=request.owner_epoch)
            return _DesignKey.from_session(project, self._anchor(project, session))

        with host._guard:
            actor = self._ui_actor()
            key = scope(actor)
            with self._store.transaction() as db:
                materials.check_capacity(db, key)

        # A native picker can wait for the user; hold neither the catalog nor the database lock.
        path = materials.pick_video(host)
        if path is None:
            return {"status": "cancelled", "material": None}
        with host._guard:
            if self._ui_actor() is not actor or scope(actor) != key:
                raise FrameworkError("session_denied")
        name, data = materials.snapshot_video(path)
        materials.check_picker_owner(host)
        with host._guard:
            if self._ui_actor() is not actor or scope(actor) != key:
                raise FrameworkError("session_denied")
            with self._store.transaction(write=True, create=True) as db:
                item = materials.insert_material(db, key, name, data)
            return {"status": "selected", "material": item}

    def _material_operation(self, key, operation, request):
        with self._store.transaction(write=operation == materials.MATERIAL_REMOVE) as db:
            if operation == materials.MATERIAL_LIST:
                return {"materials": materials.list_materials(db, key)}
            if operation == materials.MATERIAL_READ:
                return materials.read_material(db, key, request.ref, request.offset)
            materials.remove_material(db, key, request.ref)
            return {"ref": request.ref, "removed": True}

    def import_public_material(self, binding, media, *, turn_id, turn_epoch, current):
        """Only the approved public-material tool can hand off verified bytes, not a path or a URL request."""
        if (type(binding) is not InteractiveBinding or binding.child is not None or not valid_object_id(turn_id)
                or not valid_object_id(turn_epoch) or not callable(current)):
            raise FrameworkError("design_denied")
        host = self._host

        def scope():
            context = host._issued.get(binding)
            if (context is None or not self.allows(context) or current() is not True
                    or host._history.unsettled_turn_epoch(context.history_id, turn_id) != turn_epoch):
                raise FrameworkError("design_denied")
            host._agent_effects._active(context, turn_id)
            project, session = host._bound_scope(context, "send")
            return _DesignKey.from_session(project, self._anchor(project, session))

        with host._guard:
            key = scope()
            item, data = materials.validate_public_material(media)
            with self._store.transaction(write=True, create=True) as db:
                result = materials.insert_public_material(db, key, item, data)
                if scope() != key:
                    raise FrameworkError("design_denied")
            return result

    def _entry(self, db, actor, project, session, key, window):
        return {"session": self._host._session_view(actor, project, session), "active_file_id": window.active_file_id,
                "files": _files(db, key, window)}

    def _list(self, actor, request):
        with self._store.transaction() as db:
            if request.cursor is None:
                owner = _owner_key(actor.workspace_id, actor.subject_id)
                recent = {} if db is None else dict(db.execute(
                    "SELECT session_key, updated_at_ms FROM design_windows WHERE owner_key=?", (owner,),
                ).fetchall())
                ranked = []
                for (project_id, conversation_id), anchor_id in self._design_markers().items():
                    if anchor_id != conversation_id:
                        continue
                    try:
                        project, session = self._owned(actor, project_id, conversation_id)
                    except FrameworkError:
                        continue
                    updated = recent.get(_DesignKey.from_session(project, session).session_key, 0)
                    if type(updated) is not int:
                        raise FrameworkError("design_storage_unavailable")
                    ranked.append((-max(session.updated_at_unix_ms, updated), project_id, conversation_id))
                ordered, offset = tuple((project, session) for _, project, session in sorted(ranked)), 0
            else:
                cursor = self._cursors.get(request.cursor)
                if cursor is None or cursor.actor is not actor:
                    raise FrameworkError("cursor_invalid")
                self._cursors.move_to_end(request.cursor)
                ordered, offset = cursor.ordered, cursor.offset
            entries = []
            while offset < len(ordered) and len(entries) < _LIST_SIZE:
                project_id, conversation_id = ordered[offset]
                offset += 1
                try:
                    project, session = self._owned(actor, project_id, conversation_id)
                except FrameworkError:
                    continue
                key = _DesignKey.from_session(project, session)
                entries.append(self._entry(db, actor, project, session, key, _window(db, key)))
            next_cursor = None
            if offset < len(ordered):
                next_cursor = uuid4().hex
                self._cursors[next_cursor] = _ListCursor(actor, ordered, offset)
                if len(self._cursors) > _CURSOR_LIMIT:
                    self._cursors.popitem(last=False)
            return {"entries": entries, "next_cursor": next_cursor}

    def _create(self, actor, request):
        host = self._host
        wire = SessionCreate(mutation_id=request.mutation_id, project_id=None, title=request.title)
        key = design_create_key(actor.workspace_id, actor.subject_id, request.mutation_id)
        fingerprint = digest([DESIGN_CREATE_DOMAIN, wire.model_dump(mode="json")])
        with self._store.transaction() as db:
            prior = host._catalog.state.mutations.get(key)
            if prior is None:
                host._mutate(actor, "session.create", wire, key, fingerprint)
            else:
                if prior.operation != "session.create" or prior.request_sha256 != fingerprint:
                    raise FrameworkError("mutation_conflict")
                host._replay(actor, key, prior)
            record = host._catalog.state.mutations[key]
            project, session = self._owned(actor, record.project_id, record.conversation_id)
            design_key = _DesignKey.from_session(project, session)
            return {"entry": self._entry(db, actor, project, session, design_key, _window(db, design_key))}

    def _list_sessions(self, actor, project, anchor):
        host = self._host
        members = []
        for (project_id, conversation_id), anchor_id in self._design_markers().items():
            if project_id == project.project_id and anchor_id == anchor.conversation_id and anchor_id != conversation_id:
                try:
                    _, member = self._owned(actor, project_id, conversation_id)
                except FrameworkError:
                    continue
                members.append(member)
        members.sort(key=lambda item: (item.created_at_unix_ms, item.conversation_id))
        return {"sessions": [host._session_view(actor, project, item) for item in (anchor, *members)]}

    def _create_session(self, actor, project, anchor, request):
        host = self._host
        state = host._catalog.state
        key = design_session_create_key(actor.workspace_id, actor.subject_id, project.project_id,
                                        anchor.conversation_id, request.mutation_id)
        fingerprint = digest([DESIGN_SESSION_CREATE_DOMAIN, request.model_dump(mode="json")])
        prior = state.mutations.get(key)
        if prior is not None:
            if (prior.operation != "session.create" or prior.project_id != project.project_id
                    or prior.request_sha256 != fingerprint):
                raise FrameworkError("mutation_conflict")
            if prior.state == "preparing" and state.design_session_anchors(include_preparing=True).get(
                    (project.project_id, prior.conversation_id)) != anchor.conversation_id:
                raise FrameworkError("session_denied")
            host._replay(actor, key, prior)
        else:
            if sum(item.project_id == project.project_id for item in state.sessions.values()) >= MAX_DESIGN_SESSIONS:
                raise FrameworkError("design_session_limit")
            wire = SessionCreate(mutation_id=request.mutation_id, project_id=project.project_id, title=request.title)
            host._mutate(actor, "session.create", wire, key, fingerprint)
        record = host._catalog.state.mutations[key]
        _, session = self._owned(actor, project.project_id, record.conversation_id)
        if (session.conversation_id == anchor.conversation_id
                or self._anchor(project, session).conversation_id != anchor.conversation_id):
            raise FrameworkError("session_denied")
        return {"session": host._session_view(actor, project, session)}

    def _view(self, actor, project, session, request):
        key = _DesignKey.from_session(project, session)
        select = isinstance(request, DesignSelect)
        with self._store.transaction(write=select) as db:
            window = _window(db, key)
            if select and request.file_id != window.active_file_id:
                _file(db, key, request.file_id)
                window = _Window(request.file_id, uuid4().hex, _now(window.updated_at_ms))
                db.execute("UPDATE design_windows SET active_file_id=?, selection_ref=?, updated_at_ms=? WHERE session_key=?",
                           (window.active_file_id, window.selection_ref, window.updated_at_ms, key.session_key))
            entry = self._entry(db, actor, project, session, key, window)
            if window.active_file_id is None:
                return {"entry": entry, "file": None, "unchanged": False}
            meta = next(item for item in entry["files"] if item["file_id"] == window.active_file_id)
            unchanged = not select and (request.known_file_id, request.known_revision) == (meta["file_id"], meta["revision"])
            file = None if unchanged else {**meta, "pages": _pages(db, key, meta["file_id"], 1, meta["page_count"])}
            return {"entry": entry, "file": file, "unchanged": unchanged}

    def execute(self, binding, action, arguments, *, turn_id, operation_id, fresh):
        request = design_tool_arguments(action, arguments)
        ref = next((ref for ref, name in DESIGN_REFS.items() if name == action), None)
        if (type(binding) is not InteractiveBinding or not valid_object_id(operation_id) or not valid_object_id(turn_id)
                or not callable(fresh) or fresh() is not True):
            raise FrameworkError("design_denied")
        host = self._host
        with host._guard:
            context = host._issued.get(binding)
            if (context is None or not self.allows(context) or ref not in context.tool_refs or not host._tool_ref_current(context, ref)):
                raise FrameworkError("design_denied")
            host._agent_effects._active(context, turn_id)
            project, session = host._bound_scope(context, "send")
            return self._execute(_DesignKey.from_session(project, self._anchor(project, session)),
                                 action, request, operation_id, fresh)

    def _execute(self, key, action, request, operation_id, fresh):
        write = isinstance(request, (DesignCreateFile, DesignWritePages))
        with self._store.transaction(write=write, create=isinstance(request, DesignCreateFile)) as db:
            if fresh() is not True:
                raise FrameworkError("design_denied")
            window = _window(db, key)
            if isinstance(request, DesignInspect):
                return {"active_file_id": window.active_file_id, "selection_ref": window.selection_ref,
                        "files": _files(db, key, window), "materials": materials.inspect_materials(db, key)}
            if isinstance(request, DesignReadPages):
                return self._read_pages(db, key, window, request)
            fingerprint = digest(["conversation.design.mutation.v1", action, request.model_dump()])
            if db is not None:
                prior = db.execute("SELECT request_sha256, result_json FROM design_receipts WHERE session_key=? AND operation_id=?",
                                   (key.session_key, operation_id)).fetchone()
                if prior is not None:
                    if prior["request_sha256"] != fingerprint:
                        raise FrameworkError("design_mutation_conflict")
                    try:
                        return _WriteResult.model_validate_json(prior["result_json"]).model_dump()
                    except ValueError as error:
                        raise FrameworkError("design_storage_unavailable") from error
            if isinstance(request, DesignCreateFile):
                result = self._create_file(db, key, window, request)
            else:
                result = self._write_pages(db, key, window, request)
            db.execute("INSERT INTO design_receipts VALUES (?, ?, ?, ?)",
                       (key.session_key, operation_id, fingerprint, canonical(result).decode("utf-8")))
            if fresh() is not True:
                raise FrameworkError("design_denied")
            return result

    @staticmethod
    def _read_pages(db, key, window, request):
        file, build = _file(db, key, request.file_id)
        if file["revision"] != request.expected_revision:
            raise FrameworkError("design_revision_conflict")
        start = request.start_page
        remaining = file["page_count"] - start + 1
        if remaining < 1:
            raise FrameworkError("design_range_invalid")
        pages = _pages(db, key, request.file_id, start, min(request.page_count, remaining))
        result = {"file": file, "start_page": start, "pages": [], "next_page": None,
                  "write_token": _write_token(key, window, request.file_id, build)}
        for number, page in enumerate(pages, start=start):
            result["pages"].append(page)
            result["next_page"] = number + 1 if number < file["page_count"] else None
            if _wire_size(result) > MAX_READ_BYTES:
                result["pages"].pop()
                result["next_page"] = number
                break
        if not result["pages"]:
            raise FrameworkError("design_storage_unavailable")
        return result

    @staticmethod
    def _insert_pages(db, key, file_id, start, pages):
        db.executemany("INSERT INTO design_pages VALUES (?, ?, ?, ?, ?)",
                       ((key.session_key, file_id, number, page.title, page.body) for number, page in enumerate(pages, start=start)))

    def _create_file(self, db, key, window, request):
        if request.selection_ref != window.selection_ref:
            raise FrameworkError("design_selection_changed")
        if len(_files(db, key, window)) >= MAX_FILES:
            raise FrameworkError("design_limit_exceeded")
        file_id, now = uuid4().hex, _now(window.updated_at_ms)
        if window.active_file_id is None:
            window = _Window(file_id, uuid4().hex, now)
            db.execute("INSERT INTO design_windows VALUES (?, ?, ?, ?, ?)",
                       (key.session_key, key.owner_key, window.active_file_id, window.selection_ref, now))
        else:
            db.execute("UPDATE design_windows SET updated_at_ms=? WHERE session_key=?", (now, key.session_key))
        file = {"file_id": file_id, "title": request.title, "format": request.format,
                "revision": 1, "page_count": len(request.pages), "updated_at_ms": now}
        db.execute("INSERT INTO design_files VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                   (key.session_key, *(file[name] for name in _FILE_FIELDS), window.selection_ref))
        self._insert_pages(db, key, file_id, 1, request.pages)
        return {"file": file, "active_file_id": window.active_file_id,
                "write_token": _write_token(key, window, file_id, window.selection_ref)}

    def _write_pages(self, db, key, window, request):
        file, build = _file(db, key, request.file_id)
        token = _write_token(key, window, request.file_id, build)
        if token is None or token != request.write_token:
            raise FrameworkError("design_selection_changed")
        if file["revision"] != request.expected_revision:
            raise FrameworkError("design_revision_conflict")
        start, remove = request.start_page, request.delete_count
        before = file["page_count"]
        after = before - remove + len(request.pages)
        if start - 1 + remove > before or after < 1:
            raise FrameworkError("design_range_invalid")
        if after > MAX_PAGES or file["revision"] >= _MAX_INTEGER:
            raise FrameworkError("design_limit_exceeded")
        prefix = key.session_key, request.file_id
        removed = db.execute("DELETE FROM design_pages WHERE session_key=? AND file_id=? AND number>=? AND number<?",
                             (*prefix, start, start + remove)).rowcount
        if removed != remove:
            raise FrameworkError("design_storage_unavailable")
        if (shift := len(request.pages) - remove) and start + remove <= before:
            # Disjoint temporary positions keep the primary key valid in either direction.
            db.execute("UPDATE design_pages SET number=-number WHERE session_key=? AND file_id=? AND number>=?",
                       (*prefix, start + remove))
            db.execute("UPDATE design_pages SET number=-number+? WHERE session_key=? AND file_id=? AND number<0",
                       (shift, *prefix))
        self._insert_pages(db, key, request.file_id, start, request.pages)
        now = _now(window.updated_at_ms)
        updated = db.execute("UPDATE design_files SET revision=revision+1, page_count=?, updated_at_ms=? "
                             "WHERE session_key=? AND file_id=? AND revision=?",
                             (after, now, *prefix, request.expected_revision))
        if updated.rowcount != 1:
            raise FrameworkError("design_revision_conflict")
        db.execute("UPDATE design_windows SET updated_at_ms=? WHERE session_key=?", (now, key.session_key))
        file.update(revision=file["revision"] + 1, updated_at_ms=now, page_count=after)
        return {"file": file, "active_file_id": window.active_file_id, "write_token": token}

    def retire(self, conversation_id):
        """Discard only the scope whose normal session deletion is already committed."""
        host = self._host
        with host._guard:
            host._open()
            session = host._catalog.state.sessions.get(conversation_id)
            if (session is None or session.state != "deleting"
                    or self._design_markers().get((session.project_id, conversation_id)) != conversation_id):
                return
            project = host._catalog.state.projects[session.project_id]
            key = _DesignKey.from_session(project, session)
            with self._store.transaction(write=True) as db:
                if db is not None:
                    materials.retire_materials(db, key)
                    db.execute("DELETE FROM design_windows WHERE session_key=? AND owner_key=?", (key.session_key, key.owner_key))
