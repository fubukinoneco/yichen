"""Local management of a root project's link to its original registered Sequence Skill."""
from __future__ import annotations

from collections.abc import Callable
from copy import deepcopy
from pathlib import Path
from time import time_ns
from typing import Literal, Protocol

from pydantic import Field

from .contracts import FrameworkActor, FrameworkError
from .storage import (
    MutationRecord, ProjectPluginAbsence, ProjectPluginBinding, ProjectPluginNoEffect, ProjectPluginRegistration,
    ProjectPluginWithdrawal, ProjectRecord, ProjectDirectoryRecord, STORAGE_FAILURES, digest,
)
from .wire import (
    PREFIX, PROJECT_PLUGIN_MUTATIONS, PROJECT_PLUGIN_NATIVE_COMMANDS, Digest, Mutation, ProjectPluginConvert, StrictModel,
    ProjectPluginCreate, ProjectPluginDelete, ProjectPluginMetadataUpdate, ProjectPluginReceiptLookup, ProjectUsage, parse_mutation,
)

# Only recognizable project structure is disclosed. Other documents, user folders,
# caches and secrets are not a default source of filenames or contents for a Task.
_NAV_DOCS = {"readme", "readme.md", "readme.rst", "readme.txt", "overview.md", "architecture.md", "navigation.md"}
_NAV_DIRS = ("templates", "workflows", "scripts", "docs", "src", "examples", "tools", "resources", "schemas",
             "packages", "modules", "components", "lib", "tests", "assets", "public", "bin", "include")
_NAV_PROJECT_FILES = {"makefile", "dockerfile", "cargo.toml", "pyproject.toml", "package.json", "tsconfig.json",
                      "cmakelists.txt", "requirements.txt", "go.mod", "workflow.json", "template.json"}
_NAV_CODE = {".py", ".ts", ".js", ".tsx", ".jsx", ".rs", ".go", ".java", ".kt", ".c", ".cpp", ".h",
             ".cs", ".rb", ".sh", ".ps1", ".bat", ".cmd"}
_NAV_PRIVATE = ("secret", "password", "passwd", "credential", "token", "private", "personal", "account",
                "session", "cookie", "apikey", "api_key", "api-key", "keyring", "keystore", "wallet", "user",
                "id_rsa", "id_ed25519", "backup", "history", "profile", "auth", "login")


def _navigation_rank(relative: Path, kind: str):
    name = relative.name.casefold()
    if name.startswith(".") or any(marker in name for marker in _NAV_PRIVATE):
        return None
    if kind == "directory":
        return (1, _NAV_DIRS.index(name)) if name in _NAV_DIRS else None
    if kind != "file":
        return None
    if name in _NAV_DOCS:
        return (0, name)
    if name in _NAV_PROJECT_FILES:
        return (2, name)
    suffix = relative.suffix.casefold()
    if suffix in _NAV_CODE or (suffix in {".json", ".yaml", ".yml", ".toml"} and
                               relative.parent.name.casefold() in {"templates", "workflows", "examples", "schemas"}):
        return (3, name)
    return None


class _Begin(StrictModel):
    kind: Literal["begin", "view"]


class _PublishMaterial(StrictModel):
    summary: str = Field(min_length=1, max_length=1024)
    navigation: str = Field(min_length=1, max_length=16 * 1024, repr=False)


class _Check(StrictModel):
    kind: Literal["check"]
    operation_id: Digest
    material: _PublishMaterial | None = None


class _Complete(StrictModel):
    kind: Literal["complete"]
    operation_id: Digest
    registration: ProjectPluginRegistration | None
    withdrawal: ProjectPluginWithdrawal | ProjectPluginAbsence | None
    access_revision: int | None = Field(ge=0, le=2**53 - 1)


class _NoEffect(StrictModel):
    kind: Literal["no_effect"]
    operation_id: Digest
    previous: ProjectPluginRegistration | None
    proof: Literal["local", "sequence", "unissued"] = "local"


NativeProjectPluginPhase = _Begin | _Check | _Complete | _NoEffect


class ProjectPluginSkillOwner(Protocol):
    """Private host adapter, not an operation that a renderer or model can implement.

    publish runs the caller's standard Task and registers its validated passive material at
    the original Skill owner. Both mutations must condition the actual effect on the
    current actor/installation and CAS the exact previous head. Repeating operation_id
    resolves/resumes that owner's original operation, never an independent registration.
    """

    def publish(self, *, actor: FrameworkActor, project_id: str, plugin_id: str, name: str,
                purpose: str, directory_access: dict[str, str], operation_id: str,
                previous: ProjectPluginRegistration | None, assert_current: Callable[[], None],
                ) -> ProjectPluginRegistration | ProjectPluginNoEffect: ...

    def current(self, *, actor: FrameworkActor, registration: ProjectPluginRegistration) -> int | None:
        """Exact registered head's revision. Registration is not a caller's file authority."""
        ...

    def withdraw(self, *, actor: FrameworkActor, registration: ProjectPluginRegistration,
                 operation_id: str, assert_current: Callable[[], None]) -> ProjectPluginWithdrawal | ProjectPluginNoEffect: ...


def _request(operation, payload):
    if operation not in PROJECT_PLUGIN_NATIVE_COMMANDS or type(payload) is not dict:
        raise FrameworkError("request_invalid")
    action = operation.removeprefix(PREFIX + "project.plugin.")
    model = PROJECT_PLUGIN_NATIVE_COMMANDS[operation]
    receipt = action == "receipt"
    try:
        if receipt:
            lookup = ProjectPluginReceiptLookup.model_validate(payload)
            action, payload = lookup.operation, lookup.request
            model = PROJECT_PLUGIN_MUTATIONS[action]
        if action == "update" and "mode" in payload:
            model = ProjectPluginMetadataUpdate
        request = parse_mutation(model, payload) if issubclass(model, Mutation) else model.model_validate(payload)
    except ValueError as error:
        raise FrameworkError("request_invalid") from error
    base = "project.plugin." + action
    data = request.model_dump(mode="json")
    if isinstance(request, ProjectPluginCreate) and request.directory_order is None:
        # Preserve the mutation fingerprint of clients that did not send a directory order.
        data.pop("directory_order")
    return action, request, digest([base, data]), receipt


def project_plugin_management_identity(operation: str, payload: dict) -> tuple[str, str]:
    """What the exact authenticated native frame attests, including a read-only receipt lookup."""
    action, _, request_sha, receipt = _request(operation, payload)
    return "project.plugin." + action + (".receipt" if receipt else ""), request_sha


class ProjectPluginLifecycle:
    def __init__(self, host, skill_owner, local_projection):
        self.host = host
        self.skill_owner = skill_owner
        self.local_projection = local_projection
        self._inflight: set[str] = set()

    def _registration_revision(self, actor, registration):
        if self.skill_owner is None or registration is None:
            return None
        try:
            result = self.skill_owner.current(actor=actor, registration=registration)
        except (OSError, RuntimeError, ValueError):
            return None
        return result if type(result) is int and 0 <= result <= 2**53 - 1 else None

    def list_fields(self, actor, project, *, deleted):
        if (deleted or project.logical or project.parent_project_id is not None or not actor.core_admin
                or self.local_projection is None or self.host._authorize_project_plugin_management is None
                or not self.host._project_allowed(actor, project, "manage")):
            return {}, {}
        try:
            if self.local_projection(actor) is not True:
                return {}, {}
        except (OSError, RuntimeError, ValueError):
            return {}, {}
        binding = project.project_plugin
        row = {} if binding is None else {"project_plugin": {
            "plugin_id": binding.plugin_id, "state": binding.state, "name": binding.name or project.title}}
        flags = {"inspect_project_plugin": True}
        if self.skill_owner is not None or self.host._native_project_plugin_coordinator_available():
            flags["manage_project_plugin"] = True
        if project.project_plugin_pending:
            row["project_plugin_pending"] = True
        return row, flags

    def view(self, actor, project):
        binding = project.project_plugin
        view = None
        if binding is not None:
            from .project_archive import import_receipt

            view = binding.model_dump(mode="json", exclude={"registration", "archive_skills"}, exclude_none=True)
            view["grants_complete"] = bool(binding.directory_access) and (
                binding.directory_access.keys() == {row.grant_ref for row in project.directory_grants()})
            if import_receipt(self.host, project).get("draft") is not None:
                view["archive_draft_present"] = True
            if binding.archive_skills:
                from .project_bound_skills import archive_skill_status

                view["archive_skills"] = archive_skill_status(self.host, actor, project)
            if binding.registration is not None:
                view["skill"] = binding.registration.skill.model_dump(mode="json")
                view["skill_current"] = (project.project_plugin_pending is None and view["grants_complete"] and binding.state == "active"
                    and self._registration_revision(actor, binding.registration) == binding.skill_access_revision)
        result = {"project_id": project.project_id, "revision": project.revision, "binding": view}
        if project.project_plugin_pending is not None:
            intent = self.host._catalog.state.mutations[project.project_plugin_pending]
            value = intent.response
            if intent.operation in {"project.plugin.skill.add", "project.plugin.skill.remove"}:
                result["skill_change_pending"] = {"action": intent.operation.rsplit(".", 1)[1],
                                                   "request": deepcopy(value["request"])}
            else:
                result["pending"] = {"operation": intent.operation.removeprefix("project.plugin."),
                                     "request": deepcopy(value["request"])}
        return result

    def dispatch(self, operation, payload, *, phase=None):
        action, request, request_sha, receipt = _request(operation, payload)
        host = self.host
        base = "project.plugin." + action
        auth = base + (".receipt" if receipt else "")
        if isinstance(request, ProjectPluginCreate):
            if phase is not None:
                raise FrameworkError("native_operation_denied")
            return self._create_prepared(request, request_sha)
        if phase is not None and (receipt or (phase.kind == "view") != isinstance(request, ProjectUsage)
                or isinstance(request, ProjectPluginMetadataUpdate) and phase.kind != "begin"):
            raise FrameworkError("native_operation_denied")
        capture_state, sources, paths, reconciling = None, [], [], False
        if phase is not None and phase.kind == "begin" and isinstance(request, ProjectPluginConvert):
            with host._guard:
                actor = host._project_plugin_actor(auth, request_sha)
                key = host._mutation_key(actor, request.mutation_id)
                if key not in host._catalog.state.mutations:
                    project = host._project_plugin_project(actor, request.project_id)
                    self._preflight(project, action, key, request)
                    if self._effect(request, project.project_plugin) == "publish":
                        capture_state = host._catalog.state
            if capture_state is not None:
                # File I/O does not monopolize the conversation-owner lock. A concurrent
                # catalog change invalidates the entire unpublished sample, including nested boundaries.
                sources, paths = self._capture(actor, project, action, request_sha, capture_state)
        with host._guard:
            actor = host._project_plugin_actor(auth, request_sha)
            if isinstance(request, ProjectUsage):
                project = host._project_plugin_project(actor, request.project_id, allow_deleting=True)
                result = self.view(actor, project)
                if host._project_plugin_actor(auth, request_sha) is not actor:
                    raise FrameworkError("project_plugin_management_denied")
                if phase is not None:
                    reg = project.project_plugin and project.project_plugin.registration
                    return {"view": result, "registration": reg.model_dump(mode="json") if reg else None}
                return result
            key = host._mutation_key(actor, request.mutation_id)
            state = host._catalog.state
            prior = state.mutations.get(key)
            if prior is not None and (prior.operation != base or prior.project_id != request.project_id
                                      or prior.request_sha256 != request_sha):
                raise FrameworkError("mutation_conflict")
            op_id = digest(["project.plugin.skill.v1", key, base, request_sha])
            if phase is not None and phase.kind not in {"begin", "view"} and phase.operation_id != op_id:
                raise FrameworkError("project_plugin_skill_conflict")
            if phase is not None and phase.kind == "check" and prior is not None and prior.state != "preparing":
                raise FrameworkError("project_plugin_operation_pending")
            if prior is not None and prior.state == "done" and prior.response == {"status": "rejected"}:
                if receipt or phase is not None:
                    return {"status": "rejected"}
                raise FrameworkError("project_plugin_skill_not_applied")
            # Only the original actor's exact local receipt can outlive the deleted root.
            if action == "delete" and prior is not None and prior.state == "done":
                return deepcopy(prior.response)
            project = host._project_plugin_project(actor, request.project_id, allow_deleting=action == "delete")
            if prior is not None and prior.state == "done":
                return deepcopy(prior.response)
            if receipt:
                return {"status": "pending" if prior is not None and prior.state in {"preparing", "deleting"} else "unknown"}
            if isinstance(request, ProjectPluginMetadataUpdate):
                if prior is not None:
                    raise FrameworkError("mutation_result_unknown")
                return self._commit_metadata_update(project, key, request, request_sha)
            if (prior is not None and prior.state == "preparing" and "accepted" in prior.response
                    and ("retire_draft" in prior.response or "private_material_plan" in prior.response)):
                if (action not in {"release", "delete"} or project.project_plugin_pending != key
                        or project.project_plugin.plugin_id != prior.response["plugin_id"]):
                    raise FrameworkError("project_plugin_operation_pending")
                coordinator = prior.response.get("coordinator")
                if ((phase is not None) != (coordinator is not None) or coordinator is not None
                        and coordinator != host._project_plugin_coordinator_identity(include_epoch=False)):
                    raise FrameworkError("project_plugin_management_denied")
                if phase is not None and phase.kind not in {"begin", "complete"}:
                    raise FrameworkError("project_plugin_operation_pending")
                result = self._retire_accepted(actor, key, prior, project)
                cleanup = action == "delete"
                if not cleanup:
                    return result
            elif prior is not None and prior.state == "deleting" and action == "delete":
                if phase is not None and phase.kind == "check":
                    raise FrameworkError("project_plugin_operation_pending")
                cleanup = True
            else:
                cleanup = False
                if key in self._inflight:
                    raise FrameworkError("project_plugin_operation_pending")
                fresh = prior is None
                if prior is None:
                    if phase is not None and phase.kind != "begin":
                        raise FrameworkError("mutation_result_unknown")
                    if capture_state is not None and state is not capture_state:
                        raise FrameworkError("revision_conflict")
                    prior = self._start(actor, project, action, key, request, request_sha,
                                        native=phase is not None)
                elif prior.state != "preparing" or project.project_plugin_pending != key:
                    raise FrameworkError("mutation_result_unknown")
                if phase is not None:
                    if prior.response.get("coordinator") != host._project_plugin_coordinator_identity(include_epoch=False):
                        raise FrameworkError("project_plugin_management_denied")
                    previous = project.project_plugin and project.project_plugin.registration
                    previous_wire = previous.model_dump(mode="json") if previous else None
                    if "previous" not in prior.response or previous_wire != prior.response["previous"]:
                        raise FrameworkError("project_plugin_skill_conflict")
                    effect = self._effect(request, project.project_plugin)
                    same_epoch = prior.response.get("effect_epoch") == host._project_plugin_coordinator_identity(include_epoch=True)
                    staged = prior.response.get("publish_material")
                    unissued = "publish_material" in prior.response and staged is None
                    if phase.kind == "begin":
                        plan = {"status": "pending", "effect": effect, "fresh": fresh, "operation_id": op_id,
                                "plugin_id": prior.response["plugin_id"], "project_id": project.project_id,
                                "name": prior.response.get("name") or project.title, "sources": sources if fresh else [],
                                "paths": paths if fresh else [], "previous": previous_wire}
                        if effect == "publish" and staged is not None:
                            plan["publish_recovery"] = {"state": "staged", "material": deepcopy(staged)}
                        elif effect == "publish" and not fresh and unissued:
                            plan["publish_recovery"] = {"state": "unissued"}
                        return plan
                    if phase.kind == "no_effect":
                        if (effect not in {"publish", "withdraw"}
                                or phase.proof == "local" and (not same_epoch or effect != "publish" or staged is not None)
                                or phase.proof == "unissued" and (effect != "publish" or not unissued)):
                            raise FrameworkError("project_plugin_management_denied")
                    elif phase.kind == "check":
                        material = phase.material.model_dump(mode="json") if phase.material is not None else None
                        if material is not None and (effect != "publish" or staged is not None and material != staged):
                            raise FrameworkError("project_plugin_skill_conflict")
                        if not same_epoch and effect != "withdraw" and not (effect == "publish" and material is not None and staged == material):
                            raise FrameworkError("project_plugin_management_denied")
                    reconciling = not same_epoch
                    if phase.kind == "check" or reconciling and phase.kind == "complete":
                        if request.expected_revision + int(action == "delete") != project.revision or (
                                isinstance(request, ProjectPluginConvert) and request.directory_access.keys() !=
                                {row.grant_ref for row in project.directory_grants()}):
                            raise FrameworkError("revision_conflict")
                    if phase.kind == "check":
                        if effect == "publish":
                            for ref in prior.response["grant_refs"]:
                                host.directory_authority.resolve_grant(actor, ref)
                            if material is not None and staged is None:
                                # Preserve the exact original Sequence write before authorizing its dispatch.
                                host._record_mutation(key, prior.model_copy(update={
                                    "response": {**prior.response, "publish_material": material}}))
                        return {"current": True}
                elif "coordinator" in prior.response:
                    raise FrameworkError("project_plugin_management_denied")
                self._inflight.add(key)
        if cleanup:
            return host._finish_deletion(key)
        try:
            return self._complete(actor, action, key, prior, request, phase=phase, reconciling=reconciling)
        finally:
            with host._guard:
                self._inflight.discard(key)

    def _create_prepared(self, request, request_sha):
        """Publish one visible draft, never an ordinary project or a second installation."""
        host = self.host
        with host._guard:
            actor = host._project_plugin_actor("project.plugin.create", request_sha)
            if not hasattr(host, "directory_authority") or not hasattr(host, "_project_plugin_coordinator_identity"):
                raise FrameworkError("project_plugin_management_denied")
            coordinator = host._project_plugin_coordinator_identity(include_epoch=False)
            if not host._feature(actor, "project.create") or not host._feature(actor, "project.read"):
                raise FrameworkError("project_denied")
            key = host._mutation_key(actor, request.mutation_id)
            pid = digest([key, "project"])[:32]
            plugin_id = digest([key, "project.plugin.create", pid])[:32]
            prior = host._catalog.state.mutations.get(key)
            if prior is not None:
                if prior.operation != "project.plugin.create" or prior.request_sha256 != request_sha:
                    raise FrameworkError("mutation_conflict")
                if not prior.response or prior.response.get("coordinator") != coordinator:
                    raise FrameworkError("project_plugin_management_denied")
                project = host._project_plugin_project(actor, pid)
                if not project.project_plugin or project.project_plugin.plugin_id != plugin_id:
                    raise FrameworkError("project_plugin_binding_conflict")
                return deepcopy(prior.response["creation"])
            # Native JSON maps do not retain the picker order; the first grant is the project root.
            order = request.directory_order or request.directory_selections
            picks = tuple((pick, digest([key, "project-directory", pick])[:32]) for pick in order)
            access = {ref: request.directory_selections[pick] for pick, ref in picks}
            if set(access).intersection(host._catalog.state.directory_cleanup_refs):
                host._finish_project_directory_revocations()
                if set(access).intersection(host._catalog.state.directory_cleanup_refs):
                    raise FrameworkError("project_directory_cleanup_busy")

            def reserve():
                host._project_plugin_actor("project.plugin.create", request_sha)
                host._catalog.commit(directory_cleanup_refs=sorted(set(host._catalog.state.directory_cleanup_refs) | set(access)))

            try:
                grants = host.directory_authority.resolve_project_selections(actor, pid, picks, (), reserve, for_creation=True)
                now = time_ns() // 1_000_000
                binding = ProjectPluginBinding(plugin_id=plugin_id, state="prepared", name=request.title,
                                              purpose=request.purpose, directory_access=access)
                project = ProjectRecord(project_id=pid, title=request.title, owner_id=actor.subject_id,
                    workspace_id=actor.workspace_id, created_at_unix_ms=now, updated_at_unix_ms=now, project_plugin=binding,
                    selected_directories=[ProjectDirectoryRecord(grant_ref=g.grant_ref, display_path=g.display_path) for g in grants])
                result = {"mutation_id": request.mutation_id, "project_id": pid, "plugin_id": plugin_id,
                    "publish_mutation_id": digest([key, "publish"])[:32], "revision": project.revision, "directory_access": access}
                host._project_plugin_actor("project.plugin.create", request_sha)
                host._record_mutation(key, MutationRecord(operation="project.plugin.create", request_sha256=request_sha,
                    project_id=pid, response={"coordinator": coordinator, "creation": result}), projects={**host._catalog.state.projects, pid: project},
                    directory_cleanup_refs=sorted(set(host._catalog.state.directory_cleanup_refs) - set(access)))
                return deepcopy(result)
            except (FrameworkError, *STORAGE_FAILURES):
                host._catalog.ensure_open()
                host._finish_project_directory_revocations()
                raise

    @staticmethod
    def _effect(request, previous):
        if isinstance(request, ProjectPluginConvert):
            return "publish" if previous is None or previous.registration is None or previous.purpose != request.purpose else "retain"
        return "withdraw" if previous is not None and previous.registration is not None else "none"

    def _capture(self, actor, project, action, request_sha, catalog):
        """Sample bounded text independently for every grant; this cannot acquire a turn or a file write."""
        from .engineering import _Root
        from .engineering_files import ProjectFiles, comparison_path
        from .engineering_tools import EngineeringUnavailable
        from .storage import STORAGE_FAILURES

        host = self.host
        rows, paths = [], []
        for directory in project.directory_grants():
            ref = directory.grant_ref
            try:
                root = _Root(ref, *host.directory_authority.grant_identity(actor, ref))
                host._engineering._local(root.path)
                blocked = [Path(grant.display_path) for other in catalog.projects.values()
                           if other.workspace_id == project.workspace_id for grant in other.directory_grants()
                           if grant.grant_ref != ref and grant.display_path is not None and (
                               other is not project or comparison_path(Path(grant.display_path)).is_relative_to(comparison_path(root.path)))]

                def current():
                    with host._guard:
                        if (host._project_plugin_actor("project.plugin." + action, request_sha) is not actor
                                or host._catalog.state is not catalog
                                or host.directory_authority.grant_identity(actor, ref) != (root.path, *root.identity)):
                            raise FrameworkError("project_plugin_source_changed")

                def files(relative):
                    return ProjectFiles(root.path, root_identity=root.identity, relative=relative, assert_current=current,
                        protect=lambda path: host._engineering._protect(path, grant=root, other_projects=blocked))

                queue, remaining, count = [Path(".")], 2048, 0
                path_bytes, path_count = 2048, 16
                for _ in range(4):
                    if not queue or not path_bytes or not path_count:
                        break
                    relative = queue.pop(0)
                    entries = files(relative).list_directory({"offset": 0, "limit": 60})["entries"]
                    ranked = []
                    for entry in entries:
                        child = relative / entry["name"]
                        rank = _navigation_rank(child, entry["kind"])
                        if rank is not None:
                            ranked.append((rank, child.as_posix(), child, entry["kind"]))
                    # Leave room for entries below the root instead of spending every slot on root filenames.
                    level_limit = 8 if not relative.parts and any(row[3] == "directory" for row in ranked) else path_count
                    for _, path, child, kind in sorted(ranked):
                        length = len(path.encode("utf-8"))
                        if length > min(path_bytes, 1024):
                            continue
                        if not level_limit or not path_count:
                            break
                        paths.append({"grant_ref": ref, "path": path, "kind": kind})
                        path_bytes -= length
                        path_count -= 1
                        level_limit -= 1
                        if kind == "directory":
                            queue.append(child)
                        elif child.name.casefold() in _NAV_DOCS and count < 4 and remaining:
                            try:
                                text = files(child).read_text({"offset": 0})["content"]
                            except EngineeringUnavailable as error:
                                if error.code.endswith(".engineering_not_text"):
                                    continue
                                raise
                            sample = text.encode("utf-8")[:min(1024, remaining)].decode("utf-8", errors="ignore")
                            if sample:
                                rows.append({"grant_ref": ref, "path": child.as_posix(), "text": sample})
                                remaining -= len(sample.encode("utf-8"))
                                count += 1
                current()
            except (EngineeringUnavailable, *STORAGE_FAILURES) as error:
                raise FrameworkError("project_plugin_source_unavailable") from error
        return rows, paths

    @staticmethod
    def _preflight(project, action, key, request):
        previous = project.project_plugin
        if project.project_plugin_pending is not None or project.deleting:
            raise FrameworkError("project_plugin_operation_pending")
        if request.expected_revision != project.revision:
            raise FrameworkError("revision_conflict")
        if action == "convert":
            if previous is not None:
                raise FrameworkError("project_plugin_binding_conflict")
            plugin_id = digest(["project.plugin.convert", key, project.project_id])[:32]
        else:
            if previous is None or previous.plugin_id != request.plugin_id:
                raise FrameworkError("project_plugin_binding_conflict")
            plugin_id = previous.plugin_id
        if isinstance(request, ProjectPluginConvert) and previous is not None and previous.archive_skills:
            raise FrameworkError("project_plugin_skill_kind_conflict")
        if isinstance(request, ProjectPluginConvert) and request.directory_access.keys() != {
                row.grant_ref for row in project.directory_grants()}:
            raise FrameworkError("project_plugin_directory_mismatch")
        return plugin_id

    def _commit_metadata_update(self, project, key, request, request_sha):
        # This commit has no external effect to reserve or reconcile with the Skill owner.
        plugin_id = self._preflight(project, "update", key, request)
        previous = project.project_plugin
        if previous is None or previous.registration is not None:
            raise FrameworkError("project_plugin_binding_conflict")
        binding = previous.model_copy(update={"name": request.name or previous.name, "purpose": request.purpose})
        result = {"status": "committed", "mutation_id": request.mutation_id, "project_id": project.project_id,
                  "plugin_id": plugin_id, "committed_revision": project.revision + 1}
        record = MutationRecord(operation="project.plugin.update", request_sha256=request_sha, project_id=project.project_id)
        self._commit_binding(key, record, project, binding, result)
        return deepcopy(result)

    def _start(self, actor, project, action, key, request, request_sha, *, native=False):
        host, previous = self.host, project.project_plugin
        plugin_id = self._preflight(project, action, key, request)
        if not native and self.skill_owner is None and (
                isinstance(request, ProjectPluginConvert) or previous is not None and previous.registration is not None):
            raise FrameworkError("project_plugin_skill_unavailable")
        pending = {"request": request.model_dump(mode="json"), "plugin_id": plugin_id}
        if native:
            pending["coordinator"] = host._project_plugin_coordinator_identity(include_epoch=False)
            pending["effect_epoch"] = host._project_plugin_coordinator_identity(include_epoch=True)
            pending["grant_refs"] = [grant.grant_ref for grant in project.directory_grants()]
            previous_registration = previous and previous.registration
            pending["previous"] = previous_registration.model_dump(mode="json") if previous_registration else None
            if self._effect(request, previous) == "publish":
                # Missing on legacy intents; only an explicit unissued marker can prove a write was never authorized.
                pending["publish_material"] = None
        if isinstance(request, ProjectPluginConvert):
            pending["name"] = request.name or project.title
        elif hasattr(host, "_project_archive"):
            pending["private_material_plan"] = self._capture_private_plan(project, allow_pin=True)
        intent = MutationRecord(operation="project.plugin." + action, request_sha256=request_sha,
                                project_id=project.project_id, state="preparing", response=pending)
        if isinstance(request, ProjectPluginDelete):
            # Preflight busy children and reserve their original deletion BEFORE withdrawing the Skill.
            host._prepare_delete(actor, key, request, request_sha, project, None, plugin_intent=intent)
        else:
            changed = project.model_copy(update={"project_plugin_pending": key})
            host._record_mutation(key, intent, projects={**host._catalog.state.projects, project.project_id: changed})
        return intent

    def _complete(self, actor, action, key, intent, request, *, phase=None, reconciling=False):
        host = self.host
        pid, info = intent.project_id, intent.response
        operation_id = digest(["project.plugin.skill.v1", key, intent.operation, intent.request_sha256])

        def current():
            with host._guard:
                if host._project_plugin_actor(intent.operation, intent.request_sha256) is not actor:
                    raise FrameworkError("project_plugin_management_denied")
                project = host._project_plugin_project(actor, pid, allow_deleting=action == "delete")
                if project.project_plugin_pending != key or host._catalog.state.mutations.get(key) != intent:
                    raise FrameworkError("project_plugin_operation_pending")
                return project

        project = current()
        previous = project.project_plugin
        registration = previous.registration if previous is not None else None
        changing = isinstance(request, ProjectPluginConvert)
        replace_material = changing and (registration is None or previous.purpose != request.purpose)

        def assert_current():
            live = current()
            if changing and (request.expected_revision != live.revision or request.directory_access.keys() != {
                    row.grant_ref for row in live.directory_grants()}):
                raise FrameworkError("revision_conflict")

        def checked_outcome(value):
            if type(value) is not ProjectPluginNoEffect:
                return value
            if value.previous != registration or value.operation_id != operation_id:
                raise FrameworkError("project_plugin_skill_conflict")
            with host._guard:
                project = current()
                state = host._catalog.state
                projects = dict(state.projects)
                projects[pid] = project.model_copy(update={"project_plugin_pending": None})
                changes = {}
                if action == "delete":
                    # Original cleanup cannot run in this stage. All of these rows were open
                    # when this exact delete reserved them; keep the advanced revisions.
                    targets = {pid} | {p.project_id for p in projects.values() if p.parent_project_id == pid}
                    for target in targets:
                        projects[target] = projects[target].model_copy(update={"deleting": False})
                    changes["sessions"] = {sid: (s.model_copy(update={"state": "open", "retiring_agents": []})
                        if s.project_id in targets else s) for sid, s in state.sessions.items()}
                host._record_mutation(key, intent.model_copy(update={"state": "done", "response": {"status": "rejected"}}),
                                      projects=projects, **changes)
            raise FrameworkError("project_plugin_skill_not_applied")

        try:
            if isinstance(phase, _NoEffect):
                checked_outcome(ProjectPluginNoEffect(operation_id=phase.operation_id, previous=phase.previous))
            if isinstance(phase, _Complete):
                if ((phase.registration is not None) != changing
                        or (phase.withdrawal is not None) != (not changing and registration is not None)
                        or not changing and phase.access_revision is not None
                        or changing and not replace_material and phase.registration != registration):
                    raise FrameworkError("project_plugin_skill_conflict")
            if replace_material:
                if phase is None and self.skill_owner is None:
                    raise FrameworkError("project_plugin_skill_unavailable")
                registration = phase.registration if phase is not None else checked_outcome(self.skill_owner.publish(actor=actor, project_id=pid, plugin_id=info["plugin_id"],
                    name=info["name"], purpose=request.purpose, directory_access=dict(request.directory_access),
                    operation_id=operation_id, previous=registration, assert_current=assert_current))
                if (type(registration) is not ProjectPluginRegistration or registration.operation_id != operation_id
                        or registration.skill.package_id != "user.tools.imported_agent_skill.s_yichen_project_" + info["plugin_id"]
                        or previous is not None and previous.registration is not None and (
                            registration.registration_revision <= previous.registration.registration_revision
                            or registration.skill == previous.registration.skill)):
                    raise FrameworkError("project_plugin_skill_conflict")
            if changing:
                access_revision = phase.access_revision if phase is not None else self._registration_revision(actor, registration)
            elif registration is not None:
                if phase is None and self.skill_owner is None:
                    raise FrameworkError("project_plugin_skill_unavailable")
                retired = phase.withdrawal if phase is not None else checked_outcome(self.skill_owner.withdraw(actor=actor, registration=registration,
                    operation_id=operation_id, assert_current=assert_current))
                if type(retired) is ProjectPluginWithdrawal:
                    advanced = retired.withdrawn_revision == registration.registration_revision + 1
                elif phase is not None and type(retired) is ProjectPluginAbsence:
                    advanced = retired.observed_revision > registration.registration_revision
                else:
                    advanced = False
                if not advanced or retired.registration != registration or retired.operation_id != operation_id:
                    raise FrameworkError("project_plugin_skill_conflict")
            elif previous is not None and previous.archive_skills:
                from .project_bound_skills import NOT_APPLIED, withdraw_archive_skills

                with host._guard:
                    project = current()
                    issued = info.get("archive_withdraw_issued") is True
                    if not issued:
                        info = {**info, "archive_withdraw_issued": True}
                        intent = intent.model_copy(update={"response": info})
                        host._record_mutation(key, intent)
                # An unknown acknowledgement is only reconciled, even within
                # this worker epoch. Never issue a second withdrawal.
                try:
                    withdraw_archive_skills(host, actor, project, key, previous.archive_skills, reconcile=issued)
                except FrameworkError as error:
                    if error.code != "conversation.framework." + NOT_APPLIED:
                        raise
                    checked_outcome(ProjectPluginNoEffect(operation_id=operation_id, previous=None))
        except FrameworkError as error:
            if (phase is not None and (isinstance(phase, _NoEffect) or (previous is not None and previous.archive_skills))
                    and error.code == "conversation.framework.project_plugin_skill_not_applied"):
                return {"status": "rejected"}
            raise
        except (OSError, RuntimeError, ValueError) as error:
            # No blind compensation: an acknowledgement can be lost after the original owner committed.
            raise FrameworkError("project_plugin_skill_unavailable") from error

        with host._guard:
            project = current()
            if reconciling:
                refs = [row.grant_ref for row in project.directory_grants()]
                if request.expected_revision + int(action == "delete") != project.revision or refs != info["grant_refs"]:
                    raise FrameworkError("revision_conflict")
                for ref in refs:
                    host.directory_authority.resolve_grant(actor, ref)
            binding = None
            if changing:
                grants = {row.grant_ref for row in project.directory_grants()}
                choices = {ref: access for ref, access in request.directory_access.items() if ref in grants}
                active = (access_revision is not None and request.expected_revision == project.revision
                          and bool(choices) and choices.keys() == grants)
                binding = ProjectPluginBinding(state="active" if active else "prepared", plugin_id=info["plugin_id"],
                    name=info["name"], purpose=request.purpose, directory_access=choices, registration=registration,
                    skill_access_revision=access_revision if active else None)
            revision = project.revision if action == "delete" else project.revision + 1
            result = {"status": "committed", "mutation_id": request.mutation_id, "project_id": pid,
                      "plugin_id": info["plugin_id"], "committed_revision": revision}
            proof = None
            if not changing:
                from .project_archive import import_receipt
                proof = import_receipt(host, project).get("draft")
                if "private_material_plan" not in info and hasattr(host, "_project_archive"):
                    # An older in-flight operation did not pin files before the
                    # original owner effect. Never adopt replacements on recovery.
                    info = {**info, "private_material_plan": self._capture_private_plan(project, allow_pin=False)}
            if proof is not None or info.get("private_material_plan") is not None:
                # Persist acceptance before touching a file. Only this original
                # local retirement may continue; never replay owner withdrawal.
                accepted = {**info, "accepted": result}
                if proof is not None:
                    accepted["retire_draft"] = proof
                intent = intent.model_copy(update={"response": accepted})
                host._record_mutation(key, intent)
                result = self._retire_accepted(actor, key, intent, project)
            else:
                self._commit_binding(key, intent, project, binding, result)
        return host._finish_deletion(key) if action == "delete" else deepcopy(result)

    def _capture_private_plan(self, project, *, allow_pin):
        from .project_bound_skills import capture_archive_retirement
        from .project_plugin_pages import capture_page_retirement

        pages = capture_page_retirement(self.host, project, allow_pin=allow_pin)
        skills = capture_archive_retirement(self.host, project, allow_pin=allow_pin)
        return {"pages": pages, "skills": skills} if pages is not None or skills else None

    def _retire_accepted(self, actor, key, intent, project):
        from .project_private_material import assert_owner_current, cleanup_receipt

        host, info = self.host, intent.response
        plan = info.get("private_material_plan")

        def current():
            if (host._project_plugin_actor(intent.operation, intent.request_sha256) is not actor
                    or host._catalog.state.mutations.get(key) != intent
                    or host._project_plugin_project(actor, project.project_id, allow_deleting=project.deleting) is not project
                    or project.project_plugin_pending != key):
                raise FrameworkError("project_plugin_operation_pending")
            assert_owner_current(host)

        if plan is not None:
            current()
        if "retire_draft" in info:
            from .project_archive import materials

            try:
                adapter = materials()
                if adapter is None or not hasattr(host, "_project_archive"):
                    raise RuntimeError("archive owner unavailable")
                adapter.retire_draft(host, project, info["retire_draft"])
            except (OSError, RuntimeError, ValueError) as error:
                raise FrameworkError("project_plugin_draft_cleanup_pending") from error
        result = info["accepted"]
        if plan is not None:
            from .project_bound_skills import retire_archive_copies
            from .project_plugin_pages import retire_page_copy

            states = retire_archive_copies(host, project, plan["skills"], current)
            if plan["pages"] is not None:
                states.append(retire_page_copy(host, project, plan["pages"], current))
            current()
            result = {**result, **cleanup_receipt(states)}
        self._commit_binding(key, intent, project, None, result)
        return deepcopy(result)

    def _commit_binding(self, key, intent, project, binding, result):
        host = self.host
        changed = project.model_copy(update={"project_plugin":binding, "project_plugin_pending":None,
            "revision":result["committed_revision"], "updated_at_unix_ms":time_ns() // 1_000_000})
        host._record_mutation(key, intent.model_copy(update={
            "state":"deleting" if intent.operation == "project.plugin.delete" else "done", "response":result,
        }), projects={**host._catalog.state.projects, project.project_id:changed})
