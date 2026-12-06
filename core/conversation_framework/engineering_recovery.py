"""Native-owner export of an original backup without resuming a turn."""

from base64 import b64encode
from collections import OrderedDict
from pathlib import Path
from threading import RLock
from typing import Annotated

from pydantic import Field, StringConstraints, ValidationError

from core.yichen_llm_workbench.v2.agent_runtime.contracts import ConversationRequest, ObjectId

from .contracts import FrameworkError
from .engineering_files import MAX_EDIT_BYTES, comparison_path, file_digest, pinned_root
from .engineering_tools import EngineeringUnavailable
from .storage import STORAGE_FAILURES


LIST_BACKUPS = "conversation.framework.engineering.backups.list"
EXPORT_BACKUP = "conversation.framework.engineering.backup.export"
OPERATIONS = frozenset({LIST_BACKUPS, EXPORT_BACKUP})
_Ref = Annotated[str, StringConstraints(pattern=r"^[a-f0-9]{64}$")]


class _List(ConversationRequest):
    before: _Ref | None = None
    limit: int = Field(default=20, ge=1, le=50)


class _Export(ConversationRequest):
    backup_ref: _Ref
    request_id: ObjectId


class EngineeringRecovery:
    def __init__(self, host, engineering):
        self.host = host
        self.engineering = engineering
        self._guard = RLock()
        self._requests = OrderedDict()
        self._picker_active = False

    def _context(self, actor, request):
        host = self.host
        with host._guard:
            if not actor.core_admin or host._bound_actor(actor.subject_id, actor.workspace_id) is not actor:
                raise FrameworkError("engineering_backup_denied")
            project, session = host._session(actor, request.project_id, request.conversation_id, "send")
            from .owner import _BindingContext

            agent = host._agents.owner_record(session.agent_uid)
            if agent is None or agent.manager_uid is not None or agent.owner_epoch != session.owner_epoch:
                raise FrameworkError("engineering_backup_denied")
            scope = host._scope(actor, project, session)
            return _BindingContext(actor, scope, agent.uid, host._permission_stamp(actor, project, session),
                                   (), (), agent.uid, agent.owner_epoch)

    def _target(self, context, path):
        roots, other_projects, ancestor = self.engineering._projects(context, access="read")
        comparable = comparison_path(path)
        root = max((item for item in roots if comparable.is_relative_to(comparison_path(item.path))),
                   key=lambda item: len(item.path.parts), default=None)
        if root is None:
            raise EngineeringUnavailable("engineering_backup_denied")
        relative = comparable.relative_to(comparison_path(root.path))
        if not relative.parts:
            raise EngineeringUnavailable("engineering_backup_denied")
        path = root.path / relative
        blocked = self.engineering._blocked_paths(other_projects, ancestor, root)
        self.engineering._protect(path, grant=root, other_projects=blocked)
        self.engineering._local(root.path)
        with pinned_root(root.path, root.identity) as (authority, _):
            ancestor_path = path.parent
            while ancestor_path != root.path and not ancestor_path.exists() and not ancestor_path.is_symlink():
                ancestor_path = ancestor_path.parent
            with pinned_root(ancestor_path):
                authority.verify_live_epoch_hold()
                return root, relative.as_posix()

    @staticmethod
    def _receipt(request, result, size):
        if type(result) is not dict:
            raise FrameworkError("engineering_backup_export_unknown")
        if result not in ({"status": "cancelled"}, {"status": "rejected"}):
            if (result.keys() != {"status", "display_name", "size_bytes"} or result["status"] != "saved"
                    or type(result["display_name"]) is not str or not 1 <= len(result["display_name"]) <= 260
                    or Path(result["display_name"]).name != result["display_name"] or type(result["size_bytes"]) is not int
                    or result["size_bytes"] != size or size > MAX_EDIT_BYTES):
                raise FrameworkError("engineering_backup_export_unknown")
        return {**result, "request_id": request.request_id}

    def dispatch(self, operation, payload):
        try:
            request = (_List if operation == LIST_BACKUPS else _Export).model_validate(payload)
        except ValidationError as error:
            raise FrameworkError("engineering_backup_request_invalid") from error
        actor = self.host._actor()
        context = self._context(actor, request)

        def live():
            if self._context(actor, request).permission_revision != context.permission_revision:
                raise FrameworkError("engineering_backup_denied")

        if isinstance(request, _List):
            try:
                result = self.engineering.backups.list_recovery(context.history_id, context.scope.project_id, before=request.before,
                    limit=request.limit, authorize_target=lambda path: self._target(context, path)[1], assert_current=live)
                live()
                return result
            except STORAGE_FAILURES as error:
                raise FrameworkError("engineering_backup_unavailable") from error
        key = (actor, context.history_id, request.request_id)
        with self._guard:
            prior = self._requests.get(key)
            if prior is not None:
                ref, result = prior
                if ref != request.backup_ref:
                    raise FrameworkError("engineering_backup_request_conflict")
                if result is None:
                    raise FrameworkError("engineering_backup_export_unknown")
                return dict(result)
            if self._picker_active:
                raise FrameworkError("engineering_backup_export_capacity")
        try:
            data, path, _, _, _ = self.engineering.backups.recovery_data(context.history_id, context.scope.project_id, request.backup_ref)
            self._target(context, path)
            live()
        except STORAGE_FAILURES as error:
            raise FrameworkError("engineering_backup_unavailable") from error
        with self._guard:
            if key in self._requests or self._picker_active:
                raise FrameworkError("engineering_backup_export_unknown")
            while len(self._requests) >= 128:
                self._requests.popitem(last=False)
            self._requests[key] = (request.backup_ref, None)
            self._picker_active = True
        # Native host never accepts a save destination in this payload. The
        # Save As picker is the explicit human action and native write owner.
        try:
            result = self.host._native_request("engineering.backup.save", {"project_id": request.project_id,
                "conversation_id": request.conversation_id, "backup_ref": request.backup_ref,
                "bytes_base64": b64encode(data).decode("ascii"), "sha256": file_digest(data),
                "protected_roots": list(map(str, self.engineering._protected_roots))}, timeout=90.0)
            reply = self._receipt(request, result, len(data))
            with self._guard:
                self._requests[key] = (request.backup_ref, reply)
            return dict(reply)
        except FrameworkError:
            raise
        except Exception as error:
            raise FrameworkError("engineering_backup_export_unknown") from error
        finally:
            with self._guard:
                self._picker_active = False
