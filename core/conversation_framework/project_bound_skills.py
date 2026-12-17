"""Native project-owned admission and lifecycle for complete Agent Skills."""
from __future__ import annotations

from hashlib import sha256
from pathlib import Path
from time import time_ns

from core.shared.project_bound_skill_wire import (
    PROJECT_SKILL_LIMIT_MAX, PROJECT_SKILL_STORAGE,
    PROJECT_SKILL_ZIP_MAX_BYTES, ProjectPluginArchiveSkill, ProjectSkillSource, Slot,
)
from core.yichen_llm_workbench.v2.agent_runtime.contracts import ObjectId
from core.yichen_llm_workbench.v2.store.store import _write_pinned_regular_file_with_identity

from .contracts import FrameworkError
from .storage import MutationRecord, ProjectPluginBinding, digest
from .wire import ProjectMutation, StrictModel, parse_mutation


PREFIX = "conversation.framework.project.plugin."
GET_LIMIT = PREFIX + "skill_limit.get"
SET_LIMIT = PREFIX + "skill_limit.set"
ADD = PREFIX + "skill.add"
REMOVE = PREFIX + "skill.remove"
RECEIPT = PREFIX + "skill.receipt"
OPERATIONS = frozenset((GET_LIMIT, SET_LIMIT, ADD, REMOVE, RECEIPT))
READ_ONLY = frozenset((GET_LIMIT, RECEIPT))
LIMIT = "project_plugin_archive_skill_limit_exceeded"
NOT_APPLIED = "project_plugin_archive_skill_not_applied"
UNKNOWN = "project_plugin_archive_skill_result_unknown"
_MIXED = "project_plugin_skill_kind_conflict"


class SkillNotStaged(FrameworkError):
    """The stage call ended before any register request was issued."""

    def __init__(self):
        super().__init__(NOT_APPLIED)


def archive_skill_limit(host):
    return host._catalog.state.project_skill_limit


def check_archive_skill_capacity(host, skills, *, existing=0):
    limit = archive_skill_limit(host)
    if skills and existing + len(skills) > limit:
        raise FrameworkError(LIMIT)
    return limit


def _project_context(host, actor, project):
    if (not actor.core_admin or host._request_actor() is not actor or project.owner_id != actor.subject_id
            or project.workspace_id != actor.workspace_id or project.logical or project.parent_project_id is not None
            or project.project_plugin is None):
        raise FrameworkError("project_plugin_management_denied")
    return {"project_id": project.project_id, "plugin_id": project.project_plugin.plugin_id}


def _owner(host, actor, project, action, **arguments):
    packet = {**_project_context(host, actor, project), "action": action, **arguments}
    return host._native_request("project.archive.bound_skills", packet)


def _path(host, plugin_id, origin_ref, slot):
    return host.root.parent / PROJECT_SKILL_STORAGE / plugin_id / origin_ref / (slot + ".zip")


def _read(path, limit):
    from .project_archive import checked_file

    return checked_file(path, limit)


def _install(host, actor, project, sources, origin_ref, *, reconcile):
    if not reconcile:
        try:
            stage = _owner(host, actor, project, "bound_stage", origin_ref=origin_ref, sources=sources)
            if stage != {"state": "staged"}:
                raise ValueError("Owner did not stage the complete Skill")
        except (OSError, RuntimeError, ValueError) as error:
            # The original owner has been asked only to stage, never to register.
            raise SkillNotStaged() from error
    reply = _owner(host, actor, project, "bound_receipt" if reconcile else "bound_register",
                   origin_ref=origin_ref, sources=sources)
    if reply == {"state": "not_applied"}:
        raise FrameworkError(NOT_APPLIED)
    if not isinstance(reply, dict) or reply.keys() != {"state", "skills"} or reply["state"] != "registered":
        raise FrameworkError(UNKNOWN)
    entries = [ProjectPluginArchiveSkill.model_validate(item) for item in reply["skills"]]
    binding = project.project_plugin
    if ([{"slot": item.slot, "sha256": item.archive_sha256} for item in entries] != sources
            or any(item.origin_ref != origin_ref or not item.matches_plugin(binding.plugin_id) for item in entries)):
        raise FrameworkError(UNKNOWN)
    merged = sorted([*binding.archive_skills, *entries], key=lambda item: item.slot)
    updated = ProjectPluginBinding.model_validate({**binding.model_dump(), "archive_skills": merged, "state": "active"})
    return project.model_copy(update={"project_plugin": updated})


def _prepare(host, project, skills, origin_ref, current):
    sources, total = [], 0
    for slot, data in skills:
        total += len(data)
        if not data or total > PROJECT_SKILL_ZIP_MAX_BYTES:
            raise FrameworkError(NOT_APPLIED)
        source = ProjectSkillSource(slot=slot, sha256=sha256(data).hexdigest())
        sources.append(source.model_dump(mode="json"))
        current()
        _write_pinned_regular_file_with_identity(_path(host, project.project_plugin.plugin_id, origin_ref, slot), data,
                                                 create_only=True)
    return sources


def verify_archive_inputs(host, project, skills, import_ref):
    remaining = PROJECT_SKILL_ZIP_MAX_BYTES
    for slot, data in skills:
        path = _path(host, project.project_plugin.plugin_id, import_ref, slot)
        if not data or _read(path, remaining) != data:
            raise FrameworkError(NOT_APPLIED)
        remaining -= len(data)


def install_archive_skills(host, actor, project, skills, current, import_ref, *, reconcile=False, reuse_inputs=False):
    _project_context(host, actor, project)
    if not skills:
        return project
    current()
    if not (reconcile or reuse_inputs):
        check_archive_skill_capacity(host, skills)
        try:
            sources = _prepare(host, project, skills, import_ref, current)
            current()
        except (OSError, RuntimeError, ValueError, TypeError, KeyError) as error:
            raise FrameworkError(NOT_APPLIED) from error
    else:
        sources = [{"slot": slot, "sha256": sha256(data).hexdigest()} for slot, data in skills]
    try:
        result = _install(host, actor, project, sources, import_ref, reconcile=reconcile)
    except FrameworkError:
        raise
    except (OSError, RuntimeError, ValueError, TypeError, KeyError) as error:
        raise FrameworkError(UNKNOWN) from error
    try:
        current()
    except (OSError, RuntimeError, ValueError) as error:
        raise FrameworkError(UNKNOWN) from error
    return result


def archive_skill_status(host, actor, project):
    skills = project.project_plugin.archive_skills
    if not skills:
        return []
    wire = [item.model_dump(mode="json") for item in skills]
    try:
        reply = _owner(host, actor, project, "bound_status", skills=wire)
        rows = reply["skills"]
        borrowing = host.sequence_preference()["enabled"] is True
        if (reply.keys() != {"state", "skills"} or reply["state"] != "status" or type(rows) is not list
                or [r["slot"] for r in rows] != [item.slot for item in skills]
                or any(r.keys() != {"slot", "state", "bound", "beichen", "workbench"}
                       or any(type(r[key]) is not bool for key in ("bound", "beichen", "workbench"))
                       or r["state"] not in {"current", "not_current"} for r in rows)):
            raise ValueError("Unconfirmed original Skill status")
    except (OSError, RuntimeError, ValueError, TypeError, KeyError, AttributeError):
        rows = [{"state": "unavailable", "bound": False, "beichen": False, "workbench": False} for _ in skills]
        borrowing = False
    return [{"slot": item.slot, "name": item.name, "registration_status": row["state"],
             "bound": row["bound"], "current": row["bound"] and row["state"] == "current",
             "beichen_available": row["beichen"],
             "workbench_available": borrowing and row["workbench"]} for item, row in zip(skills, rows, strict=True)]


def capture_archive_skills(host, actor, project):
    skills = project.project_plugin.archive_skills
    if not skills:
        return []
    scope = _project_context(host, actor, project)
    status = archive_skill_status(host, actor, project)
    if any(row["registration_status"] == "unavailable" for row in status):
        raise FrameworkError(UNKNOWN)
    if not all(row["current"] for row in status):
        raise FrameworkError("project_plugin_skill_unavailable")
    files, remaining = [], PROJECT_SKILL_ZIP_MAX_BYTES
    for item in skills:
        data = _read(_path(host, scope["plugin_id"], item.origin_ref, item.slot), remaining)
        if not data or sha256(data).hexdigest() != item.archive_sha256:
            raise FrameworkError("project_plugin_skill_unavailable")
        files.append((item.slot, data))
        remaining -= len(data)
    return files


def withdraw_archive_skills(host, actor, project, mutation_ref, skills, *, reconcile):
    try:
        reply = _owner(host, actor, project, "bound_withdraw_receipt" if reconcile else "bound_withdraw",
                       mutation_ref=mutation_ref, skills=[item.model_dump(mode="json") for item in skills])
    except (OSError, RuntimeError, ValueError) as error:
        raise FrameworkError(UNKNOWN) from error
    if reply == {"state": "not_applied"}:
        raise FrameworkError(NOT_APPLIED)
    if reply != {"state": "withdrawn", "slots": [item.slot for item in skills]}:
        raise FrameworkError(UNKNOWN)


def _archive_copy_claims(host, project, selected):
    binding = project.project_plugin
    claims = {(item.origin_ref, item.slot): item.archive_sha256
              for item in (binding.archive_skills if selected is None else selected)}
    if selected is not None:
        if len(selected) != 1 or selected[0] not in binding.archive_skills:
            raise FrameworkError(UNKNOWN)
        return claims

    from .project_archive import BASE, FORMAT_V2

    # Include material journaled by this exact import even if registration was
    # declined, or an older build unbound the Skill without removing its copy.
    # Unjournaled files, other imports and current Sequence materials are not ours.
    imports = [(key, record.response) for key, record in host._catalog.state.mutations.items()
               if record.operation == BASE+"import" and record.project_id == project.project_id
               and record.response and record.response.get("format") == FORMAT_V2
               and record.response.get("plugin_id") == binding.plugin_id
               and key == digest(["project.plugin.archive.import.v2", project.workspace_id,
                                  project.owner_id, record.request_sha256])]
    if len(imports) == 1:
        key, response = imports[0]
        sources = response.get("skills")
        if type(sources) is list and len(sources) <= PROJECT_SKILL_LIMIT_MAX:
            try:
                manifest = [ProjectSkillSource.model_validate(source) for source in sources]
            except ValueError:
                manifest = []
            if all(source.slot == f"skill-{index}" for index, source in enumerate(manifest, 1)):
                for source in manifest:
                    claims.setdefault((key, source.slot), source.sha256)
    return claims


def capture_archive_retirement(host, project, *, selected=None, allow_pin=True):
    from .project_private_material import capture_file

    return [{"origin": origin, "slot": slot, "sha256": pin, "proof": (
                capture_file(_path(host, project.project_plugin.plugin_id, origin, slot), PROJECT_SKILL_ZIP_MAX_BYTES, pin)
                if allow_pin else {"state": "retained"})}
            for (origin, slot), pin in sorted(_archive_copy_claims(host, project, selected).items())]


def retire_archive_copies(host, project, plan, current, *, selected=None):
    from .project_private_material import retire_file

    claims = sorted(_archive_copy_claims(host, project, selected).items())
    if (type(plan) is not list or len(plan) != len(claims)
            or any(type(row) is not dict or row.keys() != {"origin", "slot", "sha256", "proof"}
                   or (row["origin"], row["slot"], row["sha256"]) != (origin, slot, pin)
                   for row, ((origin, slot), pin) in zip(plan, claims, strict=True))):
        raise FrameworkError(UNKNOWN)
    return [retire_file(_path(host, project.project_plugin.plugin_id, origin, slot), PROJECT_SKILL_ZIP_MAX_BYTES,
                        row["proof"], current, pin=pin) for row, ((origin, slot), pin) in zip(plan, claims, strict=True)]


class _Add(ProjectMutation):
    plugin_id: ObjectId


class _Remove(_Add):
    slot: Slot


class _Lookup(StrictModel):
    action: str
    request: dict


def _request(action, payload):
    if action not in {"add", "remove"}:
        raise FrameworkError("request_invalid")
    try:
        return parse_mutation(_Add if action == "add" else _Remove, payload)
    except ValueError as error:
        raise FrameworkError("request_invalid") from error


def _limit(host, actor, operation, payload):
    with host._guard:
        state = host._catalog.state
        value, revision = state.project_skill_limit, state.project_skill_limit_revision
        if operation == GET_LIMIT:
            if payload:
                raise FrameworkError("request_invalid")
        else:
            if (payload.keys() != {"limit", "expected_revision"} or type(payload["limit"]) is not int
                    or not 1 <= payload["limit"] <= PROJECT_SKILL_LIMIT_MAX
                    or type(payload["expected_revision"]) is not int or payload["expected_revision"] != revision
                    or revision == 2**53 - 1):
                raise FrameworkError("revision_conflict")
            if payload["limit"] != value:
                if host._project_plugin_actor(operation, digest(payload)) is not actor:
                    raise FrameworkError("project_plugin_management_denied")
                value, revision = payload["limit"], revision + 1
                host._catalog.commit(project_skill_limit=value, project_skill_limit_revision=revision)
        return {"limit": value, "revision": revision, "minimum": 1, "maximum": PROJECT_SKILL_LIMIT_MAX}


def _details(raw):
    from .project_archive_codec import inspect_packed_skills

    source = {"slot": "skill-1", "sha256": sha256(raw).hexdigest()}
    return inspect_packed_skills([source], {"skills/skill-1.zip": raw})[0]


def dispatch(host, operation, payload):
    sha = digest(payload)
    actor = host._project_plugin_actor(operation, sha)
    if operation in {GET_LIMIT, SET_LIMIT}:
        return _limit(host, actor, operation, payload)
    lookup = operation == RECEIPT
    if lookup:
        try:
            query = _Lookup.model_validate(payload)
        except ValueError as error:
            raise FrameworkError("request_invalid") from error
        action, request = query.action, _request(query.action, query.request)
    else:
        action = "add" if operation == ADD else "remove"
        request = _request(action, payload)
    wire = request.model_dump(mode="json")
    base = "project.plugin.skill." + action
    fingerprint = digest([base, wire])
    key = host._mutation_key(actor, request.mutation_id)

    def current():
        if (host._project_plugin_actor(operation, sha) is not actor
                or host._native_request("project.archive.current", {}) != {"current": True}):
            raise FrameworkError("project_plugin_management_denied")
        project = host._project_plugin_project(actor, request.project_id)
        scope = _project_context(host, actor, project)
        if scope["plugin_id"] != request.plugin_id or project.revision != request.expected_revision:
            raise FrameworkError("project_plugin_binding_conflict")
        return project

    def finish(project, intent, *, reconcile):
        from .project_private_material import cleanup_receipt

        binding = project.project_plugin
        slots = binding.archive_skills
        result = {"status": "committed", "project_id": project.project_id, "plugin_id": binding.plugin_id,
                  "mutation_id": request.mutation_id, "committed_revision": project.revision+1}
        try:
            if action == "add":
                updated = _install(host, actor, project, intent.response["skill_sources"], key, reconcile=reconcile)
                binding = updated.project_plugin
            else:
                chosen = [item for item in slots if item.slot == request.slot]
                if len(chosen) != 1:
                    raise FrameworkError(UNKNOWN)
                def still_accepted():
                    if (current() is not project or project.project_plugin_pending != key
                            or host._catalog.state.mutations.get(key) != intent):
                        raise FrameworkError(UNKNOWN)

                if "accepted" not in intent.response:
                    withdraw_archive_skills(host, actor, project, key, chosen, reconcile=reconcile)
                    still_accepted()
                    intent = intent.model_copy(update={"response": {**intent.response, "accepted": result}})
                    host._record_mutation(key, intent)
                else:
                    result = intent.response["accepted"]
                plan = intent.response.get("private_material_plan")
                # Older pending removals have no pre-withdrawal file pin.
                states = ["retained"] if plan is None else retire_archive_copies(host, project, plan, still_accepted, selected=chosen)
                result = {**result, **cleanup_receipt(states)}
                kept = [item for item in slots if item.slot != request.slot]
                binding = binding.model_copy(update={"archive_skills": kept, "state": "active" if kept else "prepared"})
        except FrameworkError as error:
            if error.code == "conversation.framework." + NOT_APPLIED:
                result = {"status": "rejected"}
            elif reconcile:
                return {"status": "pending"}
            else:
                raise
        except (OSError, RuntimeError, ValueError, TypeError, KeyError) as error:
            if reconcile:
                return {"status": "pending"}
            raise FrameworkError(UNKNOWN) from error
        try:
            if current() is not project:
                raise ValueError("Project changed after original owner dispatch")
            changed = project.model_copy(update={"project_plugin": binding, "project_plugin_pending": None,
                "revision": result.get("committed_revision", project.revision), "updated_at_unix_ms": time_ns() // 1_000_000})
            host._record_mutation(key, intent.model_copy(update={"state": "done", "response": result}),
                                  projects={**host._catalog.state.projects, project.project_id: changed})
        except (OSError, RuntimeError, ValueError) as error:
            if reconcile:
                return {"status": "pending"}
            raise FrameworkError(UNKNOWN) from error
        if result["status"] == "rejected" and not reconcile:
            raise FrameworkError(NOT_APPLIED)
        return result

    with host._guard:
        prior = host._catalog.state.mutations.get(key)
        if prior is not None and (prior.operation != base or prior.request_sha256 != fingerprint
                                  or prior.project_id != request.project_id):
            raise FrameworkError("mutation_conflict")
        if prior is not None and prior.state == "done":
            return prior.response.copy()
        if lookup and prior is None:
            return {"status": "unknown"}
        project = current()
        if prior is not None:
            if project.project_plugin_pending != key or prior.state != "preparing":
                raise FrameworkError(UNKNOWN)
            if not lookup:
                raise FrameworkError(UNKNOWN)
            return finish(project, prior, reconcile=True)
        binding = project.project_plugin
        if project.project_plugin_pending is not None:
            raise FrameworkError("project_plugin_operation_pending")
        if action == "add":
            if binding.registration is not None:
                raise FrameworkError(_MIXED)
            check_archive_skill_capacity(host, [None], existing=len(binding.archive_skills))
            used = {item.slot for item in binding.archive_skills}
            slot = next(f"skill-{i}" for i in range(1, PROJECT_SKILL_LIMIT_MAX+1) if f"skill-{i}" not in used)
        else:
            chosen = next((item for item in binding.archive_skills if item.slot == request.slot), None)
            if chosen is None:
                raise FrameworkError("project_plugin_binding_conflict")

    if action == "add":
        path = host._project_archive.pick("skill_open")
        if path is None:
            return {"status": "cancelled"}
        try:
            if Path(path).suffix.lower() != ".zip":
                raise ValueError("Expected a standard Skill ZIP")
            data = _read(path, PROJECT_SKILL_ZIP_MAX_BYTES)
            name = _details(data)["name"]
        except (OSError, RuntimeError, ValueError) as error:
            raise FrameworkError(NOT_APPLIED) from error
        message = f"绑定完整 Skill：{name}\n仅登记到当前项目，不执行内容、不授予工程目录、命令或其他工具权限。"
    else:
        message = f"解除当前项目的 Skill：{chosen.name}\n不删除原始 ZIP、项目目录或其他已登记 Skill。"
    if host._project_archive.native("confirm", message=message) != {"approved": True}:
        return {"status": "cancelled"}

    with host._guard:
        if current() is not project or key in host._catalog.state.mutations:
            raise FrameworkError("project_plugin_binding_conflict")
        fields = {"request": wire, "plugin_id": binding.plugin_id}
        if action == "add":
            check_archive_skill_capacity(host, [None], existing=len(binding.archive_skills))
            try:
                from .project_archive_codec import inspect_packed_skills

                existing = capture_archive_skills(host, actor, project)
                combined = [*existing, (slot, data)]
                inspect_packed_skills([{"slot": s, "sha256": sha256(raw).hexdigest()} for s, raw in combined],
                                      {f"skills/{s}.zip": raw for s, raw in combined})
                fields["skill_sources"] = _prepare(host, project, [(slot, data)], key, current)
            except (OSError, RuntimeError, ValueError) as error:
                raise FrameworkError(NOT_APPLIED) from error
        else:
            fields["private_material_plan"] = capture_archive_retirement(host, project, selected=[chosen])
        intent = MutationRecord(operation=base, request_sha256=fingerprint, project_id=project.project_id,
                                state="preparing", response=fields)
        staged = project.model_copy(update={"project_plugin_pending": key})
        host._record_mutation(key, intent, projects={**host._catalog.state.projects, project.project_id: staged})
        return finish(staged, intent, reconcile=False)
