"""Original-owner adapters for opt-in, inert project archive material."""
import json
from contextlib import ExitStack
from hashlib import sha256
from importlib import import_module
import os
from pathlib import Path

from .engineering_files import _stat_kind, pinned_root
from .project_archive import checked_file, import_receipt
from .project_archive_codec import require
from .storage import canonical
from core.yichen_llm_workbench.v2.conversations.history import _signature
from core.yichen_llm_workbench.v2.store.store import _open_windows_regular_file


def _chats():
    return import_module(".project_archive_chats", __package__)


def validate(kind, data):
    if kind == "chats":
        _chats().validate(data)
        return
    require(kind == "skill" and type(data) is bytes and 0 < len(data) <= 32*1024)
    value = json.loads(data)
    require(type(value) is dict and value.keys() == {"summary","navigation"} and canonical(value) == data)
    for key, limit in (("summary",1024), ("navigation",16384)):
        s = value[key]
        require(type(s) is str and 0 < len(s.strip()) <= limit and "\0" not in s)
    require(len(value["summary"].splitlines()) == 1)


def capture(host, actor, project, kind):
    require(actor.core_admin and project.owner_id == actor.subject_id)
    if kind == "chats":
        return _chats().capture(host,actor,project)
    require(kind == "skill")
    binding = project.project_plugin
    if binding.registration is None:
        # Previously imported material remains passive and is never registered by the importer.
        data = _draft_bytes(host, project)
        require(data is not None)
    else:
        value = host._native_request("project.archive.skill", {
            "plugin_id":binding.plugin_id, "registration":binding.registration.model_dump(mode="json")})
        require(type(value) is dict and value.keys() == {"summary","navigation"})
        replace = {project.project_id:"[project]", binding.plugin_id:"[plugin]", actor.subject_id:"[owner]",
                   actor.workspace_id:"[workspace]"}
        for i,g in enumerate(project.directory_grants(),1):
            replace[g.grant_ref] = f"root-{i}"
            if g.display_path:
                replace[g.display_path] = replace[Path(g.display_path).as_posix()] = f"root-{i}"
        for k,s in value.items():
            require(type(s) is str)
            for old in sorted(replace,key=len,reverse=True):
                if old:
                    s = s.replace(old,replace[old])
            value[k] = s
        data = canonical(value)
    validate(kind,data)
    return data


def _draft_bytes(host, project):
    receipt = import_receipt(host, project)
    if not receipt or receipt.get("draft", True) is None:
        return None
    proof = receipt.get("draft")
    # Legacy imports have no file identity. Only the original binding may still
    # inspect them; their project-addressed files are never deletion candidates.
    slot = project.project_id if proof is None else project.project_plugin.plugin_id
    path = host._project_archive.data / "project_archive_material" / slot / "skill.json"
    try:
        path.lstat()
    except FileNotFoundError:
        return None
    # Restoring an owner's private Data backup may change physical identities.
    # Its exact inert text may be inspected; that is not authority to delete the copy.
    data = checked_file(path, 32*1024)
    require(proof is None or sha256(data).hexdigest() == proof["sha256"])
    return data


def retire_draft(host, project, proof):
    # No grant paths or caller-selected names. Leave the container and every
    # unrelated entry alone, including a replacement with identical contents.
    require(proof == import_receipt(host, project).get("draft"))
    if os.name != "nt":
        # POSIX unlinkat is name-based. Do not risk unlinking a replacement
        # between a final stat and unlink; retiring the binding isolates the bytes.
        return
    data = host._project_archive.data
    slot = data / "project_archive_material" / project.project_plugin.plugin_id
    path = slot / "skill.json"
    with ExitStack() as held:
        held.enter_context(pinned_root(data))
        for directory in (slot.parent, slot):
            try:
                info = directory.lstat()
            except FileNotFoundError:
                return
            require(_stat_kind(info) == "directory")
            identity = _signature(info)[:2]
            if directory == slot and list(identity) != proof["directory"]:
                return
            owner, _ = held.enter_context(pinned_root(directory, identity))
        try:
            handle, _ = _open_windows_regular_file(path, desired_access=0x80010000, share_mode=0,
                creation_disposition=3, flags_and_attributes=0x00200080,
                descriptor_flags=os.O_RDONLY | os.O_BINARY, mode="rb")
        except FileNotFoundError:
            return
        with handle:
            st = os.fstat(handle.fileno())
            require(_stat_kind(st) == "file")
            if list(_signature(st)) != proof["signature"]:
                return
            if st.st_size > 32*1024 or sha256(handle.read(32*1024+1)).hexdigest() != proof["sha256"]:
                return
            owner.verify_live_epoch_hold()
            import ctypes
            from ctypes import wintypes
            import msvcrt
            dispose = ctypes.WinDLL("kernel32", use_last_error=True).SetFileInformationByHandle
            dispose.argtypes = [wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD]
            dispose.restype = wintypes.BOOL
            flag = ctypes.c_ubyte(1)  # FILE_DISPOSITION_INFO.DeleteFile
            if not dispose(msvcrt.get_osfhandle(handle.fileno()), 4, ctypes.byref(flag), ctypes.sizeof(flag)):
                raise ctypes.WinError(ctypes.get_last_error())


def imported_skill(host, project):
    data = _draft_bytes(host, project)
    if data is None:
        return {"status":"absent"}
    validate("skill",data)
    return {"status":"unverified",**json.loads(data)}


def inspect(host, actor, project, *, legacy_skill=True):
    size = None
    if legacy_skill:
        try:
            size = len(capture(host,actor,project,"skill"))
        except (OSError, RuntimeError, ValueError):
            pass
    try:
        chats = _chats().inspect(host,actor,project)
    except ModuleNotFoundError as error:
        if error.name != __package__+".project_archive_chats":
            raise
        chats = None
    return {"skill":size,"chats":chats}


def restore_chats(host, actor, project, data, current):
    return _chats().restore(host,actor,project,data,current)


def publish_chats(host, actor, sessions, current):
    return _chats().publish(host,actor,sessions,current)
