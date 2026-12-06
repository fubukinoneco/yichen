from uuid import uuid4
from types import SimpleNamespace
from contextlib import closing

import pytest

from core.conversation_framework import FrameworkError
from core.conversation_framework.native_host import NativeConversationHost
from core.conversation_framework.project_archive import import_receipt
from core.conversation_framework.project_archive_codec import encode, navigation
from core.conversation_framework.storage import canonical
from tests.yichen_llm_workbench.test_conversation_engineering import native


PREFIX = "conversation.framework.project."


def frame(host, action, payload, *, epoch="fixture", owner="local-person", prefix=PREFIX, **private):
    operation = prefix + action
    request = {"owner_person_id": owner, "subject_id": "native-engineering-test",
               "workspace_id": "workspace", "identity_epoch": epoch, "operation": operation,
               "payload": payload, **private}
    with host.invocation(request):
        return host.dispatch(operation, payload)


def test_native_imported_project_can_save_metadata_without_binding_folders_or_publishing(tmp_path, monkeypatch):
    roots = SimpleNamespace(data_root=tmp_path / "data", resource_root=tmp_path / "resources")
    roots.data_root.mkdir()
    roots.resource_root.mkdir()
    source = tmp_path / "project.zip"
    passive = {"summary": "Archive guide", "navigation": "Read the original folders."}
    source.write_bytes(encode(navigation("Imported", "Old purpose", 2, True), {
        "folders/root-1/README.md": b"Root one", "folders/root-2/README.md": b"Root two", "skill.json": canonical(passive),
    }))

    def open_host():
        return closing(NativeConversationHost(roots=roots, model_options=lambda: (), tool_options=lambda: (),
                                              gateway=None, enable_plugin_mcp=False))

    with open_host() as host:
        monkeypatch.setattr(host._project_archive, "native", lambda op, **_kwargs:
            {"open": {"path": str(source)}, "confirm": {"approved": True}, "current": {"current": True}}[op])
        preview = frame(host, "plugin.archive.preview_import", {})
        imported = frame(host, "plugin.archive.import", {"preview_ref": preview["preview_ref"], "destination": "default"})
        pid = imported["project_id"]
        project = host._catalog.state.projects[pid]
        assert len(project.directory_grants()) == 2 and project.project_plugin.directory_access == {}
        original_import = import_receipt(host, project)
        request = {"mutation_id": uuid4().hex, "project_id": pid, "plugin_id": imported["plugin_id"],
                   "expected_revision": project.revision, "name": "New name", "purpose": "New purpose", "mode": "metadata_only"}
        lookup = {"operation": "update", "request": request}
        begin = {"kind": "begin"}
        before = host._catalog.state
        assert frame(host, "plugin.receipt", lookup) == {"status": "unknown"}
        with pytest.raises(FrameworkError, match="native_operation_denied"):
            with host.invocation({"owner_person_id": "local-person", "subject_id": "native-engineering-test",
                    "workspace_id": "workspace", "identity_epoch": "fixture", "operation": PREFIX + "plugin.update",
                    "payload": request, "project_plugin_phase": begin}, _control_only=True):
                pytest.fail("project management unexpectedly admitted on the control route")
        for changes, error in (({"expected_revision": project.revision + 1}, "revision_conflict"),
                               ({"plugin_id": uuid4().hex}, "binding_conflict"),
                               ({"directory_access": {project.directory_grants()[0].grant_ref: "read"}}, "request_invalid")):
            with pytest.raises(FrameworkError, match=error):
                frame(host, "plugin.update", {**request, **changes}, project_plugin_phase=begin)
        assert host._catalog.state is before

        def unexpected(*_args, **_kwargs):
            pytest.fail("metadata-only update consulted navigation sources or folder authority")

        with monkeypatch.context() as patch:
            patch.setattr(host._project_plugin_lifecycle, "_capture", unexpected)
            patch.setattr(host.directory_authority, "resolve_grant", unexpected)
            # A terminal begin receipt is returned directly by the Rust coordinator, without a Skill phase.
            receipt = frame(host, "plugin.update", request, project_plugin_phase=begin)
        assert receipt == {"status": "committed", "project_id": pid, "plugin_id": imported["plugin_id"],
                           "mutation_id": request["mutation_id"], "committed_revision": project.revision + 1}
        saved = host._catalog.state.projects[pid]
        assert saved.model_dump(exclude={"revision", "project_plugin", "updated_at_unix_ms"}) == project.model_dump(
            exclude={"revision", "project_plugin", "updated_at_unix_ms"})
        assert saved.project_plugin == project.project_plugin.model_copy(update={"name": "New name", "purpose": "New purpose"})
        assert saved.project_plugin_pending is None and import_receipt(host, saved) == original_import
        assert frame(host, "plugin.archive.inspect_skill", {"project_id": pid, "expected_revision": saved.revision}) == {
            "status": "unverified", **passive,
        }
        with pytest.raises(FrameworkError, match="mutation_conflict"):
            frame(host, "plugin.update", {**request, "purpose": "Different"}, project_plugin_phase=begin)

    with open_host() as host:
        assert frame(host, "plugin.receipt", lookup, epoch="reopened") == receipt
        assert frame(host, "plugin.update", request, epoch="reopened", project_plugin_phase=begin) == receipt
        view = frame(host, "plugin.view", {"project_id": pid}, epoch="reopened")
        assert view["revision"] == receipt["committed_revision"] and "pending" not in view
        assert view["binding"]["purpose"] == "New purpose" and view["binding"]["directory_access"] == {}
        publish = {field: value for field, value in request.items() if field != "mode"}
        publish.update(mutation_id=uuid4().hex, expected_revision=view["revision"],
                       directory_access={row.grant_ref: "read" for row in saved.directory_grants()})
        planned = frame(host, "plugin.update", publish, epoch="reopened", project_plugin_phase=begin)
        assert planned["effect"] == "publish" and planned["fresh"] is True
        with pytest.raises(FrameworkError, match="operation_pending"):
            frame(host, "plugin.update", {**request, "mutation_id": uuid4().hex, "expected_revision": view["revision"]},
                  epoch="reopened", project_plugin_phase=begin)


def test_native_claim_captures_each_grant_once_and_rejects_unproved_effect(native, tmp_path):
    host, gateway, invoke, session = native
    first, second = tmp_path / "first", tmp_path / "second"
    for folder in (first, second):
        folder.mkdir()
        (folder / "README.md").write_text(folder.name, encoding="utf-8")
        (folder / ".private.md").write_text("private", encoding="utf-8")
    (first / "templates").mkdir()
    (first / "templates" / "workflow.json").write_text('{"body":"never forward"}', encoding="utf-8")
    (first / "templates" / "api-key.json").write_text("private token", encoding="utf-8")
    (first / "start.ps1").write_text("never forward script contents", encoding="utf-8")
    (first / "users").mkdir()
    (first / "users" / "README.md").write_text("private user contents", encoding="utf-8")
    (first / "notes.txt").write_text("private notes", encoding="utf-8")
    scope, _ = session(first)
    [project] = invoke(PREFIX + "list")["projects"]
    assert "manage_project_plugin" not in project["capabilities"]
    [managed] = frame(host, "list", {}, project_plugin_coordinator=True)["projects"]
    assert managed["capabilities"]["manage_project_plugin"] is True
    gateway.selected = second
    pid = scope["project_id"]
    pick = invoke(PREFIX + "directory.select", project_id=pid, request_id=uuid4().hex)
    project = invoke(PREFIX + "directory.update", project_id=pid, mutation_id=uuid4().hex,
                     expected_revision=project["revision"], retain_grant_refs=[project["directories"][0]["grant_ref"]],
                     directory_selection_refs=[pick["directory_selection_ref"]])["project"]
    payload = {"mutation_id": uuid4().hex, "project_id": pid, "expected_revision": project["revision"],
               "directory_access": {item["grant_ref"]: "read" for item in project["directories"]}, "purpose": "Index documents"}

    def phase(kind, **fields):
        return frame(host, "plugin.convert", payload, project_plugin_phase={"kind": kind, **fields})

    with pytest.raises(FrameworkError, match="request_invalid"):
        invoke(PREFIX + "plugin.convert", **payload, project_plugin_phase={"kind": "begin"})
    with pytest.raises(FrameworkError, match="skill_unavailable"):
        invoke(PREFIX + "plugin.convert", **payload)
    claim = phase("begin")
    op = claim["operation_id"]
    assert claim["effect"] == "publish" and claim["fresh"] and claim["previous"] is None
    assert {(s["path"], s["text"]) for s in claim["sources"]} == {("README.md", "first"), ("README.md", "second")}
    assert {s["grant_ref"] for s in claim["sources"]} == set(payload["directory_access"])
    assert {(s["kind"], s["path"]) for s in claim["paths"]} == {
        ("file", "README.md"), ("directory", "templates"), ("file", "templates/workflow.json"), ("file", "start.ps1")}
    assert all(row.keys() == {"grant_ref", "kind", "path"} for row in claim["paths"])
    assert phase("begin") == {**claim, "sources": [], "paths": [], "fresh": False,
                              "publish_recovery": {"state": "unissued"}}
    assert phase("check", operation_id=op) == {"current": True}
    assert frame(host, "plugin.view", {"project_id": pid})["binding"] is None
    with pytest.raises(FrameworkError, match="skill_conflict"):
        phase("no_effect", operation_id="0" * 64, previous=None)
    with pytest.raises(FrameworkError, match="skill_conflict"):
        phase("complete", operation_id=op, registration=None, access_revision=1, withdrawal=None)
    rejected = phase("no_effect", operation_id=op, previous=None)
    assert rejected == {"status": "rejected"} == phase("begin")
    assert frame(host, "plugin.receipt", {"operation": "convert", "request": payload}) == rejected
    with pytest.raises(FrameworkError, match="operation_pending"):
        phase("check", operation_id=op)


@pytest.fixture
def cold_host(tmp_path):
    roots = SimpleNamespace(data_root=tmp_path / "data", resource_root=tmp_path / "resources")
    roots.data_root.mkdir()
    roots.resource_root.mkdir()

    def open_host():
        return closing(NativeConversationHost(roots=roots, model_options=lambda: (), tool_options=lambda: (),
                                              gateway=None, enable_plugin_mcp=False))

    return open_host


def test_rotated_epoch_recovers_only_exact_registered_receipt_for_original_person(cold_host):
    material = {"summary": "Original index", "navigation": "Read the local README before editing."}
    with cold_host() as host:
        project = frame(host, "create", {"title": "Recovered", "mutation_id": uuid4().hex})["project"]
        payload = {"mutation_id": uuid4().hex, "project_id": project["project_id"], "expected_revision": project["revision"], "name": None,
                   "directory_access": {item["grant_ref"]: "read" for item in project["directories"]}, "purpose": "Index documents"}
        first = frame(host, "plugin.convert", payload, project_plugin_phase={"kind": "begin"})
        assert frame(host, "plugin.convert", payload, project_plugin_phase={
            "kind": "check", "operation_id": first["operation_id"], "material": material,
        }) == {"current": True}

    with cold_host() as stranger:
        with pytest.raises(FrameworkError, match="management_denied"):
            frame(stranger, "plugin.convert", payload, owner="different-person", epoch="new",
                  project_plugin_phase={"kind": "begin"})

    with cold_host() as restarted:
        def phase(kind, **fields):
            return frame(restarted, "plugin.convert", payload, epoch="new", project_plugin_phase={"kind": kind, **fields})
        assert phase("begin") == {**first, "sources": [], "paths": [], "fresh": False,
                                  "publish_recovery": {"state": "staged", "material": material}}
        assert frame(restarted, "plugin.view", {"project_id": payload["project_id"]}, epoch="new")["pending"] == {
            "operation": "convert", "request": payload,
        }
        op = first["operation_id"]
        for kind, args in (("check", {}), ("no_effect", {"previous": None}),
                           ("no_effect", {"previous": None, "proof": "unissued"})):
            with pytest.raises(FrameworkError, match="management_denied"):
                phase(kind, operation_id=op, **args)
        with pytest.raises(FrameworkError, match="skill_conflict"):
            phase("check", operation_id=op, material={**material, "summary": "Different"})
        assert phase("check", operation_id=op, material=material) == {"current": True}
        reg = {"operation_id": op, "registration_revision": 1, "registration_id": "toolreg_" + uuid4().hex,
               "skill": {"package_id": "user.tools.imported_agent_skill.s_yichen_project_" + first["plugin_id"],
                         "version": "a" * 64, "content_pin": "b" * 64}}
        with pytest.raises(FrameworkError, match="skill_conflict"):
            phase("complete", operation_id=op, registration={**reg, "operation_id": "0" * 64}, withdrawal=None, access_revision=None)
        assert phase("complete", operation_id=op, registration=reg, withdrawal=None, access_revision=None)["status"] == "committed"


@pytest.mark.parametrize(("legacy", "epoch"), [(False, "fixture"), (False, "new"), (True, "new")])
def test_cold_preparation_can_only_be_abandoned_with_unissued_evidence(cold_host, legacy, epoch):
    with cold_host() as host:
        project = frame(host, "create", {"title": "Interrupted", "mutation_id": uuid4().hex})["project"]
        pid = project["project_id"]
        request = {"mutation_id": uuid4().hex, "project_id": pid, "expected_revision": project["revision"],
                   "directory_access": {row["grant_ref"]: "read" for row in project["directories"]}, "purpose": "Index"}
        plan = frame(host, "plugin.convert", request, project_plugin_phase={"kind": "begin"})
        op = plan["operation_id"]
        proof = {"kind": "no_effect", "operation_id": op, "previous": None, "proof": "unissued"}
        assert frame(host, "plugin.convert", request, project_plugin_phase={"kind": "check", "operation_id": op}) == {"current": True}
        if legacy:
            with host._guard:
                key = host._catalog.state.projects[pid].project_plugin_pending
                intent = host._catalog.state.mutations[key]
                response = {k: v for k, v in intent.response.items() if k != "publish_material"}
                host._record_mutation(key, intent.model_copy(update={"response": response}))

    with cold_host() as host:
        lookup = {"operation": "convert", "request": request}
        assert frame(host, "plugin.receipt", lookup, epoch=epoch) == {"status": "pending"}
        retry = frame(host, "plugin.convert", request, epoch=epoch, project_plugin_phase={"kind": "begin"})
        assert not retry["fresh"] and retry["operation_id"] == op
        if legacy:
            assert "publish_recovery" not in retry
            with pytest.raises(FrameworkError, match="management_denied"):
                frame(host, "plugin.convert", request, epoch=epoch, project_plugin_phase=proof)
            assert frame(host, "plugin.receipt", lookup, epoch=epoch) == {"status": "pending"}
            proof["proof"] = "sequence"
        else:
            assert retry["publish_recovery"] == {"state": "unissued"}
        rejected = frame(host, "plugin.convert", request, epoch=epoch, project_plugin_phase=proof)
        assert rejected == frame(host, "plugin.receipt", lookup, epoch=epoch) == {"status": "rejected"}
        view = frame(host, "plugin.view", {"project_id": pid}, epoch=epoch)
        assert view["binding"] is None and "pending" not in view and view["revision"] == project["revision"]
        retry = frame(host, "plugin.convert", {**request, "mutation_id": uuid4().hex}, epoch=epoch,
                      project_plugin_phase={"kind": "begin"})
        assert retry["fresh"] and retry["operation_id"] != op


def test_rotated_epoch_withdrawal_and_exact_not_applied_restore_reserved_delete(cold_host):
    with cold_host() as host:
        project = frame(host, "create", {"title": "Original", "mutation_id": uuid4().hex})["project"]
        pid = project["project_id"]
        session = frame(host, "session.create", {"title": "Keep", "project_id": pid, "mutation_id": uuid4().hex},
                        prefix="conversation.framework.")["session"]
        sid = session["session"]["conversation_id"]
        convert = {"mutation_id": uuid4().hex, "project_id": pid, "expected_revision": project["revision"],
                   "directory_access": {row["grant_ref"]: "read" for row in project["directories"]}, "purpose": "Index"}
        planned = frame(host, "plugin.convert", convert, project_plugin_phase={"kind": "begin"})
        reg = {"operation_id": planned["operation_id"], "registration_revision": 1,
               "registration_id": "toolreg_" + uuid4().hex,
               "skill": {"package_id": "user.tools.imported_agent_skill.s_yichen_project_" + planned["plugin_id"],
                         "version": "a" * 64, "content_pin": "b" * 64}}
        committed = frame(host, "plugin.convert", convert, project_plugin_phase={"kind": "complete",
            "operation_id": planned["operation_id"], "registration": reg, "withdrawal": None, "access_revision": 1})
        delete = {"mutation_id": uuid4().hex, "project_id": pid, "plugin_id": planned["plugin_id"],
                  "expected_revision": committed["committed_revision"], "confirm_internal_only": True}
        plan = frame(host, "plugin.delete", delete, project_plugin_phase={"kind": "begin"})
        assert plan["effect"] == "withdraw" and plan["previous"] == reg
        assert host._catalog.state.sessions[sid].state == "deleting"

    with cold_host() as host:
        op = plan["operation_id"]
        assert frame(host, "plugin.delete", delete, epoch="new", project_plugin_phase={
            "kind": "check", "operation_id": op,
        }) == {"current": True}
        proof = {"kind": "no_effect", "operation_id": op, "previous": reg, "proof": "sequence"}
        with pytest.raises(FrameworkError, match="skill_conflict"):
            frame(host, "plugin.delete", delete, epoch="new", project_plugin_phase={**proof, "previous": None})
        assert frame(host, "plugin.delete", delete, epoch="new", project_plugin_phase=proof) == {"status": "rejected"}
        assert frame(host, "plugin.receipt", {"operation": "delete", "request": delete}, epoch="new") == {"status": "rejected"}
        view = frame(host, "plugin.view", {"project_id": pid}, epoch="new")
        assert "pending" not in view and view["binding"]["skill"] == reg["skill"]
        [restored] = frame(host, "list", {}, epoch="new")["projects"]
        assert restored["project_id"] == pid and restored["revision"] == committed["committed_revision"] + 1
        assert host._catalog.state.sessions[sid].state == "open"


@pytest.mark.parametrize("proof_field", ["withdrawn_revision", "observed_revision"])
def test_exact_terminal_projection_and_disposal(native, tmp_path, proof_field):
    host, _, invoke, session = native
    directory = tmp_path / "source"
    directory.mkdir()
    scope, _ = session(directory)
    pid = scope["project_id"]
    [project] = invoke(PREFIX + "list")["projects"]
    request = {"mutation_id": uuid4().hex, "project_id": pid, "expected_revision": project["revision"],
               "directory_access": {item["grant_ref"]: "read" for item in project["directories"]}, "purpose": "Index documents"}
    def phase(action, payload, kind, **fields):
        return frame(host, "plugin." + action, payload, project_plugin_phase={"kind": kind, **fields})

    pending = phase("convert", request, "begin")
    reg = {"operation_id": pending["operation_id"], "registration_revision": 1, "registration_id": "toolreg_" + uuid4().hex,
           "skill": {"package_id": "user.tools.imported_agent_skill.s_yichen_project_" + pending["plugin_id"],
                     "version": "a" * 64, "content_pin": "b" * 64}}
    done = phase("convert", request, "complete", operation_id=reg["operation_id"], registration=reg,
                 withdrawal=None, access_revision=7)
    assert done["status"] == "committed" and phase("convert", request, "begin") == done
    view = phase("view", {"project_id": pid}, "view")
    assert view["registration"] == reg and "registration" not in view["view"]["binding"]
    assert view["view"]["binding"]["skill_current"] is False
    release = {"mutation_id": uuid4().hex, "project_id": pid, "plugin_id": pending["plugin_id"],
               "expected_revision": done["committed_revision"]}
    retirement = phase("release", release, "begin")
    assert retirement["effect"] == "withdraw" and retirement["previous"] == reg
    proof = {"registration": reg, "operation_id": retirement["operation_id"], proof_field: 3 if proof_field == "observed_revision" else 2}
    assert phase("release", release, "complete", operation_id=proof["operation_id"], registration=None,
                 withdrawal=proof, access_revision=None)["status"] == "committed"
    assert frame(host, "plugin.view", {"project_id": pid})["binding"] is None
