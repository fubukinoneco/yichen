"""Authenticated local project distribution. Archive content is never a grant, plugin code or executable Skill."""
from __future__ import annotations

from contextlib import contextmanager
from hashlib import sha256
from importlib import import_module
import os
from pathlib import Path
from threading import Lock
from time import monotonic, time_ns
from uuid import uuid4

from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGatewayError
from .contracts import FrameworkError
from .engineering import _Root
from .engineering_files import ProjectFiles, _stat_kind, comparison_path, pinned_root, safe_parts
from .project_archive_codec import MAX_BYTES, MAX_MEMBERS, decode, encode, navigation, relative, require
from .storage import MutationRecord, ProjectDirectoryRecord, ProjectPluginBinding, ProjectRecord, digest
from core.yichen_llm_workbench.v2.conversations.history import _signature

BASE = "conversation.framework.project.plugin.archive."
OPERATIONS = {BASE + op for op in ("preview_import", "preview_export", "import", "export", "inspect_skill")}


def import_receipt(host, project):
    plugin = project.project_plugin
    if plugin is not None:
        for record in host._catalog.state.mutations.values():
            if (record.operation == BASE+"import" and record.project_id == project.project_id
                    and record.state in {"preparing", "done"} and record.response
                    and record.response.get("plugin_id") == plugin.plugin_id):
                return record.response
    return {}


def materials():
    try:
        return import_module(".project_archive_material", __package__)
    except ModuleNotFoundError as error:
        if error.name != __package__ + ".project_archive_material":
            raise
        return None


def validate(kind, data):
    owner = materials()
    require(owner is not None)
    owner.validate(kind, data)


def description(nav, sizes, token):
    return {"status": "preview", "preview_ref": token, "name": nav["name"], "purpose": nav["purpose"],
            "roots": [{"slot": f"root-{i}", "label": f"目录 {i}"} for i in range(1, nav["root_count"]+1)],
            "parts": {key: {"present": size is not None, "size_bytes": size} for key, size in sizes.items()},
            "presentations": {"plugin": True, "component": True}}


def checked_file(path, limit):
    with pinned_root(path.parent) as (_, fd):
        st = path.lstat()
        require(_stat_kind(st) == "file" and st.st_size <= limit)
        tree = ProjectFiles(path.parent, root_identity=_signature(path.parent.stat())[:2], relative=Path(path.name),
                            assert_current=lambda: None, protect=lambda _: None)
        def read(handle, size):
            require(size == st.st_size and _signature(os.fstat(handle.fileno())) == _signature(st))
            result = handle.read(size+1)
            require(len(result) == size)
            return result
        return tree._read(path, read)


def new_file(path, data, current):
    @contextmanager
    def guard():
        current()
        yield
    root = path.parent
    return ProjectFiles(root, root_identity=_signature(root.stat())[:2], relative=Path(path.name),
                 assert_current=current, protect=lambda _: None)._create(data, guard)


class ProjectArchive:
    def __init__(self, host, data_root):
        self.host, self.data = host, Path(data_root)
        self.previews = {}
        self.lock = Lock()

    def native(self, operation, **payload):
        try:
            return self.host._native_request("project.archive." + operation, payload, timeout=90.0)
        except SidecarHostGatewayError as error:
            if operation in {"open", "save", "parent", "bind", "confirm"}:
                if error.code == "sidecar.host_request_timed_out":
                    raise FrameworkError("project_plugin_archive_dialog_timed_out") from error
                if error.code == "conversation.framework.project_plugin_archive_dialog_busy":
                    raise FrameworkError("project_plugin_archive_dialog_busy") from error
            raise

    def pick(self, op, **kwargs):
        out = self.native(op, **kwargs)
        require(type(out) is dict and out.keys() == {"path"})
        if out["path"] is None:
            return None
        require(type(out["path"]) is str)
        path = Path(out["path"])
        require(path.is_absolute() and path != Path(path.anchor))
        self.host._engineering._local(path)
        return path

    def project(self, actor, pid, revision):
        p = self.host._project_plugin_project(actor, pid)
        require(p.owner_id == actor.subject_id and p.revision == revision and p.project_plugin is not None
                and p.project_plugin_pending is None)
        return p

    def trees(self, actor, project, capture):
        host = self.host
        result, total, count = {}, 0, 0
        roots = project.directory_grants()
        for i, row in enumerate(roots, 1):
            root = _Root(row.grant_ref, *host.directory_authority.grant_identity(actor, row.grant_ref))
            host._engineering._local(root.path)
            blocked = [Path(other.display_path) for p in host._catalog.state.projects.values()
                       for other in p.directory_grants() if other.display_path and other.grant_ref != row.grant_ref
                       and (p.project_id != project.project_id or
                            comparison_path(Path(other.display_path)).is_relative_to(comparison_path(root.path)))]
            protect = lambda path: host._engineering._protect(path, grant=root, other_projects=blocked)
            protect(root.path)
            with pinned_root(root.path, root.identity):
                stack = [root.path]
                while stack:
                    parent = stack.pop()
                    with pinned_root(parent) as (_, fd), os.scandir(parent if fd is None else fd) as entries:
                        for entry in entries:
                            count += 1
                            require(count + 3 < MAX_MEMBERS)
                            path = parent / entry.name
                            rel = relative(path.relative_to(root.path).as_posix())
                            # Protected data and separately granted nested projects do not belong to this root.
                            try:
                                protect(path)
                            except FrameworkError as error:
                                if error.code.endswith((".engineering_protected_path", ".engineering_path_outside_grant")):
                                    continue
                                raise
                            info = path.lstat() if fd is None else entry.stat(follow_symlinks=False)
                            kind = _stat_kind(info)
                            require(info.st_dev == root.identity[0])
                            key = f"folders/root-{i}/" + rel
                            if kind == "directory":
                                stack.append(path)
                                if capture:
                                    result[key + "/"] = b""
                            else:
                                require(total + info.st_size <= MAX_BYTES)
                                if capture:
                                    result[key] = checked_file(path, MAX_BYTES-total)
                                    require(len(result[key]) == info.st_size)
                                total += info.st_size
        return total, result

    def dispatch(self, operation, payload):
        require(operation in OPERATIONS and type(payload) is dict)
        if not self.lock.acquire(blocking=False):
            raise FrameworkError("project_plugin_archive_busy")
        try:
            auth = lambda: self.host._project_plugin_actor(operation, digest(payload))
            actor = auth()
            def current():
                require(auth() is actor and self.native("current") == {"current": True})
            self.previews = {k: v for k, v in self.previews.items() if v[0] > monotonic() and v[1] is actor}
            op = operation[len(BASE):]
            if op == "inspect_skill":
                require(payload.keys() == {"project_id","expected_revision"} and type(payload["expected_revision"]) is int)
                with self.host._guard:
                    project = self.project(actor,payload["project_id"],payload["expected_revision"])
                    current()
                    result = materials().imported_skill(self.host,project)
                    current()
                    return result
            if op.startswith("preview_"):
                current()
                if op == "preview_import":
                    require(not payload)
                    path = self.pick("open")
                    if path is None:
                        return {"status":"cancelled"}
                    require(path.suffix.lower() == ".zip")
                    raw = checked_file(path, MAX_BYTES)
                    nav, files = decode(raw, validate)
                    sizes = {k:len(files[k+".json"]) if k+".json" in files else None for k in ("skill","chats")}
                    sizes["folders"] = sum(len(b) for n,b in files.items() if n.startswith("folders/")) if nav["folders"] else None
                    state = files, sha256(raw).hexdigest()
                else:
                    require(payload.keys() == {"project_id","expected_revision"} and type(payload["expected_revision"]) is int)
                    with self.host._guard:
                        project = self.project(actor, payload["project_id"], payload["expected_revision"])
                        binding = project.project_plugin
                        nav = navigation(binding.name or project.title, binding.purpose or "", len(project.directory_grants()), False)
                        owner = materials()
                        sizes = owner.inspect(self.host, actor, project) if owner else {"skill":None,"chats":None}
                        try:
                            sizes["folders"], _ = self.trees(actor, project, False)
                        except (OSError, ValueError, RuntimeError):
                            sizes["folders"] = None
                        state = (project.project_id, project.revision)
                current()
                # One retained import object plus a few small export receipts. Never reopen by an old picker string.
                if op == "preview_import":
                    self.previews = {k:v for k,v in self.previews.items() if v[2] != op}
                if len(self.previews) >= 8:
                    self.previews.pop(next(iter(self.previews)))
                token = uuid4().hex
                self.previews[token] = (monotonic()+600, actor, op, nav, sizes, state)
                return description(nav, sizes, token)
            require(type(payload.get("preview_ref")) is str)
            entry = self.previews.pop(payload["preview_ref"], None)
            require(entry and entry[2] == "preview_"+op)
            _, _, _, nav, sizes, state = entry
            if op == "export":
                keys = {"include_"+k for k in sizes}
                require(payload.keys() == {"preview_ref", *keys} and all(type(payload[k]) is bool for k in keys))
                selected = {k for k in sizes if payload["include_"+k]}
                require(all(sizes[k] is not None for k in selected))
                text = "导出：" + nav["name"] + "\n" + "、".join({"skill":"Skill 原文","folders":"所有授权目录的文件","chats":"私人聊天原文"}[k] for k in sorted(selected))
                if self.native("confirm", message=text) != {"approved":True}:
                    return {"status":"cancelled"}
                target = self.pick("save")
                if target is None:
                    return {"status":"cancelled"}
                require(target.suffix.lower() == ".zip" and safe_parts(target.name).name == target.name)
                current()
                with self.host._guard:
                    project = self.project(actor, *state)
                    size, files = self.trees(actor, project, True) if "folders" in selected else (0,{})
                    if "folders" in selected:
                        require(size == sizes["folders"])
                    for k in selected - {"folders"}:
                        data = materials().capture(self.host, actor, project, k)
                        validate(k, data)
                        require(len(data) == sizes[k])
                        files[k+".json"] = data
                    raw = encode(dict(nav, folders="folders" in selected), files)
                    decode(raw, validate)
                    new_file(target, raw, current)
                return {"status":"saved"}
            require(payload.keys() == {"preview_ref","destination"})
            return self.install(actor, current, nav, *state, payload["destination"])
        finally:
            self.lock.release()

    def finish_staged(self, actor, current, key, marker):
        host = self.host
        state = host._catalog.state
        project = state.projects.get(marker.project_id)
        require(project is not None and not project.deleting and project.owner_id == actor.subject_id
                and project.workspace_id == actor.workspace_id and project.project_plugin is not None
                and project.project_plugin.plugin_id == marker.response["plugin_id"])
        answer = {"status":"imported","project_id":project.project_id,"plugin_id":project.project_plugin.plugin_id}
        if marker.state == "done":
            return answer
        require(marker.state == "preparing" and marker.response.get("phase") == "agents")
        rows = {cid:state.sessions[cid] for cid in marker.response["sessions"] if cid in state.sessions}
        require(len(rows) == len(marker.response["sessions"])
                and digest({k:v.model_dump(mode="json") for k,v in rows.items()}) == marker.response["session_pin"])
        current()
        opened = materials().publish_chats(host,actor,rows,current)
        require(opened.keys() == rows.keys() and all(opened[k] == row.model_copy(update={"state":"open"})
                for k,row in rows.items()) and host._catalog.state is state)
        current()
        done = marker.model_copy(update={"state":"done","response":{
            k:v for k,v in marker.response.items() if k in {"plugin_id","draft"}}})
        host._catalog.commit(sessions={**state.sessions,**opened},mutations={**state.mutations,key:done})
        return answer

    def install(self, actor, current, nav, files, archive_sha, destination):
        require(destination in (("default","choose") if nav["folders"] else ("bind",)))
        host = self.host
        key = digest(["project.plugin.archive.import.v1", actor.workspace_id,actor.subject_id,archive_sha])
        has_chats = "chats.json" in files
        with host._guard:
            current()
            marker = host._catalog.state.mutations.get(key)
            if marker is not None:
                require(marker.operation == BASE+"import" and marker.request_sha256 == archive_sha)
                if marker.state == "preparing" and marker.response.get("phase") == "files":
                    # An interrupted copy is not a receipt and not safe to replay.
                    raise FrameworkError("project_plugin_archive_partial_retained")
                if marker.project_id in host._catalog.state.projects:
                    if marker.state == "preparing" and self.native("confirm",message="继续恢复上次未完成的项目聊天导入？不会重复复制目录。") != {"approved":True}:
                        return {"status":"cancelled"}
                    return self.finish_staged(actor,current,key,marker)
        pid, plugin_id = uuid4().hex, uuid4().hex
        refs = [pid] + [uuid4().hex for _ in range(nav["root_count"]-1)]
        paths, picked = [], []
        if destination == "bind":
            for i in range(1, len(refs)+1):
                path = self.pick("bind", slot=i)
                if path is None:
                    return {"status":"cancelled"}
                identity = host._engineering.validate_directory_request(str(path))
                require(all(identity[1:] != previous[1:] for previous in picked))
                picked.append(identity)
                paths.append(path)
        else:
            if destination == "choose":
                parent = self.pick("parent")
                if parent is None:
                    return {"status":"cancelled"}
                parent_id = host._engineering.validate_directory_request(str(parent))
                base = parent / ("yichen-project-"+pid)
                paths = [base / f"root-{i}" for i in range(1,len(refs)+1)]
            else:
                # These are the existing Data-managed workspace paths. Their grant IDs
                # also match the engineering owner's narrow managed-directory exception.
                base = host.directory_authority.root / "workspaces"
                paths = [base / ref for ref in refs]
        listing = "\n".join(str(path) for path in paths)
        message = ("导入未验证的项目插件："+nav["name"]+"\n不会运行、注册 Skill 或继承授权。\n" +
                   ("绑定现有目录（不修改文件）：" if destination=="bind" else "仅新建目录：")+"\n"+listing)
        require(len(message.encode()) <= 4096)
        if self.native("confirm", message=message) != {"approved":True}:
            return {"status":"cancelled"}
        current()
        effects = False
        with host._guard:
            try:
                host._open()
                marker = MutationRecord(operation=BASE+"import",request_sha256=archive_sha,project_id=pid,
                    state="preparing",response={"phase":"files","plugin_id":plugin_id})
                host._catalog.commit(mutations={**host._catalog.state.mutations,key:marker})
                effects = True
                if destination == "choose":
                    with pinned_root(parent, parent_id[1:]):
                        current()
                        base.mkdir(mode=0o700)
                        effects = True
                if destination != "bind":
                    with pinned_root(base):
                        for path in paths:
                            current()
                            path.mkdir(mode=0o700)
                            effects = True
                            picked.append(host.directory_authority.inspect_directory(path))
                    for path, identity, i in zip(paths, picked, range(1,len(refs)+1), strict=True):
                        prefix = f"folders/root-{i}/"
                        with pinned_root(path, identity[1:]):
                            for name in sorted(n for n in files if n.startswith(prefix)):
                                dir_entry = name.endswith("/")
                                target = path / relative(name[len(prefix):].rstrip("/"))
                                with pinned_root(target.parent):
                                    if dir_entry:
                                        current()
                                        target.mkdir(mode=0o700)
                                    else:
                                        new_file(target, files[name], current)
                optional = {k:files[k+".json"] for k in ("skill","chats") if k+".json" in files}
                # Chats restore into their original local history owner. Do not leave a second,
                # unmanaged copy of private conversations beside the passive Skill draft.
                draft = None
                if "skill" in optional:
                    with pinned_root(self.data):
                        area = self.data / "project_archive_material"
                        current()
                        area.mkdir(mode=0o700,exist_ok=True)
                    with pinned_root(area):
                        target = area/plugin_id
                        current()
                        target.mkdir(mode=0o700)
                        effects = True
                    with pinned_root(target):
                        signature = new_file(target/"skill.json", optional["skill"], current)
                        draft = {"directory":list(_signature(target.stat())[:2]), "signature":list(signature),
                                 "sha256":sha256(optional["skill"]).hexdigest()}
                current()
                grants = []
                for ref, identity in zip(refs, picked, strict=True):
                    current()
                    grant = host.directory_authority.register_directory(actor, ref, *identity)
                    effects = True
                    grants.append(ProjectDirectoryRecord(grant_ref=grant.grant_ref, display_path=grant.display_path))
                now = time_ns() // 1_000_000
                project = ProjectRecord(project_id=pid, title=nav["name"], owner_id=actor.subject_id,
                    workspace_id=actor.workspace_id, created_at_unix_ms=now, updated_at_unix_ms=now,
                    directory_grant_ref=grants[0].grant_ref, directory_display_path=grants[0].display_path,
                    selected_directories=grants[1:], project_plugin=ProjectPluginBinding(state="prepared",
                        plugin_id=plugin_id, directory_access={}, name=nav["name"],purpose=nav["purpose"] or None))
                require(pid not in host._catalog.state.projects)
                children, sessions = ({}, {}) if "chats" not in optional else materials().restore_chats(
                    host, actor, project, optional["chats"], current)
                require(pid not in children and not children.keys() & host._catalog.state.projects.keys()
                        and not sessions.keys() & host._catalog.state.sessions.keys()
                        and all(child.parent_project_id == pid and child.owner_id == actor.subject_id
                                and not child.directory_grants() for child in children.values())
                        and all(s.state == "preparing" and s.project_id in {pid,*children} and s.owner_id == actor.subject_id and not s.grants
                                and not s.additional_directories for s in sessions.values()))
                current()
                changes = {"projects":{**host._catalog.state.projects,pid:project,**children},
                           "sessions":{**host._catalog.state.sessions,**sessions}}
                if has_chats:
                    marker = marker.model_copy(update={"response":{"phase":"agents","plugin_id":plugin_id,"draft":draft,
                        "sessions":list(sessions),"session_pin":digest({k:v.model_dump(mode="json") for k,v in sessions.items()})}})
                else:
                    marker = marker.model_copy(update={"state":"done","response":{"plugin_id":plugin_id,"draft":draft}})
                changes["mutations"] = {**host._catalog.state.mutations,key:marker}
                host._catalog.commit(**changes)
                if has_chats:
                    return self.finish_staged(actor,current,key,marker)
            except (OSError, RuntimeError, ValueError) as err:
                # A save may be uncertain. Never roll back by recursively deleting a user directory.
                if effects:
                    raise FrameworkError("project_plugin_archive_partial_retained") from err
                raise
        return {"status":"imported","project_id":pid,"plugin_id":plugin_id}
