from contextlib import closing
import os
from pathlib import Path
from types import SimpleNamespace
from uuid import uuid4

import pytest

from core.conversation_framework import FrameworkError
from core.conversation_framework.native_host import NativeConversationHost
from core.conversation_framework.project_archive import BASE, validate
from core.conversation_framework.project_archive_codec import decode, encode, navigation
from core.conversation_framework.storage import canonical


@pytest.mark.parametrize(("action", "case"), [
    ("release", "success"), ("delete", "success"), ("release", "legacy"),
    ("delete", "replacement"), ("release", "interrupted"), ("release", "moved"),
    ("release", "junction"),
])
def test_imported_draft_retires_with_its_binding(tmp_path, monkeypatch, action, case):
    from tests.conversation_framework.test_project_plugin_native_phases import frame
    if case in {"interrupted", "junction"} and os.name != "nt":
        pytest.skip("physical handle-based retirement is Windows-specific")

    roots = SimpleNamespace(data_root=tmp_path/"data", resource_root=tmp_path/"resources")
    roots.data_root.mkdir()
    roots.resource_root.mkdir()
    bound = tmp_path/"user"
    bound.mkdir()
    sentinel = bound/"skill.json"
    sentinel.write_bytes(b"user file")
    source = tmp_path/"project.zip"
    passive = canonical({"summary":"Private guide","navigation":"Instructions"})
    source.write_bytes(encode(navigation("Project", "", 1, False), {"skill.json":passive}))
    def open_host():
        return closing(NativeConversationHost(roots=roots, model_options=lambda:(), tool_options=lambda:(),
                                              gateway=None, enable_plugin_mcp=False))

    with open_host() as host:
        monkeypatch.setattr(host._project_archive, "native", lambda op, **kw:
            {"open":{"path":str(source)}, "bind":{"path":str(bound)}, "confirm":{"approved":True},
             "current":{"current":True}}[op])
        preview = frame(host, "plugin.archive.preview_import", {})
        imported = frame(host, "plugin.archive.import", {"preview_ref":preview["preview_ref"], "destination":"bind"})
        pid, plugin = imported["project_id"], imported["plugin_id"]
        [draft] = (roots.data_root/"project_archive_material").rglob("skill.json")
        if case == "legacy":
            # The original release stored a project-addressed file and only the plugin ID.
            legacy = draft.parent.with_name(pid)/"skill.json"
            legacy.parent.mkdir()
            draft.rename(legacy)
            draft = legacy
            [(key, record)] = host._catalog.state.mutations.items()
            host._catalog.commit(mutations={key:record.model_copy(update={"response":{"plugin_id":plugin}})})
            assert frame(host, "plugin.archive.inspect_skill", {"project_id":pid, "expected_revision":1})["status"] == "unverified"
        neighbor = draft.with_name("unknown.txt")
        neighbor.write_bytes(b"not owned")
        if case == "replacement":
            original = draft.with_name("moved-original")
            draft.rename(original)
            draft.write_bytes(passive)
            assert frame(host, "plugin.archive.inspect_skill", {
                "project_id":pid, "expected_revision":1})["status"] == "unverified"
        request = {"mutation_id":uuid4().hex, "project_id":pid, "plugin_id":plugin, "expected_revision":1}
        if action == "delete":
            request["confirm_internal_only"] = True
        claim = frame(host, "plugin."+action, request, project_plugin_phase={"kind":"begin"})
        assert claim["effect"] == "none" and draft.read_bytes() == passive
        complete = {"kind":"complete", "operation_id":claim["operation_id"], "registration":None,
                    "withdrawal":None, "access_revision":None}
        if case in {"moved", "junction"}:
            moved = tmp_path/"moved-slot"
            draft.parent.rename(moved)
            neighbor = moved/neighbor.name
        if case in {"junction", "interrupted"}:
            with monkeypatch.context() as fault:
                if case == "junction":
                    import _winapi
                    _winapi.CreateJunction(str(bound), str(draft.parent))
                else:
                    def stop_after_unlink(*args):
                        raise RuntimeError("simulated interruption before catalog commit")
                    fault.setattr(host._project_plugin_lifecycle, "_commit_binding", stop_after_unlink)
                with pytest.raises(RuntimeError, match="cleanup_pending|simulated interruption"):
                    frame(host, "plugin."+action, request, project_plugin_phase=complete)
            assert frame(host, "plugin.receipt", {"operation":action, "request":request}) == {"status":"pending"}
            with pytest.raises(FrameworkError, match="operation_pending"):
                frame(host, "plugin."+action, request, project_plugin_phase={
                    "kind":"no_effect", "operation_id":claim["operation_id"], "previous":None})
            if case == "junction":
                assert sentinel.read_bytes() == b"user file"
                draft.parent.rmdir()
            else:
                assert not draft.exists()
        else:
            assert frame(host, "plugin."+action, request, project_plugin_phase=complete)["status"] == "committed"
        if case == "legacy":
            assert draft.read_bytes() == passive
            project = host._catalog.state.projects[pid]
            request2 = {"mutation_id":uuid4().hex, "project_id":pid, "expected_revision":project.revision,
                        "directory_access":{g.grant_ref:"read" for g in project.directory_grants()}, "purpose":"New"}
            next_claim = frame(host, "plugin.convert", request2, project_plugin_phase={"kind":"begin"})
            reg = {"operation_id":next_claim["operation_id"], "registration_revision":1, "registration_id":"toolreg_"+uuid4().hex,
                   "skill":{"package_id":"user.tools.imported_agent_skill.s_yichen_project_"+next_claim["plugin_id"],
                            "version":"a"*64, "content_pin":"b"*64}}
            converted = frame(host, "plugin.convert", request2, project_plugin_phase={"kind":"complete",
                "operation_id":next_claim["operation_id"], "registration":reg, "withdrawal":None, "access_revision":None})
            assert frame(host, "plugin.archive.inspect_skill", {"project_id":pid,
                "expected_revision":converted["committed_revision"]}) == {"status":"absent"}
    if case in {"junction", "interrupted"}:
        with open_host() as restarted:
            assert frame(restarted, "plugin."+action, request, epoch="new",
                         project_plugin_phase={"kind":"begin"})["status"] == "committed"
    if case in {"moved", "junction"}:
        assert (moved/"skill.json").read_bytes() == passive and not draft.exists()
    else:
        assert draft.exists() == (os.name != "nt" or case in {"legacy", "replacement"})
    assert neighbor.read_bytes() == b"not owned" and sentinel.read_bytes() == b"user file"


def test_project_archive_roundtrip_native_owner_only(tmp_path, monkeypatch):
    roots = SimpleNamespace(data_root=tmp_path/"data", resource_root=tmp_path/"resources")
    roots.data_root.mkdir()
    roots.resource_root.mkdir()
    source = tmp_path/"in.zip"
    output = tmp_path/"out.zip"
    files = {"folders/root-1/templates/":b"", "folders/root-1/templates/file.json":b"{}",
             "folders/root-2/run.cmd":b"@echo off"}
    nav = navigation("Local project","Navigate",2,True)
    passive = canonical({"summary":"Guide","navigation":"Read the local index."})
    source.write_bytes(encode(nav, {**files,"skill.json":passive}))
    with closing(NativeConversationHost(roots=roots,model_options=lambda:(),tool_options=lambda:(),
                                        gateway=None,enable_plugin_mcp=False)) as host:
        def call(op, **payload):
            frame = {"owner_person_id":"local","subject_id":"person","workspace_id":"space","identity_epoch":"epoch",
                     "operation":BASE+op,"payload":payload}
            with host.invocation(frame):
                return host.dispatch(frame["operation"],payload)
        def native(op, **kwargs):
            if op == "bind":
                p = tmp_path / "bind-1"
                if kwargs["slot"] == 2:
                    p /= "bind-2"
                p.mkdir(exist_ok=True, parents=True)
                return {"path":str(p)}
            return {"open":{"path":str(source)},"save":{"path":str(output)},"confirm":{"approved":True},
                    "current":{"current":True}}[op]
        monkeypatch.setattr(host._project_archive,"native",native)
        with pytest.raises(FrameworkError):
            host.dispatch(BASE+"preview_import", {})
        with pytest.raises(FrameworkError):
            call("preview_import", path=str(source))
        preview = call("preview_import")
        assert preview["parts"]["skill"] == {"present":True,"size_bytes":len(passive)}
        assert preview["parts"]["folders"] == {"present": True,"size_bytes":11}
        source.write_bytes(b"replaced after preview")
        installed = call("import", preview_ref=preview["preview_ref"],destination="default")
        project = host._catalog.state.projects[installed["project_id"]]
        assert call("inspect_skill",project_id=project.project_id,expected_revision=project.revision) == {
            "status":"unverified","summary":"Guide","navigation":"Read the local index."}
        assert project.project_plugin.registration is None and project.project_plugin.directory_access == {}
        first, second = (Path(g.display_path) for g in project.directory_grants())
        assert (first/"templates"/"file.json").read_bytes() == b"{}" and (second/"run.cmd").read_bytes() == b"@echo off"
        source.write_bytes(encode(nav, {**files,"skill.json":passive}))
        again = call("preview_import")
        assert call("import", preview_ref=again["preview_ref"], destination="default") == installed
        assert list(host._catalog.state.projects) == [project.project_id]
        def export(include):
            p = call("preview_export",project_id=project.project_id,expected_revision=project.revision)
            assert p["parts"]["folders"]["size_bytes"] == 11
            return call("export",preview_ref=p["preview_ref"],include_skill=not include,include_chats=False,include_folders=include)
        assert export(True) == {"status":"saved"}
        assert decode(output.read_bytes(),validate) == (nav,files)
        with pytest.raises(FrameworkError):
            export(False)
        assert decode(output.read_bytes(),validate) == (nav,files)
        output.unlink()
        export(False)
        assert decode(output.read_bytes(),validate)[1] == {"skill.json":passive}
        source.write_bytes(output.read_bytes())
        p = call("preview_import")
        assert not p["parts"]["folders"]["present"]
        bound = call("import",preview_ref=p["preview_ref"],destination="bind")
        b = host._catalog.state.projects[bound["project_id"]]
        outer, inner = (Path(g.display_path) for g in b.directory_grants())
        assert outer.parent == tmp_path and inner == outer/"bind-2"
        assert list(outer.iterdir()) == [inner] and not list(inner.iterdir())
        with pytest.raises(FrameworkError):
            call("import",preview_ref=p["preview_ref"],destination="bind")
        (outer/"outer.txt").write_bytes(b"x")
        (inner/"inner.txt").write_bytes(b"yy")
        p = call("preview_export",project_id=b.project_id,expected_revision=b.revision)
        assert p["parts"]["folders"]["size_bytes"] == 3
        output.unlink()
        assert call("export",preview_ref=p["preview_ref"],include_skill=False,include_folders=True,include_chats=False) == {"status":"saved"}
        assert decode(output.read_bytes(),validate)[1] == {"folders/root-1/outer.txt":b"x","folders/root-2/inner.txt":b"yy"}


def test_folder_import_stops_after_native_scope_loss_and_keeps_partial_copy(tmp_path, monkeypatch):
    from core.conversation_framework import project_archive as archive

    roots = SimpleNamespace(data_root=tmp_path/"data", resource_root=tmp_path/"resources")
    roots.data_root.mkdir()
    roots.resource_root.mkdir()
    source = tmp_path/"copy.zip"
    source.write_bytes(encode(navigation("Example", "", 1, True),
                             {"folders/root-1/a.txt":b"kept", "folders/root-1/b.txt":b"not copied"}))
    with closing(NativeConversationHost(roots=roots, model_options=lambda:(),tool_options=lambda:(),
                                        gateway=None,enable_plugin_mcp=False)) as host:
        authorized = True
        def native(op, **values):
            return {"open":{"path":str(source)},"confirm":{"approved":True},"current":{"current":authorized}}[op]
        def call(op, **payload):
            frame = {"owner_person_id":"local","subject_id":"person","workspace_id":"space","identity_epoch":"e",
                     "operation":BASE+op,"payload":payload}
            with host.invocation(frame):
                return host.dispatch(frame["operation"],payload)
        publish = archive.new_file
        def revoke_after_first(path, content, current):
            nonlocal authorized
            publish(path, content, current)
            if path.name == "a.txt":
                authorized = False
        monkeypatch.setattr(host._project_archive,"native",native)
        monkeypatch.setattr(archive,"new_file",revoke_after_first)
        preview = call("preview_import")
        with pytest.raises(FrameworkError, match="partial_retained"):
            call("import", preview_ref=preview["preview_ref"], destination="default")
        [first] = list((host.directory_authority.root/"workspaces").glob("*/a.txt"))
        assert first.read_bytes() == b"kept" and not first.with_name("b.txt").exists()
        assert not host._catalog.state.projects
        authorized = True
        preview = call("preview_import")
        with pytest.raises(FrameworkError, match="partial_retained"):
            call("import", preview_ref=preview["preview_ref"], destination="default")
        assert list((host.directory_authority.root/"workspaces").glob("*/a.txt")) == [first]


@pytest.mark.parametrize("entry", ["folders/root-1/../outside","folders/root-1/a:b","folders/root-1/CON",
    "folders/root-3/outside","folders/root-1/not-present/leaf","folders/root-1/a\\b","local_grants.json"])
def test_invalid_portable_member(entry):
    with pytest.raises(FrameworkError):
        decode(encode(navigation("Name","",2,True),{entry:b"x"}),validate)


def test_zip_projection_never_accepts_duplicate_or_hidden_input():
    raw = encode(navigation("Name","",1,True),{"folders/root-1/x":b"x"})
    for value in (b"junk"+raw, raw+b"junk", raw.replace(b"folders/root-1/x",b"folders/root-1/y",1)):
        with pytest.raises(FrameworkError):
            decode(value,validate)
    with pytest.raises(FrameworkError):
        decode(encode(navigation("Name","",1,True),{"folders/root-1/X":b"","folders/root-1/x":b""}),validate)


def test_interrupted_chat_registration_resumes_original_project_after_restart(tmp_path,monkeypatch):
    from core.conversation_framework import project_archive_material as adapter

    roots = SimpleNamespace(data_root=tmp_path/"data",resource_root=tmp_path/"resources")
    roots.data_root.mkdir()
    roots.resource_root.mkdir()
    source = tmp_path/"chats.zip"
    chats = canonical({"format":"yichen.project-chat-text.v1","children":["Child"],"sessions":[
        {"project":1,"title":"One","messages":[{"role":"user","channel":None,"text":"Hello","turn":0,"confirmed":False}]}]})
    source.write_bytes(encode(navigation("Recovery","",1,True),{"chats.json":chats,"folders/root-1/demo.txt":b"x"}))
    def open_host():
        return closing(NativeConversationHost(roots=roots, model_options=lambda:(),tool_options=lambda:(),
                                              gateway=None,enable_plugin_mcp=False))
    def install(host):
        monkeypatch.setattr(host._project_archive,"native",lambda op,**kw:
                            {"open":{"path":str(source)},"confirm":{"approved":True},"current":{"current":True}}[op])
        def call(op, **payload):
            frame = {"owner_person_id":"local","subject_id":"person","workspace_id":"space","identity_epoch":"e",
                     "operation":BASE+op,"payload":payload}
            with host.invocation(frame):
                return host.dispatch(frame["operation"],payload)
        return call("import",preview_ref=call("preview_import")["preview_ref"],destination="default")
    def fail(*args):
        raise RuntimeError("simulated process interruption")
    with open_host() as host, monkeypatch.context() as fault:
        fault.setattr(adapter,"publish_chats",fail)
        with pytest.raises(FrameworkError,match="partial_retained"):
            install(host)
        [staged] = host._catalog.state.sessions.values()
        assert staged.state == "preparing"
        projects = set(host._catalog.state.projects)
    with open_host() as host:
        result = install(host)
        assert result["project_id"] in projects and projects == set(host._catalog.state.projects)
        assert not (roots.data_root/"project_archive_material"/result["project_id"]/"chats.json").exists()
        assert list(host._catalog.state.sessions) == [staged.conversation_id]
        assert host._catalog.state.sessions[staged.conversation_id].state == "open"
        assert install(host) == result
