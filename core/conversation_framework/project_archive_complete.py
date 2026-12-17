"""Version 2 adapter for exact complete Skills and offline project pages."""
from __future__ import annotations

from hashlib import sha256
from time import time_ns
from zipfile import BadZipFile

from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGatewayError

from .contracts import FrameworkError
from .project_archive_codec import FORMAT_V2, inspect_packed_skills, members_under, navigation_v2, require
from .project_plugin_pages import capture_archive_pages, install_archive_pages, verify_staged_archive_pages
from .storage import ProjectRecord, digest

_LIMIT = "conversation.framework.project_plugin_archive_skill_limit_exceeded"
_DECLINED = "conversation.framework.project_plugin_archive_skill_not_applied"
_UNKNOWN = "conversation.framework.project_plugin_archive_skill_result_unknown"


def skill_inputs(nav, files):
    return [(skill["slot"], files[f"skills/{skill['slot']}.zip"]) for skill in nav["skills"]]


def capacity(host, skills):
    if skills:
        from .project_bound_skills import check_archive_skill_capacity

        try:
            check_archive_skill_capacity(host, skills)
        except FrameworkError as error:
            if error.code == _LIMIT:
                return problem("not_ready", "skills", "skill_limit_exceeded", skill_limit(host))
            raise
    return None


def skill_limit(host):
    from .project_bound_skills import archive_skill_limit

    try:
        return archive_skill_limit(host)
    except (OSError, RuntimeError, ValueError):
        return None


def describe(host, nav, files, skills):
    pages = [{"page_id": page["page_id"], "title": page["title"], "entry": page["entry"],
              "asset_count": len(page["assets"]), "size_bytes": sum(
                  len(files[f"pages/{page['page_id']}/{asset['path']}"]) for asset in page["assets"])}
             for page in nav["pages"]]
    extra = {"skills": list(skills), "pages": pages}
    limit = skill_limit(host) if skills else None
    if limit is not None:
        extra["skill_limit"] = limit
    return extra


def material_sizes(nav, files):
    return {part: sum(len(data) for name, data in files.items() if name.startswith(prefix)) if nav[field] else None
            for part, prefix, field in (("skill", "skills/", "skills"), ("pages", "pages/", "pages"))}


def _bindings(project):
    return [{"slot": binding.slot, "sha256": binding.archive_sha256}
            for binding in project.project_plugin.archive_skills]


def _capture_skills(host, actor, project):
    bound = _bindings(project)
    if not bound:
        return []
    from .project_bound_skills import capture_archive_skills

    captured = capture_archive_skills(host, actor, project)
    require([{"slot": slot, "sha256": sha256(raw).hexdigest()} for slot, raw in captured] == bound)
    return captured


def capture(host, actor, project, nav_base, *, archive_receipt):
    """Read from the original owners; a missing complete material is not a v1 draft."""
    from .project_archive_material import imported_skill

    try:
        pages, files = capture_archive_pages(host, actor, project)
        captured = _capture_skills(host, actor, project)
        if not pages and not captured:
            require(archive_receipt.get("format") != FORMAT_V2)
            return None
        # Legacy navigation may contain host-local details, and its export scrubs
        # them. Do not accidentally label it a complete portable Skill.
        if project.project_plugin.registration is not None or imported_skill(host, project)["status"] != "absent":
            raise FrameworkError("project_plugin_archive_legacy_material_conflict")
        # Portable slots are consecutive even after removing an author-bound Skill.
        skills = []
        for index, (_, raw) in enumerate(captured, 1):
            slot = f"skill-{index}"
            skills.append({"slot": slot, "sha256": sha256(raw).hexdigest()})
            files[f"skills/{slot}.zip"] = raw
        nav = navigation_v2(nav_base["name"], nav_base["purpose"], nav_base["root_count"], False, skills, pages)
        return nav, files
    except FrameworkError as error:
        if error.code.endswith(".project_plugin_archive_legacy_material_conflict"):
            raise
        raise FrameworkError("project_plugin_archive_complete_material_unavailable") from error
    except (OSError, RuntimeError, ValueError) as error:
        raise FrameworkError("project_plugin_archive_complete_material_unavailable") from error


def inspect(nav, files):
    try:
        return inspect_packed_skills(nav["skills"], members_under(files, "skills/"))
    except (OSError, RuntimeError, ValueError, BadZipFile) as error:
        raise FrameworkError("project_plugin_archive_complete_material_unavailable") from error


def problem(status, phase, reason, limit=None, project=None):
    result = {"status": status, "phase": phase, "reason": reason}
    if limit is not None:
        result["skill_limit"] = limit
    if project is not None:
        result.update(project_id=project.project_id, plugin_id=project.project_plugin.plugin_id)
    return result


def success(project, nav, *, repeated=False):
    count = len(nav["skills"])
    return {"status": "already_imported" if repeated else "imported", "project_id": project.project_id,
            "plugin_id": project.project_plugin.plugin_id, "registered_skill_count": count,
            "bound_skill_count": count, "page_count": len(nav["pages"])}


def intent(nav, *, phase, plugin_id):
    return {"phase": phase, "format": FORMAT_V2, "plugin_id": plugin_id, "draft": None,
            "skills": nav["skills"], "pages_pin": digest(nav["pages"])}


def install_pages(host, actor, project, nav, files, current):
    if nav["pages"]:
        install_archive_pages(host, actor, project, nav["pages"], members_under(files, "pages/"), current)


def _original_bindings(project, nav, key):
    binding = project.project_plugin
    return (binding is not None and _bindings(project) == nav["skills"] and (not nav["skills"] or binding.state == "active")
            and all(item.origin_ref == key and item.matches_plugin(binding.plugin_id) for item in binding.archive_skills))


def verify_ready(host, actor, project, nav, key):
    if not _original_bindings(project, nav, key):
        return False
    _capture_skills(host, actor, project)
    pages, _ = capture_archive_pages(host, actor, project)
    return pages == nav["pages"]


def complete_skills(host, actor, current, key, marker, project, nav, files, *, reconcile=False, reuse_inputs=False):
    from .project_bound_skills import SkillNotStaged, install_archive_skills

    def persist(new_marker, *, updated=None):
        current()
        state = host._catalog.state
        require(state.projects[project.project_id] == project and state.mutations[key] == marker)
        changes = {"projects": {**state.projects, project.project_id: updated}} if updated is not None else {}
        host._catalog.commit(mutations={**state.mutations, key: new_marker}, **changes)

    try:
        current()
        require(marker.response["project_pin"] == digest(project.model_dump(mode="json")))
        if not verify_staged_archive_pages(host, actor, project, nav["pages"]):
            return problem("not_ready", "pages", "complete_material_unavailable", project=project)
        options = {"reuse_inputs": True} if reuse_inputs else {}
        updated = install_archive_skills(host, actor, project, skill_inputs(nav, files), current, key,
                                         reconcile=reconcile, **options)
        require(isinstance(updated, ProjectRecord) and _original_bindings(updated, nav, key)
                and updated.model_dump(exclude={"project_plugin"}) == project.model_dump(exclude={"project_plugin"})
                and updated.project_plugin.model_dump(exclude={"archive_skills", "state"}) ==
                    project.project_plugin.model_dump(exclude={"archive_skills", "state"}))
        updated = updated.model_copy(update={"revision": project.revision + 1,
                                            "updated_at_unix_ms": time_ns() // 1_000_000})
        response = intent(nav, phase="done", plugin_id=project.project_plugin.plugin_id)
        persist(marker.model_copy(update={"state": "done", "response": response}), updated=updated)
    except (OSError, RuntimeError, ValueError) as error:
        code = getattr(error, "code", None)
        if code in {_LIMIT, _DECLINED}:
            reason = "skill_limit_exceeded" if code == _LIMIT else "skill_not_applied"
            response = {**marker.response, "reason": reason}
            if isinstance(error, SkillNotStaged) and not reconcile:
                # Older readers keep treating this as retired. Never infer this
                # fact from a missing receipt, a timeout after register, or V1.
                response["register_dispatched"] = False
                reason = "skill_not_staged"
            try:
                persist(marker.model_copy(update={"state": "retired", "response": response}))
            except (OSError, RuntimeError, ValueError):
                return problem("unknown", "skills", "skill_result_unknown")
            return problem("not_ready", "skills", reason, skill_limit(host) if code == _LIMIT else None, project)
        return problem("unknown", "skills", "skill_result_unknown")
    return success(updated, nav, repeated=reconcile)


def _resume_before_register(host, actor, current, key, marker, project, nav, files):
    from .project_bound_skills import verify_archive_inputs

    response = marker.response
    inputs = skill_inputs(nav, files)
    if (not inputs or response.get("phase") != "skills"
            or response.get("project_pin") != digest(project.model_dump(mode="json"))
            or project.project_plugin.state != "prepared" or project.project_plugin.archive_skills):
        return problem("not_ready", "verify", "original_material_changed", project=project)
    blocked = capacity(host, inputs)
    if blocked is not None:
        return blocked
    current()
    approved = host._project_archive.native("confirm", message=(
        f"继续导入「{project.title}」？上次在注册前停止。将核对已保存的材料，向原项目注册并绑定 {len(inputs)} 个 Skill。"
        "不另建项目、不复制目录或对话、不执行 Skill，也不增加目录权限。"))
    if approved != {"approved": True}:
        return {"status": "cancelled"}
    current()
    state = host._catalog.state
    require(state.projects.get(project.project_id) == project and state.mutations.get(key) == marker)
    try:
        for grant in project.directory_grants():
            host.directory_authority.resolve_grant(actor, grant.grant_ref)
        verify_archive_inputs(host, project, inputs, key)
        require(verify_staged_archive_pages(host, actor, project, nav["pages"]))
    except (OSError, RuntimeError, ValueError):
        return problem("not_ready", "verify", "original_material_changed", project=project)
    # Consume the proof *before* dispatch. A crash from here on allows
    # only reconciliation with the original owner's exact receipt.
    pending = marker.model_copy(update={"state": "preparing", "response": {
        name: value for name, value in response.items() if name not in ("reason", "register_dispatched")}})
    current()
    host._catalog.commit(mutations={**state.mutations, key: pending})
    return complete_skills(host, actor, current, key, pending, project, nav, files, reuse_inputs=True)


def prior_import(host, actor, current, key, marker, nav, files):
    response = marker.response or {}
    project = host._catalog.state.projects.get(marker.project_id)
    if project is None or project.deleting or project.project_plugin is None or project.project_plugin_pending is not None or (
        project.owner_id, project.workspace_id, project.project_plugin.plugin_id
    ) != (actor.subject_id, actor.workspace_id, response.get("plugin_id")):
        if marker.state == "preparing" and response.get("phase") == "files":
            return problem("unknown", "files", "partial_retained")
        return problem("not_ready", "project", "original_binding_unavailable")
    require(response.get("format") == FORMAT_V2 and response.get("skills") == nav["skills"]
            and response.get("pages_pin") == digest(nav["pages"]))
    require(host._project_plugin_project(actor, project.project_id) == project)
    if marker.state == "retired":
        reason = response.get("reason")
        require(reason in {"skill_limit_exceeded", "skill_not_applied"})
        if reason == "skill_not_applied" and response.get("register_dispatched") is False:
            return _resume_before_register(host, actor, current, key, marker, project, nav, files)
        return problem("not_ready", "skills", reason, skill_limit(host) if reason == "skill_limit_exceeded" else None, project)
    if marker.state == "preparing":
        if response["phase"] == "skills" and nav["skills"]:
            # Only the exact original receipt may unblock this stage. No redispatch.
            return complete_skills(host, actor, current, key, marker, project, nav, files, reconcile=True)
        return problem("unknown", response["phase"], "partial_retained", project=project)
    require(marker.state == "done")
    try:
        ready = verify_ready(host, actor, project, nav, key)
        current()
    except SidecarHostGatewayError:
        return problem("unknown", "verify", "current_state_unconfirmed")
    except FrameworkError as error:
        if error.code == _UNKNOWN:
            return problem("unknown", "verify", "current_state_unconfirmed")
        return problem("not_ready", "verify", "complete_material_unavailable")
    except (OSError, RuntimeError, ValueError):
        return problem("not_ready", "verify", "complete_material_unavailable")
    if not ready:
        return problem("not_ready", "verify", "original_material_changed", project=project)
    return success(project, nav, repeated=True)
