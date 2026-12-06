from contextlib import contextmanager
from dataclasses import replace
import json
from time import monotonic
from types import SimpleNamespace
from uuid import uuid4

import pytest

from core.conversation_framework import FRAMEWORK_OPERATIONS, FrameworkError
from core.conversation_framework import storage
from core.conversation_framework.engineering_tools import EngineeringUnavailable
from core.conversation_framework.native_host import NATIVE_OPERATIONS, NativeConversationHost
from core.conversation_framework.wire import PROJECT_DIRECTORY_UPDATE


def uid():
    return uuid4().hex


@pytest.fixture
def sandbox(tmp_path):
    folders = [tmp_path / name for name in ("original", "second", "third")]
    for folder in folders:
        folder.mkdir()
        (folder / "original.txt").write_text(folder.name, encoding="utf-8")
    gateway = SimpleNamespace(selected=folders[0], revoke=True, calls=[], models=())

    def native_request(**request):
        frame = request["payload"]
        action, payload = frame["action"], frame["payload"]
        gateway.calls.append((action, payload))
        if action == "directory.select":
            assert payload == {}
            return {"path": None if gateway.selected is None else str(gateway.selected)}
        if action == "browser.document.revoke":
            return {"revoked": gateway.revoke}
        if action == "browser.close_owned":
            return {"closed": 0}
        pytest.fail(f"unexpected native request: {action}")

    @contextmanager
    def open_host():
        host = NativeConversationHost(roots=SimpleNamespace(data_root=tmp_path / "data"),
            model_options=lambda: gateway.models, tool_options=lambda: (), gateway=SimpleNamespace(request=native_request),
            enable_plugin_mcp=False)
        try:
            yield host
        finally:
            host.close()

    return folders, gateway, open_host


def wire(operation, /, **payload):
    return {"operation": "conversation.framework." + operation, "payload": payload,
            "owner_person_id": "owner", "subject_id": "owner", "workspace_id": "workspace", "identity_epoch": "test-epoch"}


def call(host, operation, /, **payload):
    with host.invocation(wire(operation, **payload)) as incoming:
        return host.dispatch(incoming.operation, incoming.payload)


def pick(host, gateway, folder, project=None):
    gateway.selected = folder
    scope = {} if project is None else {"project_id": project["project_id"]}
    return call(host, "project.directory.select", request_id=uid(), **scope)["directory_selection_ref"]


def update(project, keep, picks=()):
    return {"mutation_id": uid(), "project_id": project["project_id"], "expected_revision": project["revision"],
            "retain_grant_refs": keep, "directory_selection_refs": list(picks)}


def bind(host, project):
    session = call(host, "session.create", mutation_id=uid(), project_id=project["project_id"], title="Session")["session"]
    with host.invocation(wire("agent.view")):
        return host.issue_binding(project["project_id"], session["session"]["conversation_id"])


def test_original_grant_survives_v1_reload_and_each_revocation_leaves_files(sandbox):
    folders, gateway, open_host = sandbox
    with open_host() as host:
        legacy_pick = pick(host, gateway, folders[0])
        create = {"mutation_id": uid(), "title": "Legacy", "directory_selection_ref": legacy_pick}
        legacy = call(host, "project.create", **create)["project"]
        first = legacy["directories"][0]["grant_ref"]
        on_disk = json.loads((host.root / "directory.json").read_bytes())["projects"][legacy["project_id"]]
        assert on_disk["directory_grant_ref"] == first and "selected_directories" not in on_disk

    with open_host() as host:
        assert call(host, "project.list")["projects"] == [legacy]
        proofs = [pick(host, gateway, folder, legacy) for folder in folders[1:]]
        mutation = update(legacy, [first], proofs)
        result = call(host, "project.directory.update", **mutation)
        assert call(host, "project.directory.update", **mutation) == result
        assert call(host, "mutation.receipt", operation="project.directory.update", request=mutation) == {
            "status": "committed", "project_id": legacy["project_id"], "conversation_id": None}
        current = result["project"]
        refs = [item["grant_ref"] for item in current["directories"]]
        assert len(set(refs)) == 3 and refs[0] == first
        assert [item["display_path"] for item in current["directories"]] == list(map(str, folders))
        assert gateway.calls == [("directory.select", {})] * 3

    with open_host() as host:
        assert call(host, "project.list")["projects"] == [current]
        before = bind(host, current)
        assert host._issued[before].scope.directory_grant_refs == tuple(refs)
        reduced = call(host, "project.directory.update", **update(current, [refs[0], refs[2]]))["project"]
        assert not host.validate_binding(before)
        assert [item["grant_ref"] for item in reduced["directories"]] == [refs[0], refs[2]]
        with pytest.raises(FileNotFoundError):
            host.directory_authority.grant_identity(host._native_actor, refs[1])
        assert host.directory_authority.resolve_grant(host._native_actor, refs[2]) == folders[2]
        empty = call(host, "project.directory.update", **update(reduced, []))["project"]
        assert not empty["has_directory"] and empty["directory_display_path"] is None and empty["directories"] == []
        assert host._issued[bind(host, empty)].scope.directory_grant_refs == ()
        assert call(host, "project.create", **create)["project"]["directories"] == []
        assert call(host, "project.directory.update", **mutation)["project"] == empty
        assert all((folder / "original.txt").read_text(encoding="utf-8") == folder.name for folder in folders)


def test_folder_requests_cannot_inject_paths_reuse_or_cross_project_picks(sandbox):
    folders, gateway, open_host = sandbox
    with open_host() as host:
        assert PROJECT_DIRECTORY_UPDATE in NATIVE_OPERATIONS and PROJECT_DIRECTORY_UPDATE not in FRAMEWORK_OPERATIONS
        first = call(host, "project.create", mutation_id=uid(), title="First")["project"]
        second = call(host, "project.create", mutation_id=uid(), title="Second")["project"]
        with pytest.raises(FrameworkError, match="actor_denied"):
            host.dispatch(PROJECT_DIRECTORY_UPDATE, update(first, []))
        with pytest.raises(FrameworkError, match="request_invalid"):
            call(host, "project.directory.select", request_id=uid(), project_id=first["project_id"], path=str(folders[0]))
        with pytest.raises(FrameworkError, match="request_invalid"):
            call(host, "project.directory.update", **update(first, []), path=str(folders[0]))
        assert not gateway.calls
        gateway.selected = None
        cancelled = {"request_id": uid(), "project_id": first["project_id"]}
        assert call(host, "project.directory.select", **cancelled)["status"] == "cancelled"
        assert call(host, "project.directory.select", **cancelled)["status"] == "cancelled"
        with pytest.raises(FrameworkError, match="selection_invalid"):
            call(host, "project.directory.select", **{**cancelled, "project_id": second["project_id"]})
        assert len(gateway.calls) == 1

        proof = pick(host, gateway, folders[0], first)
        with pytest.raises(FrameworkError, match="selection_expired"):
            call(host, "project.directory.update", **update(second, [], [proof]))
        with pytest.raises(FrameworkError, match="selection_expired"):
            call(host, "project.create", mutation_id=uid(), title="Wrong selection", directory_selection_ref=proof)
        changed = call(host, "project.directory.update", **update(first, [], [proof]))["project"]
        assert changed["directory_display_path"] == str(folders[0])
        with pytest.raises(FrameworkError, match="revision_conflict"):
            call(host, "project.directory.update", **update(first, []))
        with pytest.raises(FrameworkError, match="selection_expired"):
            call(host, "project.directory.update", **update(changed, [], [proof]))
        duplicate = pick(host, gateway, folders[0], changed)
        with pytest.raises(FrameworkError, match="duplicate_invalid"):
            call(host, "project.directory.update", **update(changed, [changed["directories"][0]["grant_ref"]], [duplicate]))
        stored = host._catalog.state.projects[changed["project_id"]]
        downgraded = replace(host._native_actor, core_admin=False, features=frozenset({"project.read", "project.manage"}))
        projection = host._project_view(downgraded, stored)
        assert projection["directories"] == [] and not projection["capabilities"]["set_directories"]
        assert projection["directory_display_path"] is None and host._directory_refs(downgraded, stored) == ()


def test_child_folder_changes_invalidate_parent_effects_and_close_exact_previews(sandbox):
    folders, gateway, open_host = sandbox
    with open_host() as host:
        parent = call(host, "project.create", mutation_id=uid(), title="Parent")["project"]
        child = call(host, "project.create", mutation_id=uid(), title="Child", parent_project_id=parent["project_id"])["project"]
        other = call(host, "project.create", mutation_id=uid(), title="Other")["project"]
        keep = [item["grant_ref"] for item in child["directories"]]
        proof = pick(host, gateway, folders[1], child)
        extended = call(host, "project.directory.update", **update(child, keep, [proof]))["project"]
        granted = extended["directories"][-1]["grant_ref"]
        list_directory = "workbench.common.conversation-engineering.list-directory.v1"
        parents, children, unrelated = [bind(host, project) for project in (parent, child, other)]
        parent_context, child_context, other_context = [host._issued[binding] for binding in (parents, children, unrelated)]
        for context in (parent_context, child_context):
            assert host._engineering.plan(context, list_directory, {"path": str(folders[1])}).root.ref == granted
            assert granted not in {item.ref for item in host._engineering._projects(context, access="process")[0]}
            host._document_grants[(context.scope.project_id, context.scope.conversation_id, context.scope.owner_epoch, granted)] = monotonic() + 60
        with pytest.raises(EngineeringUnavailable, match="outside_grant"):
            host._engineering.plan(other_context, list_directory, {"path": str(folders[1])})

        proof = pick(host, gateway, folders[2], extended)
        removal = update(extended, keep, [proof])
        metadata = host.directory_authority.root / "grants"
        files_before = set(metadata.iterdir())
        gateway.revoke = False
        with pytest.raises(FrameworkError, match="preview_busy"):
            call(host, "project.directory.update", **removal)
        assert host.validate_binding(parents) and host.validate_binding(children)
        assert not host._catalog.state.directory_cleanup_refs
        assert set(metadata.iterdir()) == files_before
        gateway.revoke = True
        gateway.calls.clear()
        call(host, "project.directory.update", **removal)
        assert not host.validate_binding(parents) and not host.validate_binding(children) and host.validate_binding(unrelated)
        assert [(action, payload["scope"]["conversation_id"], payload["grant_ref"]) for action, payload in gateway.calls] == [
            ("browser.document.revoke", context.scope.conversation_id, granted) for context in (parent_context, child_context)]
        assert folders[1].is_dir()


@pytest.mark.parametrize("interrupted", [False, True])
def test_partial_folder_addition_cleans_only_unpublished_grants(sandbox, monkeypatch, interrupted):
    folders, gateway, open_host = sandbox

    class ProcessInterrupted(BaseException):
        pass

    with open_host() as host:
        project = call(host, "project.create", mutation_id=uid(), title="Keep existing")["project"]
        ref = project["directories"][0]["grant_ref"]
        proofs = [pick(host, gateway, folder, project) for folder in folders[1:]]
        request = update(project, [ref], proofs)
        authority = host.directory_authority
        metadata = authority.root / "grants"
        before = set(metadata.iterdir())
        original_save = authority._save
        writes = []

        def fail_second(actor, grant_ref, *selected):
            if writes:
                raise ProcessInterrupted() if interrupted else OSError("synthetic second grant failure")
            writes.append(grant_ref)
            return original_save(actor, grant_ref, *selected)

        with monkeypatch.context() as patch:
            patch.setattr(authority, "_save", fail_second)
            if interrupted:
                with pytest.raises(ProcessInterrupted):
                    call(host, "project.directory.update", **request)
            else:
                with pytest.raises(FrameworkError, match="project_directory_write_failed"):
                    call(host, "project.directory.update", **request)
        assert call(host, "project.list")["projects"] == [project]
        if interrupted:
            assert set(metadata.iterdir()) == before | {metadata / (writes[0] + ".json")}
            assert len(host._catalog.state.directory_cleanup_refs) == 2
        else:
            assert set(metadata.iterdir()) == before
            assert not host._catalog.state.directory_cleanup_refs
            current = call(host, "project.directory.update", **request)["project"]
            assert len(current["directories"]) == 3

    if interrupted:
        with open_host() as host:
            assert call(host, "project.list")["projects"] == [project]
            pick(host, gateway, folders[1], project)
            assert set(metadata.iterdir()) == before and not host._catalog.state.directory_cleanup_refs
            assert host.directory_authority.resolve_grant(host._native_actor, ref).is_dir()
    assert all((folder / "original.txt").read_text(encoding="utf-8") == folder.name for folder in folders)


@pytest.mark.parametrize("published", [False, True])
def test_uncertain_catalog_write_defers_cleanup_until_authoritative_reopen(sandbox, monkeypatch, published):
    folders, gateway, open_host = sandbox
    with open_host() as host:
        project = call(host, "project.create", mutation_id=uid(), title="Uncertain save")["project"]
        ref = project["directories"][0]["grant_ref"]
        before = set((host.directory_authority.root / "grants").iterdir())
        proof = pick(host, gateway, folders[1], project)
        request = update(project, [ref], [proof])
        original_write = storage._atomic_write_bytes

        def fail_catalog_ack(path, raw, **kwargs):
            if path == host.root / "directory.json" and b'"selected_directories"' in raw:
                if published:
                    original_write(path, raw, **kwargs)
                raise OSError("synthetic uncertain catalog write")
            return original_write(path, raw, **kwargs)

        with monkeypatch.context() as patch:
            patch.setattr(storage, "_atomic_write_bytes", fail_catalog_ack)
            with pytest.raises(FrameworkError, match="storage_result_unknown"):
                call(host, "project.directory.update", **request)
        metadata = host.directory_authority.root / "grants"
        assert len(set(metadata.iterdir()) - before) == 1

    with open_host() as host:
        pick(host, gateway, folders[1], project)
        [current] = call(host, "project.list")["projects"]
        assert not host._catalog.state.directory_cleanup_refs
        if published:
            added = current["directories"][1]["grant_ref"]
            assert host.directory_authority.resolve_grant(host._native_actor, added) == folders[1]
            assert call(host, "project.directory.update", **request)["project"] == current
        else:
            assert current == project and set(metadata.iterdir()) == before
        assert host.directory_authority.resolve_grant(host._native_actor, ref).is_dir()


def test_folder_metadata_cleanup_retries_after_reopen_without_reviving_access(sandbox, monkeypatch):
    folders, _, open_host = sandbox
    with open_host() as host:
        project = call(host, "project.create", mutation_id=uid(), title="Original")["project"]
        ref = project["directories"][0]["grant_ref"]
        def unavailable(_):
            raise OSError("synthetic cleanup unavailable")
        monkeypatch.setattr(host, "_forget_directory_grant", unavailable)
        current = call(host, "project.directory.update", **update(project, []))["project"]
        assert host._catalog.state.directory_cleanup_refs == [ref]
        assert host.directory_authority.grant_identity(host._native_actor, ref)[0].is_dir()
        assert current["directories"] == []

    with open_host() as host:
        assert call(host, "project.list")["projects"] == [current]
        assert not host._catalog.state.directory_cleanup_refs
        with pytest.raises(FileNotFoundError):
            host.directory_authority.grant_identity(host._native_actor, ref)
        assert all(folder.is_dir() for folder in folders)


def test_interrupted_project_deletion_cleans_only_its_private_records_and_grants(sandbox, monkeypatch):
    folders, gateway, open_host = sandbox
    model, route, item = "model:fixture", "a" * 64, uid()
    gateway.models = (model,)
    with open_host() as host:
        projects = [call(host, "project.create", mutation_id=uid(), title=folder.name,
                         directory_selection_ref=pick(host, gateway, folder))["project"] for folder in folders[:2]]
        target, keep = projects
        target = call(host, "project.directory.update", **update(target, [target["directories"][0]["grant_ref"]],
                      [pick(host, gateway, folders[2], target)]))["project"]
        contexts = [host._issued[bind(host, project)] for project in (target, keep)]
        for project, context in zip((target, keep), contexts, strict=True):
            host._write_provider_protocol(context, model, route, item, {"deepseek_reasoning": project["title"]})
        private = [host.root / "provider_protocol" / context.history_id / "events.jsonl" for context in contexts]
        original_bytes = [path.read_bytes() for path in private]
        assert original_bytes[0] != original_bytes[1]
        keep_ref = keep["directories"][0]["grant_ref"]
        metadata = host.directory_authority.root / "grants"
        original_keep_grant = (metadata / (keep_ref + ".json")).read_bytes()
        deletion = {"mutation_id": uid(), "project_id": target["project_id"], "expected_revision": target["revision"],
                    "confirm_internal_only": True}
        def interrupted(history_id):
            assert history_id == contexts[0].history_id
            raise OSError("synthetic interruption after the accepted deletion")
        with monkeypatch.context() as patch:
            patch.setattr(host._provider_protocol, "delete", interrupted)
            with pytest.raises(FrameworkError, match="deletion_result_unknown"):
                call(host, "project.delete", **deletion)

    gateway.calls.clear()
    with open_host() as host:
        assert call(host, "mutation.receipt", operation="project.delete", request=deletion) == {"status": "unknown"}
        assert not gateway.calls and [path.read_bytes() for path in private] == original_bytes
        assert call(host, "project.list")["projects"] == [keep]
        assert not private[0].exists() and private[1].read_bytes() == original_bytes[1]
        assert gateway.calls == [("browser.close_owned", {"project_id": target["project_id"],
                                "conversation_id": contexts[0].scope.conversation_id, "owner_epoch": 0})]
        assert call(host, "mutation.receipt", operation="project.delete", request=deletion)["status"] == "committed"
        assert list(metadata.iterdir()) == [metadata / (keep_ref + ".json")]
        assert (metadata / (keep_ref + ".json")).read_bytes() == original_keep_grant
        with host.invocation(wire("agent.view")):
            fresh = host._issued[host.issue_binding(keep["project_id"], contexts[1].scope.conversation_id)]
            assert host._read_provider_protocol(fresh, model, route, (item,)) == {item: {"deepseek_reasoning": keep["title"]}}
            assert host._read_provider_protocol(fresh, model, "b" * 64, (item,)) == {}
        assert all((folder / "original.txt").read_text(encoding="utf-8") == folder.name for folder in folders)
