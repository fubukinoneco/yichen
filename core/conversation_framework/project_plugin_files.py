"""Private file effects for an explicitly admitted project Skill, not conversation tools."""

from __future__ import annotations

from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path

from core.shared.sequence_skill_wire import SkillMaterialPin
from core.shared.project_skill_file_wire import CHECK, PREFIX, OPERATION, ListFiles, NativeRead, Roots
from core.yichen_llm_workbench.v2.agent_runtime.contracts import valid_object_id

from .contracts import FrameworkActor, FrameworkError
from .engineering import _Root
from .engineering_files import MAX_EDIT_BYTES, ProjectFiles, _encoded, comparison_path, file_digest, safe_parts
from .storage import STORAGE_FAILURES, digest
from .project_skill_stage import staged_file


@dataclass(frozen=True, eq=False, slots=True)
class ProjectSkillFileAdmission:
    """Native owner receipt for one exact effect, never reconstructed from wire data."""

    actor: FrameworkActor
    project_id: str
    project_revision: int
    plugin_id: str
    skill: SkillMaterialPin
    skill_access_revision: int
    request_sha256: str


def file_request_digest(action: str, grant_ref: str, relative: str, detail: int | str) -> str:
    # List binds its page, read its byte offset, and create its exact UTF-8 bytes.
    return digest(["project.plugin.files.v1", action, grant_ref, relative, detail])


class ProjectPluginFiles:
    """A current registration still needs an independently admitted, exact native invocation.

    Under the project owner's guard, hold_admission() must hold the native
    registration/revocation boundary and yield a live receipt lookup. It returns
    the original receipt only for this explicit invocation while the linked
    project registration and exact Sequence Skill pin/use revision stay enabled.
    Prepared rows and ordinary maintenance turns cannot supply that evidence.
    """

    def __init__(self, host, *, hold_admission, hold_create=None):
        self._host = host
        self._hold_admission = hold_admission
        self._hold_create = hold_create

    @contextmanager
    def _file(self, receipt, action, grant_ref, relative, detail):
        if (type(receipt) is not ProjectSkillFileAdmission or type(receipt.actor) is not FrameworkActor
                or not receipt.actor.core_admin or type(receipt.skill) is not SkillMaterialPin
                or type(receipt.skill_access_revision) is not int or receipt.skill_access_revision < 0
                or not valid_object_id(grant_ref)):
            raise FrameworkError("project_plugin_file_denied")
        part = safe_parts(relative)
        if part.anchor or (not part.parts and (action != "list" or relative != ".")):
            raise FrameworkError("project_plugin_file_path_invalid")
        if receipt.request_sha256 != file_request_digest(action, grant_ref, relative, detail):
            raise FrameworkError("project_plugin_file_denied")
        host, actor = self._host, receipt.actor
        try:
            with host._guard, self._hold_admission() as current:
                def authorized():
                    if (current() is not receipt or host._bound_actor(actor.subject_id, actor.workspace_id) is not actor):
                        raise FrameworkError("project_plugin_file_denied")
                    host._open()
                    project = host._project(actor, receipt.project_id, "read")
                    binding = project.project_plugin
                    if (project.logical or project.parent_project_id is not None or project.revision != receipt.project_revision
                            or project.project_plugin_pending is not None or binding is None or binding.state != "active"
                            or binding.registration is None or binding.registration.skill != receipt.skill
                            or binding.skill_access_revision != receipt.skill_access_revision or binding.plugin_id != receipt.plugin_id
                            or binding.directory_access.keys() != {row.grant_ref for row in project.directory_grants()}
                            or binding.directory_access.get(grant_ref) not in (
                                ("read", "read_write") if action in {"read", "list"} else ("read_write",))):
                        raise FrameworkError("project_plugin_file_denied")
                    return project

                project = authorized()
                root = _Root(grant_ref, *host.directory_authority.grant_identity(actor, grant_ref))
                host._engineering._local(root.path)
                blocked = []
                for other in host._catalog.state.projects.values():
                    if other.workspace_id != project.workspace_id:
                        continue
                    for row in other.directory_grants():
                        if row.grant_ref == grant_ref or row.display_path is None:
                            continue
                        boundary = Path(row.display_path)
                        # A broad grant must not enter a separately granted nested tree.
                        if other is not project or comparison_path(boundary).is_relative_to(comparison_path(root.path)):
                            blocked.append(boundary)

                def check():
                    if (authorized() is not project
                            or host.directory_authority.grant_identity(actor, grant_ref) != (root.path, *root.identity)):
                        raise FrameworkError("project_plugin_file_denied")

                files = ProjectFiles(root.path, root_identity=root.identity, relative=part, assert_current=check,
                    protect=lambda path: host._engineering._protect(path, grant=root, other_projects=blocked))
                yield files, check
        except STORAGE_FAILURES as error:
            raise FrameworkError("project_plugin_file_unavailable") from error

    def list_directory(self, receipt, grant_ref: str, relative: str = ".", *, offset: int = 0, limit: int = 60) -> dict:
        if type(offset) is not int or not 0 <= offset <= 4096 or type(limit) is not int or not 1 <= limit <= 60:
            raise FrameworkError("project_plugin_file_range_invalid")
        with self._file(receipt, "list", grant_ref, relative, digest([offset, limit])) as (files, check):
            page = files.list_directory({"offset": offset, "limit": limit})
            check()
            return page

    def read_text(self, receipt, grant_ref: str, relative: str, *, offset: int = 0) -> dict:
        if type(offset) is not int or not 0 <= offset <= 2**53 - 1:
            raise FrameworkError("project_plugin_file_range_invalid")
        with self._file(receipt, "read", grant_ref, relative, offset) as (files, check):
            page = files.read_text({"offset": offset})
            check()
            return page

    def create_text(self, receipt, grant_ref: str, relative: str, content: str) -> dict:
        if self._hold_create is None:
            # A read callback can prove a momentary project/desktop identity.
            # It cannot hold Beichen's child or its core role through rename.
            raise FrameworkError("project_plugin_file_denied")
        if type(content) is not str or len(content) > MAX_EDIT_BYTES:
            raise FrameworkError("project_plugin_file_content_invalid")
        data = _encoded(content)
        revision = file_digest(data)
        with self._file(receipt, "create", grant_ref, relative, revision) as (files, check):
            @contextmanager
            def commit_guard():
                with self._host.directory_authority._hold_project_skill_grant(
                        receipt.actor, grant_ref, (files.root, *files.identity)):
                    check()
                    with self._hold_create(receipt, grant_ref, relative, content):
                        yield

            with staged_file(files, data) as publish, commit_guard():
                publish()
            return {"path": files.relative.as_posix(), "created": True, "sha256": revision, "size_bytes": len(data)}


def read_admitted_native(host, payload):
    packet = NativeRead.model_validate(payload)
    actor = host._request_actor()
    def live():
        return (actor is not None and host._project_plugin_context.get() == (actor, OPERATION, digest(payload))
                and host._bound_actor(actor.subject_id, actor.workspace_id) is actor
                and host._native_identity[0] == packet.owner_person_id and actor.workspace_id == packet.workspace_id
                and host._schedule_native_check(PREFIX + packet.challenge, CHECK))

    with host._guard:
        if not live() or not actor.core_admin:
            raise FrameworkError("project_plugin_file_denied")
        matches = [p for p in host._catalog.state.projects.values() if p.workspace_id == actor.workspace_id
                   and not p.logical and not p.deleting and p.parent_project_id is None and p.project_plugin_pending is None
                   and p.project_plugin is not None and p.project_plugin.state == "active"
                   and p.project_plugin.registration == packet.registration
                   and p.project_plugin.skill_access_revision == packet.registration.registration_revision]
        if len(matches) != 1:
            raise FrameworkError("project_plugin_file_denied")
        project = host._project(actor, matches[0].project_id, "read")
        binding, args = project.project_plugin, packet.arguments
        if binding.directory_access.keys() != {r.grant_ref for r in project.directory_grants()}:
            raise FrameworkError("project_plugin_file_denied")
        if isinstance(args, Roots):
            for ref in binding.directory_access:
                host.directory_authority.grant_identity(actor, ref)
            if not live():
                raise FrameworkError("project_plugin_file_denied")
            return {"roots": [{"grant_ref": r.grant_ref, "access": binding.directory_access[r.grant_ref]}
                              for r in project.directory_grants()]}
        detail = digest([args.offset, args.limit]) if isinstance(args, ListFiles) else args.offset
        receipt = ProjectSkillFileAdmission(actor, project.project_id, project.revision, binding.plugin_id,
            packet.registration.skill, binding.skill_access_revision, file_request_digest(args.action, args.grant_ref, args.path, detail))
        @contextmanager
        def hold():
            yield lambda: receipt if live() else None
        files = ProjectPluginFiles(host, hold_admission=hold)
        if isinstance(args, ListFiles):
            return files.list_directory(receipt, args.grant_ref, args.path, offset=args.offset, limit=args.limit)
        return files.read_text(receipt, args.grant_ref, args.path, offset=args.offset)
