"""Local extra directories and revocable, bounded read-only scope grants."""

from __future__ import annotations

from pathlib import Path
from threading import Lock
from typing import Literal

from pydantic import ValidationError

from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveBinding, ObjectId
from core.yichen_llm_workbench.v2.conversations.agents import ACTIVE, AgentState

from .contracts import FrameworkError
from .permission_policy import Revision
from .storage import (
    MAX_SCOPE_GRANTS, STORAGE_FAILURES, AdditionalDirectoryGrant, ReadOnlyScopeGrant, SessionRecord, digest,
)
from .wire import StrictModel

LIST_ADDITIONAL_DIRECTORIES = "conversation.framework.session.directories.list"
REVOKE_ADDITIONAL_DIRECTORY = "conversation.framework.session.directories.revoke"
ADDITIONAL_DIRECTORY_OPERATIONS = frozenset({LIST_ADDITIONAL_DIRECTORIES, REVOKE_ADDITIONAL_DIRECTORY})
SELECT_SCOPE_DIRECTORY = "conversation.framework.project.directory.select"
_SCOPED_READS = frozenset({"list_directory", "list_archive", "list_zip", "read_zip_text"})


class ListAdditionalDirectories(StrictModel):
    project_id: ObjectId
    conversation_id: ObjectId | None = None


class RevokeAdditionalDirectory(ListAdditionalDirectories):
    grant_ref: ObjectId
    expected_revision: Revision


class SelectScopeDirectory(ListAdditionalDirectories):
    scope_access: Literal["read"]
    expected_revision: Revision
    request_id: ObjectId


class AdditionalDirectories:
    def __init__(self, host, validate_directory):
        self._host = host
        self._validate_directory = validate_directory
        self._picker = Lock()

    def _request_scope(self, context):
        host = self._host
        if (context is None or context.child is not None or not context.actor.core_admin
                or host._bound_actor(context.actor.subject_id, context.actor.workspace_id) is not context.actor):
            raise FrameworkError("directory_access_denied")
        return host._bound_scope(context, "send")

    def refs(self, context, *, access):
        if access not in {"read", "write"}:
            raise FrameworkError("directory_access_denied")
        if context.child is not None or not context.actor.core_admin:
            return ()
        with self._host._guard:
            _, session = self._request_scope(context)
            return tuple(ref for ref, item in session.additional_directories.items()
                         if not item.revoked and item.subject_id == context.actor.subject_id
                         and (access == "read" or item.access == "write"))

    def file_grant_refs(self, context, *, access):
        """Ordinary file authority only; a command, attachment or limited read scope is not a directory grant."""
        return tuple(dict.fromkeys((*context.scope.directory_grant_refs, *self.refs(context, access=access))))

    def require_new_access(self, context, path, *, access):
        authority = self._host.directory_authority
        for ref in self.file_grant_refs(context, access=access):
            recorded = authority.grant_identity(context.actor, ref)
            if path.is_relative_to(recorded[0]):
                if authority.inspect_directory(recorded[0]) != recorded:
                    raise FrameworkError("directory_selection_changed")
                raise FrameworkError("engineering_directory_already_granted")

    def scoped_roots(self, context, *, action):
        """Only direct local conversation turns may borrow these particular read capabilities."""
        host = self._host
        if action not in _SCOPED_READS or not host._direct_user_context(context) or not context.actor.core_admin:
            return ()
        actor = context.actor
        with host._guard:
            if host._bound_actor(actor.subject_id, actor.workspace_id) is not actor:
                return ()
            project, session = host._bound_scope(context, "send")
            if project.owner_id != actor.subject_id or session.owner_id != actor.subject_id:
                return ()
            fenced = host._scope_grant_steers.get(context.agent_uid)
            if fenced is not None:
                agent = host._agents.owner_record(context.agent_uid)
                if agent is None or agent.turn_id == fenced:
                    return ()
            return tuple((ref, Path(item.directory), item.device, item.inode, item.version)
                         for record in (session, project) for ref, item in record.scope_grants.items()
                         if item.subject_id == actor.subject_id and not item.revoked)

    def select_scope(self, payload):
        """A native settings click opens a folder picker; renderer paths are not accepted."""
        host = self._host
        actor = self._local_actor()
        try:
            request = SelectScopeDirectory.model_validate(payload)
        except ValidationError as error:
            raise FrameworkError("directory_access_request_invalid") from error
        ref = digest(["conversation.read-only-scope.v1", actor.workspace_id, actor.subject_id, request.project_id,
                      request.conversation_id, request.request_id])[:32]

        def check():
            if self._local_actor() is not actor:
                raise FrameworkError("directory_access_denied")
            project, record = self._manage_scope(actor, request)
            if not self._owns_scope(actor, project, record):
                raise FrameworkError("directory_access_denied")
            if record.revision != request.expected_revision or ref in record.scope_grants:
                raise FrameworkError("directory_access_conflict")
            if len(record.scope_grants) >= MAX_SCOPE_GRANTS:
                raise FrameworkError("directory_access_capacity")
            return project, record

        with host._guard:
            check()
        if not self._picker.acquire(blocking=False):
            raise FrameworkError("directory_selection_busy")
        try:
            selected = host._select_directory()
            with host._guard:
                project, record = check()
                if selected is None:
                    return {"request_id": request.request_id, "status": "cancelled"}
                try:
                    path, device, inode = self._target(actor, project, str(selected))
                except (FrameworkError, *STORAGE_FAILURES, ValueError) as error:
                    raise FrameworkError("directory_access_denied") from error
                if any(not item.revoked and Path(item.directory) == path for item in record.scope_grants.values()):
                    raise FrameworkError("directory_access_conflict")
                record = self._commit_scope(record, ref, ReadOnlyScopeGrant(
                    subject_id=actor.subject_id, directory=str(path), device=device, inode=inode))
                return {"request_id": request.request_id, "status": "granted", "grant_ref": ref,
                        **self._view(actor, project, record)}
        finally:
            self._picker.release()

    def request(self, binding, *, path, access, effect_id, expected_identity, is_current):
        """The engineering runner calls this only after consuming the exact human approval."""
        host = self._host
        if (type(binding) is not InteractiveBinding or type(path) is not str or access not in {"read", "write"}
                or type(effect_id) is not str or not effect_id.isascii() or not 1 <= len(effect_id) <= 256
                or not callable(is_current)):
            raise FrameworkError("directory_access_denied")
        if is_current() is not True:
            raise FrameworkError("directory_access_denied")
        with host._guard:
            context = host._issued.get(binding)
            project, session = self._request_scope(context)
            actor = context.actor
            target = self._target(actor, project, path)
            if target != expected_identity:
                raise FrameworkError("directory_selection_changed")
            active_turn = self._active_turn(context)
            grant_ref = digest(["extra-directory.v1", actor.subject_id, project.project_id,
                                session.conversation_id, active_turn, effect_id])[:32]
            fingerprint = digest([str(target[0]), target[1], target[2], access])
            previous = session.additional_directories.get(grant_ref)
            if previous is not None:
                if previous.revoked or previous.request_sha256 != fingerprint:
                    raise FrameworkError("directory_access_denied")
                if host.directory_authority.grant_identity(actor, grant_ref) != target:
                    raise FrameworkError("directory_selection_changed")
                return self._result(grant_ref, target[0], access)
            self.require_new_access(context, target[0], access=access)
            if len(session.additional_directories) >= 64:
                raise FrameworkError("directory_access_capacity")
        if not self._picker.acquire(blocking=False):
            raise FrameworkError("directory_selection_busy")
        try:
            if is_current() is not True:
                raise FrameworkError("directory_access_denied")
            token = host._native_context.set(actor)
            try:
                response = host._native_request("directory.access.select", {
                    "directory": str(target[0]), "access": access,
                }, timeout=90.0)
            finally:
                host._native_context.reset(token)
            if type(response) is not dict or response.keys() != {"path"}:
                raise FrameworkError("directory_selection_invalid")
            if response["path"] is None:
                return {"status": "cancelled"}
            if type(response["path"]) is not str or not Path(response["path"]).is_absolute():
                raise FrameworkError("directory_selection_invalid")
            selected = host.directory_authority.inspect_directory(Path(response["path"]))
            if selected != target:
                raise FrameworkError("directory_selection_changed")
            if is_current() is not True:
                raise FrameworkError("directory_access_denied")
            with host._guard:
                project, session = self._request_scope(context)
                if self._active_turn(context) != active_turn or self._target(actor, project, path) != selected:
                    raise FrameworkError("directory_selection_changed")
                self.require_new_access(context, selected[0], access=access)
                if grant_ref in session.additional_directories or len(session.additional_directories) >= 64:
                    raise FrameworkError("directory_access_conflict")
                if is_current() is not True:
                    raise FrameworkError("directory_access_denied")
                host.directory_authority.register_directory(actor, grant_ref, *selected)
                self._commit(session, grant_ref, AdditionalDirectoryGrant(
                    subject_id=actor.subject_id, access=access, request_sha256=fingerprint))
                return self._result(grant_ref, selected[0], access)
        finally:
            self._picker.release()

    def _target(self, actor, project, path):
        candidate = self._validate_directory(path)
        owned_refs = set(self._host._directory_refs(actor, project))
        # A picker cannot silently grant another project's folder or an ancestor that contains it.
        for other in self._host._catalog.state.projects.values():
            if other.workspace_id != actor.workspace_id:
                continue
            for grant in other.directory_grants():
                root, _, _ = self._host.directory_authority.grant_identity(actor, grant.grant_ref)
                if (root.is_relative_to(candidate[0])
                        or (candidate[0].is_relative_to(root) and grant.grant_ref not in owned_refs)):
                    raise FrameworkError("directory_access_denied")
        return candidate

    def _active_turn(self, context):
        record = self._host._agents.owner_record(context.agent_uid)
        if (record is None or record.turn_id is None or record.state not in ACTIVE
                or record.state is AgentState.CANCELLING):
            raise FrameworkError("directory_access_denied")
        return record.turn_id

    @staticmethod
    def _result(grant_ref, path, access):
        return {"status": "granted", "grant_ref": grant_ref, "access": access, "display_path": str(path)}

    def dispatch(self, operation, payload, *, on_revoked=None):
        host = self._host
        actor = self._local_actor()
        try:
            request = (ListAdditionalDirectories if operation == LIST_ADDITIONAL_DIRECTORIES
                       else RevokeAdditionalDirectory).model_validate(payload)
        except ValidationError as error:
            raise FrameworkError("directory_access_request_invalid") from error
        with host._guard:
            project, record = self._manage_scope(actor, request)
            if isinstance(request, RevokeAdditionalDirectory):
                ref = request.grant_ref
                if record.revision != request.expected_revision:
                    raise FrameworkError("directory_access_conflict")
                scoped = record.scope_grants.get(ref)
                if scoped is not None:
                    if scoped.subject_id != actor.subject_id or not self._owns_scope(actor, project, record):
                        raise FrameworkError("directory_access_denied")
                    if not scoped.revoked:
                        record = self._commit_scope(record, ref, scoped.model_copy(update={
                            "version": scoped.version + 1, "revoked": True,
                        }))
                elif isinstance(record, SessionRecord) and (item := record.additional_directories.get(ref)) is not None:
                    if not item.revoked:
                        record = self._commit(record, ref, item.model_copy(update={"revoked": True}))
                        if on_revoked is not None:
                            on_revoked(record, ref)
                else:
                    raise FrameworkError("directory_access_conflict")
            return self._view(actor, project, record)

    def _local_actor(self):
        actor = self._host._actor()
        if not actor.core_admin or self._host._bound_actor(actor.subject_id, actor.workspace_id) is not actor:
            raise FrameworkError("directory_access_denied")
        return actor

    def _manage_scope(self, actor, request):
        host = self._host
        host._open()
        if request.conversation_id is not None:
            return host._session(actor, request.project_id, request.conversation_id, "manage")
        project = host._project(actor, request.project_id, "manage")
        if project.logical or project.owner_id != actor.subject_id:
            raise FrameworkError("directory_access_denied")
        return project, project

    @staticmethod
    def _owns_scope(actor, project, record):
        return project.owner_id == actor.subject_id == record.owner_id

    def _commit_scope(self, record, ref, grant):
        host = self._host
        changed = record.model_copy(update={
            "revision": record.revision + 1,
            "scope_grants": {**record.scope_grants, ref: grant},
        })
        state = host._catalog.state
        if isinstance(record, SessionRecord):
            host._catalog.commit(sessions={**state.sessions, record.conversation_id: changed})
        else:
            host._catalog.commit(projects={**state.projects, record.project_id: changed})
        host._changes.notify_all()
        return changed

    def _commit(self, session, ref, grant):
        host = self._host
        changed = session.model_copy(update={
            "revision": session.revision + 1,
            "additional_directories": {**session.additional_directories, ref: grant},
        })
        host._catalog.commit(sessions={**host._catalog.state.sessions, session.conversation_id: changed})
        host._changes.notify_all()
        return changed

    def _view(self, actor, project, record):
        rows = []
        conversation_id = None
        if isinstance(record, SessionRecord):
            conversation_id = record.conversation_id
            for ref, item in record.additional_directories.items():
                if item.revoked:
                    continue
                try:
                    path, _, _ = self._host.directory_authority.grant_identity(actor, ref)
                except (FrameworkError, OSError, RuntimeError, ValueError):
                    path = None
                rows.append({"grant_ref": ref, "access": item.access, "display_path": None if path is None else str(path)})
        if self._owns_scope(actor, project, record):
            rows.extend({"grant_ref": ref, "access": "read", "display_path": item.directory, "version": item.version}
                        for ref, item in record.scope_grants.items() if not item.revoked and item.subject_id == actor.subject_id)
        return {"project_id": project.project_id, "conversation_id": conversation_id, "revision": record.revision, "grants": rows}
