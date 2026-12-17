"""Effect owner for the interactive Workbench's own engineering tools."""

from __future__ import annotations

from contextlib import contextmanager
from dataclasses import dataclass
import mimetypes
import os
from pathlib import Path

from jsonschema import Draft202012Validator

from core.browser_security.local_document import (
    LocalDocumentError, MAX_DOCUMENT_BYTES, capture_limit, document_parts,
)
from core.yichen_llm_workbench.material_worker import DOCUMENT_PDF_MAX_INPUT_BYTES
from core.yichen_llm_workbench.v2.agent_runtime.attachments import ATTACHMENT_MATERIAL_PREFIX
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveBinding, valid_object_id
from core.yichen_llm_workbench.v2.browser_service_transport import is_conversation_browser_ref
from core.yichen_llm_workbench.v2.conversations.agents import ACTIVE, AgentConflict, AgentState
from core.yichen_llm_workbench.v2.conversations.history import _regular

from .attachments import AttachmentError
from .contracts import FrameworkError, ToolCapability
from .engineering_attachment_pdf import extract_attachment_pdf
from .engineering_files import (
    MAX_EDIT_BYTES, EngineeringBackups, ProjectFiles, comparison_path, decode_text_range, file_digest, inspect_target,
    pinned_root, safe_parts, target_file_identity,
)
from .engineering_host_commands import HostCommandLaunch, HostCommands
from .engineering_tools import (
    BROWSER_PAGE_OFFER_REF, ENGINEERING_TOOLS, NOTE_ENGINEERING_OPERATIONS, PRESENT_HTML_REF, RUN_UNSANDBOXED_COMMAND_REF,
    BrowserOfferDispatch, EngineeringUnavailable, HostCommandAuthorization,
)
from .note_tools import execute_notes, plan_notes, policy_notes
from .storage import STORAGE_FAILURES, digest


_DIRECTORY_ACTIONS = frozenset({"list_directory", "search_paths", "search_text"})
_SCOPED_READ_REASONS = {
    "list_directory": "scoped_metadata_only",
    "search_paths": "scoped_metadata_only",
    "list_zip": "scoped_metadata_only",
    "list_backups": "scoped_metadata_only",
    "read_text": "scoped_file_read",
    "read_zip_text": "scoped_archive_member_read",
}
_PROTECTED_COMPONENTS = frozenset({".git", ".agents", ".codex", ".aws", ".ssh", "runtime_state", "runtime_traces"})
_PROTECTED_SUFFIXES = (
    ("core", "llm_core", "config"),
    ("core", "beichen_hub", "sequence_protocol"),
    ("core", "yichen_llm_workbench", "config"),
)
_PROTECTED_FILES = frozenset({"channels.json", "search_channels.json", "credentials.json", ".env"})


def _protected_parts(parts):
    parts = tuple(part.casefold() for part in parts)
    return (any(part in _PROTECTED_COMPONENTS for part in parts)
            or any(parts[index:index + len(suffix)] == suffix for suffix in _PROTECTED_SUFFIXES
                   for index in range(len(parts)))
            or any(part in _PROTECTED_FILES or part.startswith(".env.") for part in parts))


@dataclass(frozen=True, slots=True)
class _Root:
    ref: str
    path: Path
    device: int
    inode: int
    scope_version: int | None = None

    @property
    def identity(self):
        return self.device, self.inode


@dataclass(frozen=True, slots=True)
class _AttachedFile:
    attachment_id: str
    name: str
    copied: bool
    target: tuple


@dataclass(frozen=True, slots=True)
class _Plan:
    action: str
    path: Path
    root: _Root | None
    target: tuple | None
    other_projects: tuple[Path, ...] = ()
    attachment: _AttachedFile | None = None
    native_file_id: tuple[int, int] | None = None
    parent_identity: tuple[int, int] | None = None
    command_revision: str | None = None
    host_command: HostCommandLaunch | None = None

    def revision(self):
        root = None if self.root is None else [self.root.ref, str(self.root.path), *self.root.identity]
        if root is not None and self.root.scope_version is not None:
            root.append(self.root.scope_version)
        attachment = None if self.attachment is None else [self.attachment.attachment_id, self.attachment.name,
                                                         self.attachment.copied]
        return digest(["conversation.engineering.v1", self.action, str(self.path), root, self.target,
                       list(map(str, self.other_projects)), attachment, self.native_file_id, self.parent_identity,
                       self.command_revision])


@dataclass(frozen=True, slots=True)
class _BrowserOfferPlan:
    arguments_sha256: str

    def revision(self):
        return digest([BROWSER_PAGE_OFFER_REF, self.arguments_sha256])


@dataclass(frozen=True, slots=True)
class EngineeringResult:
    payload: dict
    effect_ref: str | None = None


class EngineeringEffects:
    def __init__(self, host, roots):
        self.host = host
        from .note_tools import workbench_note_preferences

        self.note_preferences = workbench_note_preferences(roots.data_root / "conversation_framework")
        self._managed_project_root = roots.data_root / "project_directories" / "workspaces"
        self.backups = EngineeringBackups(roots.data_root / "conversation_engineering_backups")
        resource_root = getattr(roots, "resource_root", None)
        self._resource_root = resource_root
        protected = [roots.data_root]
        if resource_root is not None:
            protected.append(resource_root)
        for name in ("channel_config_root", "search_channel_config", "channel_permit_root", "model_asset_root", "ocr_runtime_root"):
            path = getattr(roots, name, None)
            if path is not None:
                protected.append(path)
        if roots.data_root.parent.name.casefold() == "llm-workbench" and roots.data_root.parent.parent.name.casefold() == "sidecars":
            protected.append(roots.data_root.parent.parent.parent)
        if (resource_root is not None and resource_root.name.casefold() == "_internal"
                and resource_root.parent.name.casefold() == "llm-workbench-sidecar"
                and resource_root.parent.parent.name.casefold() == "runtime"):
            protected.append(resource_root.parent.parent.parent)
        self._protected_roots = tuple(dict.fromkeys(Path(path) for path in protected))
        from .engineering_mxc import MxcCommands

        self.commands = MxcCommands.discover(resource_root=resource_root, data_root=roots.data_root,
                                             protected_roots=self._protected_roots)
        self.host_commands = HostCommands.discover(resource_root=resource_root, protected_roots=self._protected_roots)

    def command_status(self):
        from .engineering_commands import SandboxedCommands
        from .engineering_mxc import MxcCommands

        status = MxcCommands.installed_status(resource_root=self._resource_root, active=self.commands)
        return status if status is not None else SandboxedCommands.installed_status(resource_root=self._resource_root, active=None)

    @staticmethod
    def _local(path):
        if os.name != "nt":
            return
        import ctypes
        from ctypes import wintypes

        api = ctypes.WinDLL("kernel32", use_last_error=True)
        drive_type = api.GetDriveTypeW
        drive_type.argtypes = (wintypes.LPCWSTR,)
        drive_type.restype = wintypes.UINT
        if drive_type(path.anchor) != 3:  # DRIVE_FIXED
            raise EngineeringUnavailable("engineering_unsupported_volume")
        volume = api.GetVolumeInformationW
        volume.argtypes = (wintypes.LPCWSTR, wintypes.LPWSTR, wintypes.DWORD,
                           ctypes.POINTER(wintypes.DWORD), ctypes.POINTER(wintypes.DWORD),
                           ctypes.POINTER(wintypes.DWORD), wintypes.LPWSTR, wintypes.DWORD)
        volume.restype = wintypes.BOOL
        fs = ctypes.create_unicode_buffer(64)
        if not volume(path.anchor, None, 0, None, None, None, fs, len(fs)) or fs.value.casefold() != "ntfs":
            raise EngineeringUnavailable("engineering_unsupported_volume")

    def _check_write_role(self, context):
        if (not context.actor.core_admin
                or self.host._bound_actor(context.actor.subject_id, context.actor.workspace_id) is not context.actor):
            raise EngineeringUnavailable("engineering_denied")

    def _check_host_command_role(self, context):
        with self.host._guard:
            if not (self.host._local_host_command_context(context) and self.host._host_command_steering_clear(context)):
                raise EngineeringUnavailable("engineering_denied")
            _, session = self._assert_current(context)
            if session.owner_id != context.actor.subject_id:
                raise EngineeringUnavailable("engineering_denied")

    def _protect(self, path, *, grant=None, other_projects=(), directory_request=False):
        if not path.is_absolute():
            raise EngineeringUnavailable("engineering_path_unsafe")
        managed_project = (not directory_request and grant is not None and grant.path.parent == self._managed_project_root
                           and grant.ref == grant.path.name and path.is_relative_to(grant.path))
        comparable = comparison_path(path)
        if not managed_project:
            for protected in self._protected_roots:
                root = comparison_path(protected)
                if comparable.is_relative_to(root) or (directory_request and root.is_relative_to(comparable)):
                    raise EngineeringUnavailable("engineering_protected_path")
        if _protected_parts(path.parts[1:]):
            raise EngineeringUnavailable("engineering_protected_path")
        if any(comparable.is_relative_to(comparison_path(root)) for root in other_projects):
            raise EngineeringUnavailable("engineering_path_outside_grant")

    def validate_directory_request(self, value):
        path = safe_parts(value)
        if not path.is_absolute() or path == Path(path.anchor):
            raise EngineeringUnavailable("engineering_path_unsafe")
        self._protect(path, directory_request=True)
        self._local(path)
        try:
            with pinned_root(path):
                current = _regular(path, directory=True)
                return path, current.st_dev, current.st_ino
        except STORAGE_FAILURES as error:
            raise EngineeringUnavailable("engineering_path_unsafe") from error

    def _context(self, binding, ref, turn_id):
        context = self.host._issued.get(binding) if type(binding) is InteractiveBinding else None
        if (context is None or ref not in context.tool_refs or not self.host._tool_ref_current(context, ref)):
            raise EngineeringUnavailable("engineering_denied")
        self._assert_current(context, turn_id)
        return context

    def _assert_current(self, context, turn_id=None):
        try:
            project, session = self.host._bound_scope(context, "send")
            if turn_id is not None:
                agent = self.host._agents.owner_record(context.agent_uid)
                if (agent is None or agent.turn_id != turn_id or agent.state not in ACTIVE
                        or agent.state is AgentState.CANCELLING):
                    raise EngineeringUnavailable("engineering_cancelled")
            return project, session
        except (FrameworkError, AgentConflict, *STORAGE_FAILURES) as error:
            if isinstance(error, EngineeringUnavailable):
                raise
            raise EngineeringUnavailable("engineering_denied") from error

    def _projects(self, context, *, access, action=None):
        host = self.host
        with host._guard:
            project, _ = self._assert_current(context)
            scope = context.scope
            if access == "process":
                refs = () if scope.directory_grant_ref is None else (scope.directory_grant_ref,)
            else:
                refs = host._additional_directories.file_grant_refs(context, access=access)
            roots = []
            for ref in refs:
                path, device, inode = host.directory_authority.grant_identity(context.actor, ref)
                roots.append(_Root(ref, path, device, inode))
            allowed = {item.path for item in roots}
            if access == "read" and action is not None:
                roots.extend(_Root(*row) for row in host._additional_directories.scoped_roots(context, action=action))
            other_projects = set()
            for other in host._catalog.state.projects.values():
                if other.workspace_id != project.workspace_id or other.project_id == project.project_id:
                    continue
                for grant in other.directory_grants():
                    if grant.grant_ref not in refs and grant.display_path is not None:
                        path = Path(grant.display_path)
                        if path not in allowed:
                            other_projects.add(path)
            parent_project = host._catalog.state.projects.get(project.parent_project_id)
            allowed_ancestors = () if parent_project is None else tuple(
                Path(item.display_path) for item in parent_project.directory_grants() if item.display_path is not None)
            return tuple(roots), tuple(sorted(other_projects)), allowed_ancestors

    def _allow_document(self, context):
        current = self.host._visible_refs(context.actor, tool=True)
        rules = (self.host._workspace_permission_policy(context.actor.workspace_id).custom_rules
                 if context.scope.permission_mode == "custom" else {})
        # Having a read tool alone must not grant a browser presentation.
        if context.child is not None or not any(is_conversation_browser_ref(ref) and rules.get(ref) != "deny"
                for ref in current if ref in context.tool_refs):
            raise EngineeringUnavailable("engineering_denied")

    @staticmethod
    def _blocked_paths(other_projects, allowed_ancestors, root):
        return tuple(path for path in other_projects if root is None or path not in allowed_ancestors
                     or root.scope_version is not None or root.path == path or not root.path.is_relative_to(path))

    def _attachment_reference_path(self, context, attachment_id):
        actor, scope = context.actor, context.scope
        if (not valid_object_id(attachment_id) or not self.host._feature(actor, "attachment.read")
                or (context.child is not None and attachment_id not in context.child.attachment_ids)):
            raise EngineeringUnavailable("engineering_attachment_unavailable")
        owner = self.host.attachments.owner
        token = self.host._native_context.set(actor)
        try:
            with owner._lock:
                owner._allowed(scope.conversation_id, "read")
                record = owner._state(scope.conversation_id).records.get(attachment_id)
                if record is None:
                    raise EngineeringUnavailable("engineering_attachment_unavailable")
                return str(owner._record_path(scope.conversation_id, record))
        finally:
            self.host._native_context.reset(token)

    def _attachment(self, context, path, *, copied=False, attachment_id=None):
        actor, scope = context.actor, context.scope
        owner = self.host.attachments.owner
        if copied and path.parent != owner.root / "copies" / scope.conversation_id:
            return None
        if not self.host._feature(actor, "attachment.read"):
            return None
        permitted = None if context.child is None else context.child.attachment_ids
        token = self.host._native_context.set(actor)
        try:
            with owner._lock:
                owner._allowed(scope.conversation_id, "read")
                records = owner._state(scope.conversation_id).records
                if attachment_id is not None:
                    candidates = (records.get(attachment_id),)
                else:
                    candidates = (records.get(path.name),) if copied else records.values()
                for record in candidates:
                    if (record is None or (record["kind"] == "copy") != copied
                            or (permitted is not None and record["id"] not in permitted)
                            or owner._record_path(scope.conversation_id, record) != path):
                        continue
                    # Probe the drive root without changing the owner's I/O path.
                    self._local(comparison_path(path) if copied else path)
                    with pinned_root(path.parent):
                        target = inspect_target(path)
                        if (target is None or target[0] != "file" or target[1][2] != record["size"]
                                or not copied and target[1][:2] != (record["device"], record["inode"])):
                            raise EngineeringUnavailable("engineering_path_changed")
                    return _AttachedFile(record["id"], record["name"], copied, target)
        finally:
            self.host._native_context.reset(token)
        return None

    def plan(self, context, ref, arguments):
        spec = ENGINEERING_TOOLS[ref]
        if not Draft202012Validator(spec.schema).is_valid(arguments):
            raise EngineeringUnavailable("engineering_arguments_invalid")
        if ref in NOTE_ENGINEERING_OPERATIONS:
            return plan_notes(self, context, NOTE_ENGINEERING_OPERATIONS[ref], arguments)
        if ref == BROWSER_PAGE_OFFER_REF:
            if any(type(value) is not int for value in (arguments["lease"]["generation"],
                    arguments["page"]["generation"], arguments["document_generation"])):
                raise EngineeringUnavailable("engineering_arguments_invalid")
            with self.host._guard:
                self._assert_current(context)
                if not self.host._browser_page_offer_allowed(context):
                    raise EngineeringUnavailable("engineering_denied")
            return _BrowserOfferPlan(digest(arguments))
        if spec.access in {"write", "request", "process"}:
            self._check_write_role(context)
        if spec.access == "request":
            with self.host._guard:
                if context.child is not None:
                    raise EngineeringUnavailable("engineering_denied")
                project, _ = self._assert_current(context)
                path, device, inode = self.host._additional_directories._target(context.actor, project, arguments["path"])
                self.host._additional_directories.require_new_access(context, path, access=arguments["access"])
            return _Plan(spec.action, path, None, (device, inode))
        host_command = ref == RUN_UNSANDBOXED_COMMAND_REF
        if host_command:
            self._check_host_command_role(context)
            if self.host_commands is None:
                raise EngineeringUnavailable("engineering_host_command_unavailable")
        elif spec.access == "process" and self.commands is None:
            raise EngineeringUnavailable("engineering_sandbox_unavailable")
        roots, other_projects, ancestor = self._projects(context, access=spec.access, action=spec.action)
        value = arguments.get("path", ".")
        attachment_id = None
        if spec.action == "read_text" and value.startswith(ATTACHMENT_MATERIAL_PREFIX):
            attachment_id = value.removeprefix(ATTACHMENT_MATERIAL_PREFIX)
            # Run the resolved path through the existing exact-attachment and
            # protected-path checks. The ID cannot grant ordinary file access.
            value = self._attachment_reference_path(context, attachment_id)
        if os.name == "nt" and spec.action == "read_text" and value.startswith("\\\\?\\"):
            # A verbatim spelling is usable only as the exact path the copy
            # owner exposes. Never pass it on to general project resolution.
            plain = safe_parts(value[4:])
            if plain.is_absolute():
                owner = self.host.attachments.owner
                path = owner.root / "copies" / context.scope.conversation_id / plain.name
                if value == str(path) and (owned := self._attachment(context, path, copied=True,
                                                                    attachment_id=attachment_id)) is not None:
                    return _Plan(spec.action, path, None, owned.target, attachment=owned)
        raw = safe_parts(value)
        base = next((item for item in roots if item.ref == context.scope.directory_grant_ref), None)
        if not raw.is_absolute() and base is None:
            raise EngineeringUnavailable("engineering_path_outside_grant")
        path = raw if raw.is_absolute() else base.path / raw
        root = max((item for item in roots if path.is_relative_to(item.path)), key=lambda item: len(item.path.parts), default=None)
        if root is not None:
            # Rebuild from the grant's spelling, not the caller's drive/case alias.
            path = root.path / path.relative_to(root.path)
        blocked = self._blocked_paths(other_projects, ancestor, root)
        attachment_read = spec.action == "read_text" and raw.is_absolute()
        if attachment_read and (owned := self._attachment(context, path, copied=True,
                                                          attachment_id=attachment_id)) is not None:
            # Only the exact live attachment escapes the private Data root fence.
            return _Plan(spec.action, path, None, owned.target, attachment=owned)
        self._protect(path, grant=root, other_projects=blocked)
        if attachment_read and (borrowed := self._attachment(context, path, attachment_id=attachment_id)) is not None:
            return _Plan(spec.action, path, None, borrowed.target, attachment=borrowed)
        if attachment_id is not None:
            raise EngineeringUnavailable("engineering_attachment_unavailable")
        if root is None:
            raise EngineeringUnavailable("engineering_path_outside_grant")
        if ref == PRESENT_HTML_REF:
            self._allow_document(context)
        self._local(root.path)
        directory = spec.action in _DIRECTORY_ACTIONS or spec.access == "process"
        if not directory and path == root.path:
            raise EngineeringUnavailable("engineering_path_unsafe")
        with pinned_root(root.path, root.identity) as (authority, _):
            parent_path = path if directory else path.parent
            with pinned_root(parent_path) as (parent, _):
                authority.verify_live_epoch_hold()
                target = inspect_target(path)
                if directory and (target is None or target[0] != "directory"):
                    raise EngineeringUnavailable("engineering_path_unsafe")
                if not directory and target is not None and target[0] != "file":
                    raise EngineeringUnavailable("engineering_path_unsafe")
                native_file_id = target_file_identity(path) if spec.access == "write" and target is not None else None
                if spec.access == "write" and ((arguments["expected_sha256"] is None) != (target is None)):
                    raise EngineeringUnavailable("engineering_revision_conflict")
                if spec.access == "write" and target is not None and target[1][2] > MAX_EDIT_BYTES:
                    raise EngineeringUnavailable("engineering_backup_required")
                parent_info = _regular(parent_path, directory=True)
                if os.name != "nt" and parent_info.st_dev != root.device:
                    raise EngineeringUnavailable("engineering_unsupported_volume")
                parent.verify_live_epoch_hold()
        launch, command_revision = None, None
        if host_command:
            launch = self.host_commands.plan(root, path, blocked, arguments)
            command_revision = launch.revision()
        elif spec.access == "process":
            self.commands.plan(context, root, path, blocked, arguments)
            command_revision = self.commands.revision()
        return _Plan(spec.action, path, root, target, blocked, native_file_id=native_file_id,
                     parent_identity=(parent_info.st_dev, parent_info.st_ino),
                     command_revision=command_revision, host_command=launch)

    def policy_and_plan(self, context, ref, arguments):
        if context is None:
            return ToolCapability("denied"), None
        try:
            plan = self.plan(context, ref, arguments)
        except (FrameworkError, AttachmentError, *STORAGE_FAILURES, ValueError, UnicodeError) as error:
            reason = {"conversation.framework.engineering_protected_path": "protected_path",
                      "conversation.framework.engineering_backup_required": "backup_required"}.get(getattr(error, "code", None))
            return ToolCapability("denied", hard_deny_reason=reason), None
        if ref in NOTE_ENGINEERING_OPERATIONS:
            return policy_notes(plan, arguments), plan
        spec = ENGINEERING_TOOLS[ref]
        revision = plan.revision()
        if ref == BROWSER_PAGE_OFFER_REF:
            return ToolCapability("approvable", preview={"operation": spec.action,
                "page_ref": arguments["page"]["page_ref"], "document_generation": arguments["document_generation"]},
                custom="user_approval", effect_revision=revision, review_risk="medium",
                review_risk_reason="offers_ready_browser_page"), plan
        if ref == PRESENT_HTML_REF:
            return ToolCapability("approvable", preview={"operation": "present_html", "target": plan.path.name,
                "resources": [item["name"] for item in arguments.get("resources", [])]},
                custom="user_approval", effect_revision=revision, review_risk="high",
                review_risk_reason="presents_executable_document"), plan
        if spec.access == "read":
            reason = _SCOPED_READ_REASONS.get(plan.action)
            level = "low" if reason else "unknown"
            # A selected archive or attachment is not a blanket assertion
            # that content under a protected name is safe for automatic use.
            content_name = plan.attachment.name if plan.attachment is not None else arguments.get("member")
            if content_name is not None and _protected_parts(content_name.replace("\\", "/").split("/")):
                level, reason = "medium", "sensitive_named_material_read"
            elif plan.attachment is not None:
                level, reason = "low", "authorized_attachment_read"
            elif plan.action == "search_text":
                level, reason = "medium", "project_content_scan"
            preview = {"operation": plan.action, "target": str(plan.path)}
            if "member" in arguments:
                preview["member"] = arguments["member"]
            if plan.attachment is not None:
                preview["target"] = arguments["path"]
                preview["attachment_name"] = plan.attachment.name
            return ToolCapability("covered", preview=preview,
                custom="allow", effect_revision=revision, review_risk=level, review_risk_reason=reason), plan
        if spec.access == "request":
            return ToolCapability("approvable", preview={"operation": plan.action, "target": str(plan.path),
                                  "access": arguments["access"], "reason": arguments["reason"], "scope": "this_conversation_only"},
                custom="user_approval", effect_revision=revision, requires_human_approval=True, review_risk="high",
                review_risk_reason="separate_directory_authorization"), plan
        if ref == RUN_UNSANDBOXED_COMMAND_REF:
            diagnostic = plan.host_command.diagnostic
            return ToolCapability("approvable", preview=self.host_commands.preview(plan.root, plan.host_command, arguments),
                custom="user_approval", effect_revision=revision,
                requires_human_approval=not (context.scope.permission_mode == "full"
                    or (context.scope.permission_mode == "auto_review" and diagnostic is not None)),
                review_risk="low" if diagnostic else "high",
                review_risk_reason=diagnostic or "command_without_sandbox"), plan
        if spec.access == "process":
            preview = self.commands.preview(plan.root, plan.path, arguments)
            writable = arguments.get("access", "read") == "write"
            # The sandbox confines the project blast radius, but cannot prove
            # arbitrary writable code is non-destructive or recoverable.
            return ToolCapability("approvable", preview=preview, custom="user_approval", effect_revision=revision,
                requires_human_approval=writable and context.scope.permission_mode != "full",
                review_risk="high" if writable else "medium",
                review_risk_reason="sandbox_project_write" if writable else "sandbox_project_read"), plan
        preview = {"operation": plan.action, "target": str(plan.path), "expected_sha256": arguments["expected_sha256"],
                   "approval_binds_exact_arguments": True, "backs_up_existing_file": plan.target is not None}
        if "content" in arguments:
            body = arguments["content"]
            preview.update(content_preview=body[:2048], content_truncated=len(body) > 2048,
                           content_sha256=file_digest(body.encode("utf-8")), content_characters=len(body))
        if "replacements" in arguments:
            edits = arguments["replacements"]
            preview.update(replacements_preview=[{"old": item["old"][:160], "new": item["new"][:160],
                "expected_count": item["expected_count"]} for item in edits[:8]],
                replacements_truncated=len(edits) > 8 or any(len(item[key]) > 160 for item in edits[:8] for key in ("old", "new")),
                replacement_count=len(edits), replacements_sha256=digest(edits))
        if "backup_ref" in arguments:
            try:
                _, path, original_hash, size, _ = self.backups.recovery_data(
                    context.history_id, context.scope.project_id, arguments["backup_ref"])
                if comparison_path(path) != comparison_path(plan.path):
                    raise EngineeringUnavailable("engineering_backup_unavailable")
            except EngineeringUnavailable:
                return ToolCapability("denied", hard_deny_reason="backup_required"), None
            preview["restore_copy"] = {"state": "verified_owned_copy", "backup_ref": arguments["backup_ref"],
                                       "digest": original_hash, "size_bytes": size}
        if plan.target is not None:
            preview["overwrite_safety_copy"] = "required_and_verified_by_owner_before_write"
        return ToolCapability("approvable", preview=preview, custom="user_approval", effect_revision=revision,
            review_risk="medium",
            review_risk_reason="overwrites_existing_file" if plan.target is not None else "creates_new_file"), plan

    def execute(self, binding, *, turn_id, ref, arguments, plan, approved_mode, effect_id, is_cancelled,
                approval_revision=None, risk_revision=None, sequence_revision=None, sequence_observation=None,
                host_command_authorization=None, browser_offer=None):
        if ref in NOTE_ENGINEERING_OPERATIONS:
            return execute_notes(self, EngineeringResult, binding, turn_id=turn_id, ref=ref, arguments=arguments,
                plan=plan, approved_mode=approved_mode, effect_id=effect_id, is_cancelled=is_cancelled,
                approval_revision=approval_revision, risk_revision=risk_revision, sequence_revision=sequence_revision,
                sequence_observation=sequence_observation)
        offer_page = ref == BROWSER_PAGE_OFFER_REF
        if (type(plan) is not (_BrowserOfferPlan if offer_page else _Plan)
                or approved_mode not in {"allow", "user_approval", "auto_review"}):
            raise EngineeringUnavailable("engineering_denied")
        if offer_page and (type(browser_offer) is not BrowserOfferDispatch or type(sequence_revision) is not int
                or browser_offer.sequence_revision != sequence_revision):
            raise EngineeringUnavailable("engineering_denied")
        host_command = ref == RUN_UNSANDBOXED_COMMAND_REF
        if host_command and type(host_command_authorization) is not HostCommandAuthorization:
            raise EngineeringUnavailable("engineering_denied")
        with self.host._guard:
            context = self._context(binding, ref, turn_id)

        def assert_current():
            if is_cancelled():
                raise EngineeringUnavailable("engineering_cancelled")
            visibility = getattr(self.host, 'engineering_sequence_visibility', None)
            if offer_page and not callable(visibility):
                raise EngineeringUnavailable("engineering_denied")
            if callable(visibility):
                if (sequence_revision is None or (current := visibility(binding)) is None
                        or current.revision != sequence_revision):
                    raise EngineeringUnavailable("engineering_denied")
            with self.host._guard:
                current_context = self._context(binding, ref, turn_id)
                if offer_page and (current_context is not context or not self.host._browser_page_offer_allowed(context)):
                    raise EngineeringUnavailable("engineering_denied")
                if host_command:
                    self._check_host_command_role(context)
                if (risk_revision is not None and self.host._workspace_permission_policy(
                        context.actor.workspace_id).review_risk_revision != risk_revision):
                    raise EngineeringUnavailable("engineering_denied")
                if ref == PRESENT_HTML_REF:
                    self._allow_document(context)
                if (context.scope.permission_mode == "custom"
                        and self.host._workspace_permission_policy(context.actor.workspace_id).custom_rules.get(ref) == "deny"):
                    raise EngineeringUnavailable("engineering_denied")
                if not offer_page and plan.root is not None:
                    access = ENGINEERING_TOOLS[ref].access
                    if plan.root.scope_version is not None:
                        rows = self.host._additional_directories.scoped_roots(current_context, action=plan.action)
                        if ((plan.root.ref, plan.root.path, *plan.root.identity, plan.root.scope_version) not in rows):
                            raise EngineeringUnavailable("engineering_denied")
                    elif plan.root.ref not in context.scope.directory_grant_refs:
                        refs = () if access == "process" else self.host._additional_directory_refs(context, access=access)
                        if plan.root.ref not in refs:
                            raise EngineeringUnavailable("engineering_denied")

        def unchanged_project_boundaries():
            if plan.root is None:
                return
            access = ENGINEERING_TOOLS[ref].access
            roots, blocked, ancestor = self._projects(context, access=access, action=plan.action)
            if plan.root not in roots or self._blocked_paths(blocked, ancestor, plan.root) != plan.other_projects:
                raise EngineeringUnavailable("engineering_path_changed")

        if host_command:
            host_command_authorization.assert_current(plan, approved_mode)
        if not offer_page:
            assert_current()

        def require_current_policy():
            changed = "engineering_denied" if offer_page else "engineering_path_changed"
            try:
                policy, _ = self.host._tool_policy(context, ref, arguments)
                if (policy.disposition == "denied" or policy.effect_revision != plan.revision()
                        or self.host._effect_approval_revision(policy) != approval_revision
                        or self.host._tool_approval_mode(context.scope.permission_mode, policy, context=context) != approved_mode):
                    raise EngineeringUnavailable(changed)
            except (AttachmentError, *STORAGE_FAILURES) as error:
                raise EngineeringUnavailable(changed) from error

        if offer_page:
            # Serialize local permission changes/retirement with this bounded, ready-page-only callback.
            with self.host._guard:
                require_current_policy()
                assert_current()
                if sequence_observation is not None:
                    sequence_observation()
                deadline = browser_offer.deadline_unix_ms(approved_mode)
                if is_cancelled():
                    raise EngineeringUnavailable("engineering_cancelled")
                value = self.host.offer_engineering_browser_page(binding, turn_id=turn_id, effect_id=effect_id,
                    arguments=arguments, sequence_revision=sequence_revision, deadline_unix_ms=deadline)
            return EngineeringResult(value, "engineering-browser-offer:" + value["offer_ref"])

        require_current_policy()
        assert_current()

        @contextmanager
        def commit_guard():
            with self.host._guard:
                assert_current()
                unchanged_project_boundaries()
                if plan.parent_identity is not None:
                    parent = _regular(plan.path.parent, directory=True)
                    if (parent.st_dev, parent.st_ino) != plan.parent_identity:
                        raise EngineeringUnavailable("engineering_path_changed")
                yield

        if plan.action == "request_directory":
            if sequence_observation is not None:
                sequence_observation()
            def may_grant():
                try:
                    assert_current()
                except EngineeringUnavailable:
                    return False
                return True

            try:
                value = self.host.request_additional_directory(binding, path=str(plan.path), access=arguments["access"],
                    effect_id=effect_id, expected_identity=(plan.path, *plan.target), is_current=may_grant)
            except FrameworkError as error:
                if error.code in {"conversation.framework.directory_access_denied", "conversation.framework.directory_selection_changed",
                                  "conversation.framework.directory_selection_busy", "conversation.framework.directory_access_capacity",
                                  "conversation.framework.engineering_directory_already_granted"}:
                    raise EngineeringUnavailable(error.code.removeprefix("conversation.framework.")) from error
                raise
            return EngineeringResult(value, "engineering-directory:" + value["grant_ref"] if value["status"] == "granted" else None)
        if plan.attachment is not None:
            if sequence_observation is not None:
                sequence_observation()
            return EngineeringResult(self._read_attachment(context, plan, arguments, assert_current,
                                                           require_current_policy, is_cancelled))
        if plan.root is None:
            raise EngineeringUnavailable("engineering_denied")
        unchanged_project_boundaries()
        if sequence_observation is not None:
            sequence_observation()
        if plan.action in {"run_command", "run_unsandboxed_command"}:
            def command_boundary():
                assert_current()
                unchanged_project_boundaries()

            if host_command:
                commands = self.host_commands
                if commands is None:
                    raise EngineeringUnavailable("engineering_host_command_unavailable")

                def host_command_boundary():
                    command_boundary()
                    host_command_authorization.assert_current(plan, approved_mode)

                return commands.run(plan, effect_id=effect_id, assert_current=host_command_boundary,
                                    is_cancelled=is_cancelled)
            commands = self.commands
            if commands is None:
                raise EngineeringUnavailable("engineering_sandbox_unavailable")
            return commands.run(context, plan, arguments, effect_id=effect_id,
                                     assert_current=command_boundary, is_cancelled=is_cancelled)
        root = plan.root
        if plan.action == "list_backups":
            try:
                value = self.backups.list_for(context.history_id, context.scope.project_id, plan.path,
                    before=arguments.get("before"), limit=int(arguments.get("limit", 20)), assert_current=assert_current)
            except STORAGE_FAILURES as error:
                raise EngineeringUnavailable("engineering_backup_unavailable") from error
            assert_current()
            unchanged_project_boundaries()
            return EngineeringResult({**value, "relative_file": plan.path.relative_to(root.path).as_posix()})
        files = ProjectFiles(root.path, root_identity=root.identity, relative=plan.path.relative_to(root.path),
            assert_current=assert_current, protect=lambda path: self._protect(path, grant=root, other_projects=plan.other_projects))
        if ref == PRESENT_HTML_REF:
            receipt = self.host.offer_engineering_document(binding, turn_id=turn_id, effect_id=effect_id,
                grant_ref=root.ref, capture=lambda: self._capture_document(files, plan, arguments),
                commit_guard=commit_guard)
            return EngineeringResult(receipt)
        if ENGINEERING_TOOLS[ref].access == "write":
            def backup(data):
                return self.backups.save(context.history_id, context.scope.project_id, plan.path, effect_id, data)

            def restore(ref):
                return self.backups.load(context.history_id, context.scope.project_id, plan.path, ref)

            created = []
            payload, changed = files.edit(plan.action, arguments, target=plan.target, native_file_id=plan.native_file_id,
                                          commit_guard=commit_guard, backup=backup, restore=restore, created=created.append)
            payload["relative_file"] = plan.path.relative_to(root.path).as_posix()
            if created:
                self.host.original_outputs.record_created(context, turn_id, effect_id, root, files.relative, created[0], payload["sha256"])
            return EngineeringResult(payload, "engineering-file:" + digest([effect_id, str(plan.path), payload["sha256"]]) if changed else None)
        try:
            if plan.action == "read_text":
                value = files.read_text(arguments)
            elif plan.action == "list_directory":
                value = files.list_directory(arguments)
            elif plan.action in {"search_paths", "search_text"}:
                value = files.search(arguments, text=plan.action == "search_text")
            elif plan.action in {"list_zip", "read_zip_text"}:
                value = files.zip(arguments, read_text=plan.action == "read_zip_text")
            else:
                raise EngineeringUnavailable("engineering_denied")
        except STORAGE_FAILURES as error:
            raise EngineeringUnavailable("engineering_path_unavailable") from error
        assert_current()
        unchanged_project_boundaries()
        if plan.action in _DIRECTORY_ACTIONS:
            value["relative_directory"] = plan.path.relative_to(root.path).as_posix()
        else:
            value["relative_file"] = plan.path.relative_to(root.path).as_posix()
        for row in value.get("matches", ()):
            row["relative_entry"] = row["path"]
        return EngineeringResult(value)

    @staticmethod
    def _capture_document(files, plan, arguments):
        try:
            parts = document_parts(plan.path.name, arguments["expected_sha256"], arguments.get("resources", []))
            if plan.target is None:
                raise EngineeringUnavailable("engineering_path_unavailable")
            result, remaining = [], MAX_DOCUMENT_BYTES
            # The only authorized path expansion is the explicitly listed leaf
            # under the already qualified parent. No DOM text is consulted.
            for index, part in enumerate(parts):
                path = plan.path.with_name(part.name)
                limit = capture_limit(index, remaining)

                def capture(handle, size):
                    opened = os.fstat(handle.fileno())
                    if size > limit:
                        raise EngineeringUnavailable("engineering_document_limit")
                    if index == 0 and inspect_target(path) != plan.target:
                        raise EngineeringUnavailable("engineering_path_changed")
                    data = handle.read(size + 1)
                    if len(data) != size:
                        raise EngineeringUnavailable("engineering_path_changed")
                    proof = digest(["engineering-document-object.v1", opened.st_dev, opened.st_ino])
                    return part.snapshot(data, object_id=proof), size

                row, size = files._read(path, capture)
                result.append(row)
                remaining -= size
            return result
        except LocalDocumentError as error:
            raise EngineeringUnavailable("engineering_document_" + str(error)) from error
        except STORAGE_FAILURES as error:
            raise EngineeringUnavailable("engineering_path_unavailable") from error

    def _read_attachment(self, context, plan, arguments, assert_current, require_current_policy, is_cancelled):
        if "offset" not in arguments and arguments.get("start_line", 1) != 1:
            raise EngineeringUnavailable("engineering_offset_required")
        attachment = plan.attachment
        offset = int(arguments.get("offset", 0))
        signature = attachment.target[1]
        size = signature[2]
        pdf = Path(attachment.name).suffix.casefold() == ".pdf"
        if pdf and size > DOCUMENT_PDF_MAX_INPUT_BYTES:
            raise EngineeringUnavailable("engineering_attachment_pdf_too_large")
        if not pdf and offset > size:
            raise EngineeringUnavailable("engineering_range_invalid")
        media = mimetypes.guess_type(attachment.name)[0] or ""
        if not pdf and media.startswith(("image/", "audio/", "video/")):
            raise EngineeringUnavailable("engineering_not_text")
        owner = self.host.attachments.owner

        def verify_attachment():
            if self._attachment(context, plan.path, copied=attachment.copied, attachment_id=attachment.attachment_id) != attachment:
                raise EngineeringUnavailable("engineering_path_changed")

        token = self.host._native_context.set(context.actor)
        try:
            verify_attachment()
            raw = owner.read_for_tool(context.scope.conversation_id, attachment.attachment_id, signature=signature,
                                       offset=0 if pdf else offset, limit=size if pdf else min(18 * 1024, size - offset))
            if pdf:
                assert_current()
                raw, pages = extract_attachment_pdf(raw, owner_root=owner.root, is_cancelled=is_cancelled)
                size = len(raw)
                if offset > size:
                    raise EngineeringUnavailable("engineering_range_invalid")
                raw = raw[offset:offset + 18 * 1024]
                # The worker runs outside the owner's lock. Re-check the whole
                # path policy as well as the attachment after a long read.
                require_current_policy()
            else:
                verify_attachment()
        except (AttachmentError, *STORAGE_FAILURES) as error:
            raise EngineeringUnavailable("engineering_attachment_unavailable") from error
        finally:
            self.host._native_context.reset(token)
        assert_current()
        return (decode_text_range(raw, size, offset, path=attachment.name) | {"attachment_name": attachment.name}
                | ({"source_format": "pdf_text", "pages": pages} if pdf else {}))
