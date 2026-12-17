import builtins
from contextlib import closing, contextmanager, nullcontext
from hashlib import sha256
from io import BytesIO
import os
from time import time_ns
from types import SimpleNamespace
from uuid import uuid4
import zipfile

import pytest

from core.beichen_hub.sequence_protocol.package_archive import archive_bytes
from core.conversation_framework import FrameworkError
from core.conversation_framework.native_host import NativeConversationHost
from core.conversation_framework.project_archive import validate
from core.conversation_framework import project_archive_codec as codec
from core.conversation_framework.project_plugin_pages import capture_archive_pages
from core.conversation_framework.storage import canonical
from core.shared.project_bound_skill_wire import ProjectPluginArchiveSkill, skill_package
from tests.beichen_hub.test_sequence_owned_async import graph  # noqa: F401


def _pin(raw):
    return sha256(raw).hexdigest()


def _skill(name, *, compressed=False):
    files = {f"{name}/SKILL.md": (f"---\nname: {name}\ndescription: User guide\n---\n"
                                  "Read [layout](references/layout.md) before drafting.\n").encode(),
             f"{name}/references/layout.md": b"First arrange panels, then add captions.\n"}
    if not compressed:
        return archive_bytes(files)
    buffer = BytesIO()
    with zipfile.ZipFile(buffer, "w", compression=zipfile.ZIP_DEFLATED) as archive:
        for item in files:
            archive.writestr(item, files[item])
    return buffer.getvalue()


def _bundle(names=(), *, page_ids=("gallery", "desk")):
    files, skills, pages = {}, [], []
    for index, name in enumerate(names, 1):
        slot = f"skill-{index}"
        raw = _skill(name, compressed=(index == 1))
        files[f"skills/{slot}.zip"] = raw
        skills.append({"slot": slot, "sha256": _pin(raw)})
    for page_id in page_ids:
        data = {"index.html": b'<h1>Page</h1><script src="assets/list.js"></script>',
                "assets/list.js": b"document.querySelector('h1').textContent = 'Ready';"}
        pages.append({"page_id": page_id, "title": page_id.capitalize(), "entry": "index.html", "assets": [
            {"path": path, "sha256": _pin(raw)} for path, raw in data.items()]})
        files.update({f"pages/{page_id}/{path}": raw for path, raw in data.items()})
    nav = codec.navigation_v2("Portfolio", "Sample project material", 1, False, skills, pages)
    return nav, files


def test_v2_codec_preserves_original_complete_zip_and_page_order():
    nav, files = _bundle(("panel-guide", "caption-guide"))
    contents = codec.decode_contents(codec.encode(nav, files), validate)
    assert contents.nav == nav and contents.files == files
    assert contents.skills == tuple({**row, "name": name, "size_bytes": len(files[f"skills/{row['slot']}.zip"])}
                                    for row, name in zip(nav["skills"], ("panel-guide", "caption-guide"), strict=True))
    assert [row["page_id"] for row in contents.nav["pages"]] == ["gallery", "desk"]


def test_v2_production_codec_does_not_depend_on_excluded_beichen_runtime(monkeypatch):
    nav, files = _bundle(("panel-guide",))
    original_import = builtins.__import__

    def import_guard(name, *args, **kwargs):
        if name == "core.beichen_hub" or name.startswith("core.beichen_hub."):
            raise ModuleNotFoundError("the Workbench sidecar excludes Beichen")
        return original_import(name, *args, **kwargs)

    monkeypatch.setattr(builtins, "__import__", import_guard)
    assert codec.decode(codec.encode(nav, files), validate) == (nav, files)


def test_passive_metadata_merge_is_bounded_before_construction():
    from core.shared.agent_skill_material import _SkillLoader

    frontmatter = "defaults: &defaults {author: workshop, mode: offline}\nmetadata: {<<: *defaults, role: reader}\n"
    loader = _SkillLoader(frontmatter, max_nodes=32)
    assert loader.get_single_data()["metadata"] == {"author": "workshop", "mode": "offline", "role": "reader"}
    loader.dispose()

    loader = _SkillLoader(frontmatter, max_nodes=32)
    loader._merge_items = 1
    with pytest.raises(ValueError, match="YAML merge budget exceeded"):
        loader.get_single_data()
    loader.dispose()


@pytest.mark.parametrize("case", ["skill_digest", "skill_shape", "skill_duplicate", "skill_slot", "extra_skill",
                                  "legacy_draft", "page_digest", "page_entry", "reserved_page", "page_executable",
                                  "page_traversal", "page_url", "unlisted_asset", "overlap", "v1_imposter"])
def test_v2_codec_requires_exact_canonical_member_closure(case):
    nav, files = _bundle(("panel-guide", "caption-guide"))
    page, asset = nav["pages"][0], nav["pages"][0]["assets"][0]
    if case == "skill_digest":
        nav["skills"][0]["sha256"] = "0" * 64
    elif case in {"skill_shape", "skill_duplicate"}:
        raw = archive_bytes({"layout.md": b"not a complete Skill"}) if case == "skill_shape" else files["skills/skill-1.zip"]
        files["skills/skill-2.zip"] = raw
        nav["skills"][1]["sha256"] = _pin(raw)
    elif case == "skill_slot":
        nav["skills"][0]["slot"] = "skill-0"
    elif case == "extra_skill":
        files["skills/unlisted.zip"] = files["skills/skill-1.zip"]
    elif case == "legacy_draft":
        files["skill.json"] = canonical({"summary": "Legacy", "navigation": "A draft"})
    elif case == "page_digest":
        files["pages/gallery/index.html"] = b"<p>Changed</p>"
    elif case == "page_entry":
        page["entry"] = "missing.html"
    elif case == "reserved_page":
        page["page_id"] = "default-settings"
    elif case in {"page_executable", "page_traversal", "overlap"}:
        source = "pages/gallery/index.html"
        asset["path"] = {"page_executable": "start.ps1", "page_traversal": "../index.html", "overlap": "INDEX.HTML"}[case]
        files[f"pages/gallery/{asset['path']}"] = files[source]
    elif case == "page_url":
        page["url"] = "http://127.0.0.1:8190"
    elif case == "unlisted_asset":
        files["pages/gallery/unlisted.js"] = b"void 0;"
    else:
        nav["format"] = codec.FORMAT
    with pytest.raises(FrameworkError, match="project_plugin_archive_invalid"):
        codec.decode(codec.encode(nav, files), validate)


def test_v2_rejects_cumulative_nested_expansion_before_returning_data(monkeypatch):
    nav, files = _bundle(("panel-guide", "caption-guide"))
    expanded = 0
    for raw in (files["skills/skill-1.zip"], files["skills/skill-2.zip"]):
        with zipfile.ZipFile(BytesIO(raw)) as archive:
            expanded += sum(item.file_size for item in archive.infolist())
    monkeypatch.setattr(codec, "MAX_EXPANDED_SKILL_BYTES", expanded - 1)
    with pytest.raises(FrameworkError, match="project_plugin_archive_invalid"):
        codec.decode(codec.encode(nav, files), validate)


@pytest.fixture
def native(tmp_path, monkeypatch):
    roots = SimpleNamespace(data_root=tmp_path / "data", resource_root=tmp_path / "resources")
    roots.data_root.mkdir()
    roots.resource_root.mkdir()
    source, output, bound = tmp_path / "source.zip", tmp_path / "export.zip", tmp_path / "selected-directory"
    bound.mkdir()
    (bound / "original.txt").write_bytes(b"keep")
    calls = []

    def desktop(action, **payload):
        calls.append(action)
        return {"open": {"path": str(source)}, "save": {"path": str(output)}, "bind": {"path": str(bound)},
                "current": {"current": True}, "confirm": {"approved": True}}[action]

    @contextmanager
    def open_host(*, epoch="initial"):
        with closing(NativeConversationHost(roots=roots, model_options=lambda: (), tool_options=lambda: (),
                                            gateway=None, enable_plugin_mcp=False)) as host:
            monkeypatch.setattr(host._project_archive, "native", desktop)

            def call(action, payload=None, *, control_only=False, phase=None):
                operation = "conversation.framework.project.plugin." + action
                payload = {} if payload is None else payload
                request = dict(owner_person_id="local", subject_id="person", workspace_id="space", identity_epoch=epoch,
                               operation=operation, payload=payload)
                if phase is not None:
                    request["project_plugin_phase"] = phase
                with host.invocation(request, _control_only=control_only):
                    return host.dispatch(operation, payload)

            def install(preview=None):
                preview = preview or call("archive.preview_import")
                return call("archive.import", {"preview_ref": preview["preview_ref"], "destination": "bind"})

            yield host, call, install

    return SimpleNamespace(open=open_host, source=source, output=output, bound=bound, calls=calls)


def _sequence_transport(host, graph, monkeypatch, calls, *, epoch="initial", lose=(), is_current=lambda: True):
    from core.beichen_hub.capabilities.tool_package_contracts import ToolBindingKind
    from core.beichen_hub.sequence_protocol.project_bound_skills import PACKET, ProjectBoundSkills
    from core.beichen_hub.sequence_protocol.resources_access import SequenceResourcesAccess

    access = SequenceResourcesAccess(graph.state, graph.tools, graph.protocols, graph.registry)
    sequence = ProjectBoundSkills(graph.tools, lambda: access, host.root, "local")

    def transport(action, payload, *, timeout=30):
        if action in {"project.archive.current", "project.pages.current"}:
            return {"current": is_current()}
        assert action == "project.archive.bound_skills"
        calls.append(payload["action"])
        packet = dict(payload, owner_person_id="local", subject_id="person", workspace_id="space",
                      identity_epoch=epoch, worker_generation=1 if epoch == "initial" else 2)
        if payload["action"] in {"bound_register", "bound_withdraw"}:
            packet["commit_deadline_unix_ms"] = time_ns() // 1_000_000 + 3000
        reply = sequence.dispatch(PACKET.validate_python(packet), nullcontext)
        if payload["action"] in lose:
            raise RuntimeError("original owner response lost")
        return reply

    monkeypatch.setattr(host, "_native_request", transport)
    return ToolBindingKind.SKILL


def _lifecycle(call, action, request):
    plan = call(action, request, phase={"kind": "begin"})
    if plan["status"] != "pending":
        return plan
    return call(action, request, phase={"kind": "complete", "operation_id": plan["operation_id"],
                                       "registration": None, "access_revision": None, "withdrawal": None})


def _private_paths(host, project):
    from core.conversation_framework.project_bound_skills import _path
    from core.conversation_framework.project_plugin_pages import _location

    plugin_id = project.project_plugin.plugin_id
    [skill] = project.project_plugin.archive_skills
    scope = [project.workspace_id, project.owner_id, project.project_id, plugin_id]
    return _path(host, plugin_id, skill.origin_ref, skill.slot), _location(host, scope), skill.registration.skill.package_id


@pytest.mark.parametrize("action", ["release", "delete", "skill.remove"])
def test_v2_retirement_removes_only_exact_private_files_of_original_project(native, graph, monkeypatch, action):
    from core.beichen_hub.capabilities.tool_package_storage import load_tool_candidate

    nav, files = _bundle(("panel-guide",), page_ids=("gallery",))
    original_zip = codec.encode(nav, files)
    native.source.write_bytes(original_zip)
    calls = []
    with native.open() as (host, call, install):
        kind = _sequence_transport(host, graph, monkeypatch, calls)
        first = install()
        project = host._catalog.state.projects[first["project_id"]]
        skill, pages, package_id = _private_paths(host, project)
        candidate = graph.tools.registered_candidate(package_id)
        sequence_material = load_tool_candidate(graph.tools.store, candidate)
        assert skill.read_bytes() == files["skills/skill-1.zip"] and pages.is_file()
        foreign = skill.with_name("leave-this.bin")
        foreign.write_bytes(b"not an owned member")

        other_zip = codec.encode({**nav, "name": "Another project"}, files)
        native.source.write_bytes(other_zip)
        second = install()
        other = host._catalog.state.projects[second["project_id"]]
        kept_skill, kept_pages, kept_package = _private_paths(host, other)
        assert kept_skill.read_bytes() == skill.read_bytes()

        request = {"project_id": project.project_id, "plugin_id": first["plugin_id"],
                   "expected_revision": project.revision, "mutation_id": uuid4().hex}
        if action == "skill.remove":
            request["slot"] = "skill-1"
            result = call(action, request)
        else:
            if action == "delete":
                request["confirm_internal_only"] = True
            result = _lifecycle(call, action, request)
        assert result["status"] == "committed", result
        removed_count = 1 if action == "skill.remove" else 2
        assert result["private_material_cleanup"] == {"removed": removed_count if os.name == "nt" else 0,
            "absent": 0, "retained": 0 if os.name == "nt" else removed_count}
        if action == "skill.remove":
            assert call("skill.receipt", {"action": "remove", "request": request}) == result
        else:
            assert call("receipt", {"operation": action, "request": request}) == result
        assert graph.tools.registered_candidate(package_id) is None
        assert load_tool_candidate(graph.tools.store, candidate) == sequence_material
        assert graph.tools.read_current_owned_head(kept_package, kind) is not None
        assert kept_pages.is_file() and kept_skill.read_bytes() == files["skills/skill-1.zip"]
        assert native.source.read_bytes() == other_zip and (native.bound / "original.txt").read_bytes() == b"keep"
        assert foreign.read_bytes() == b"not an owned member"
        if os.name == "nt":
            assert (skill.exists(), pages.exists()) == (False, action == "skill.remove")


@pytest.mark.parametrize("action", ["release", "skill.remove"])
def test_v2_lost_withdrawal_receipt_reconciles_without_disposing_replaced_original(native, graph, monkeypatch, action):
    nav, files = _bundle(("panel-guide",), page_ids=("gallery",))
    raw = codec.encode(nav, files)
    native.source.write_bytes(raw)
    calls, lost = [], {"bound_withdraw"}
    with native.open() as (host, call, install):
        _sequence_transport(host, graph, monkeypatch, calls, lose=lost)
        first = install()
        project = host._catalog.state.projects[first["project_id"]]
        skill, pages, package_id = _private_paths(host, project)
        request = {"project_id": project.project_id, "plugin_id": first["plugin_id"],
                   "expected_revision": project.revision, "mutation_id": uuid4().hex}
        if action == "skill.remove":
            request["slot"] = "skill-1"
        with pytest.raises(FrameworkError, match="archive_skill_result_unknown"):
            if action == "release":
                _lifecycle(call, action, request)
            else:
                call(action, request)
        assert graph.tools.registered_candidate(package_id) is None
        assert skill.is_file() and pages.is_file()
        # A different file with exactly the same bytes is not the pinned object.
        replacement = skill.with_name("same-bytes.zip")
        replacement.write_bytes(skill.read_bytes())
        replacement.replace(skill)

    with native.open(epoch="reopened") as (host, call, _):
        _sequence_transport(host, graph, monkeypatch, calls, epoch="reopened", lose=lost)
        if action == "release":
            lookup = {"operation": action, "request": request}
            assert call("receipt", lookup) == {"status": "pending"}
            assert calls.count("bound_withdraw_receipt") == 0
            result = _lifecycle(call, action, request)
            assert call("receipt", lookup) == result
        else:
            lookup = {"action": "remove", "request": request}
            result = call("skill.receipt", lookup)
            assert call("skill.receipt", lookup) == result
        page_removed = int(action == "release" and os.name == "nt")
        assert result["status"] == "committed"
        assert result["private_material_cleanup"] == {"removed": page_removed, "absent": 0,
            "retained": 1 + int(action == "release") - page_removed}
        assert pages.exists() == (not page_removed) and skill.read_bytes() == files["skills/skill-1.zip"]
        assert calls.count("bound_withdraw") == calls.count("bound_withdraw_receipt") == 1
        assert native.source.read_bytes() == raw and (native.bound / "original.txt").read_bytes() == b"keep"


@pytest.mark.skipif(os.name != "nt", reason="disposition by handle is a Windows-only effect")
def test_v2_reopen_after_revocation_retires_only_the_original_accepted_local_plan(native, graph, monkeypatch):
    from core.conversation_framework import project_private_material as material

    nav, files = _bundle(("panel-guide",), page_ids=("gallery",))
    native.source.write_bytes(codec.encode(nav, files))
    calls, disposed = [], []
    original = material._dispose_win32

    def dispose(handle):
        original(handle)
        disposed.append(True)

    monkeypatch.setattr(material, "_dispose_win32", dispose)
    with native.open() as (host, call, install):
        _sequence_transport(host, graph, monkeypatch, calls, is_current=lambda: not disposed)
        first = install()
        project = host._catalog.state.projects[first["project_id"]]
        skill, pages, package_id = _private_paths(host, project)
        request = {"project_id": project.project_id, "plugin_id": first["plugin_id"],
                   "expected_revision": project.revision, "mutation_id": uuid4().hex, "confirm_internal_only": True}
        with pytest.raises(FrameworkError, match="project_plugin_operation_pending"):
            _lifecycle(call, "delete", request)
        assert disposed == [True]
        assert graph.tools.registered_candidate(package_id) is None and not skill.exists() and pages.is_file()

    with native.open(epoch="reopened") as (host, call, _):
        _sequence_transport(host, graph, monkeypatch, calls, epoch="reopened")
        lookup = {"operation": "delete", "request": request}
        assert call("receipt", lookup) == {"status": "pending"} and pages.is_file()
        result = _lifecycle(call, "delete", request)
        assert result["status"] == "committed"
        assert result["private_material_cleanup"] == {"removed": 1, "absent": 1, "retained": 0}
        assert call("receipt", lookup) == result
        assert first["project_id"] not in host._catalog.state.projects and not pages.exists()
        assert disposed == [True, True] and calls.count("bound_withdraw") == 1 and "bound_withdraw_receipt" not in calls


def test_v2_recovery_never_reselects_files_for_an_older_unpinned_retirement(native, graph, monkeypatch):
    nav, files = _bundle(("panel-guide",), page_ids=("gallery",))
    native.source.write_bytes(codec.encode(nav, files))
    calls = []
    with native.open() as (host, call, install):
        _sequence_transport(host, graph, monkeypatch, calls, lose={"bound_withdraw"})
        first = install()
        project = host._catalog.state.projects[first["project_id"]]
        skill, pages, _ = _private_paths(host, project)
        request = {"project_id": project.project_id, "plugin_id": first["plugin_id"],
                   "expected_revision": project.revision, "mutation_id": uuid4().hex}
        with pytest.raises(FrameworkError, match="archive_skill_result_unknown"):
            _lifecycle(call, "release", request)
        # Simulate an already issued receipt written by the previous build.
        key = host._catalog.state.projects[project.project_id].project_plugin_pending
        with host._guard:
            record = host._catalog.state.mutations[key]
            fields = {k: v for k, v in record.response.items() if k != "private_material_plan"}
            host._record_mutation(key, record.model_copy(update={"response": fields}))
    with native.open(epoch="reopened") as (host, call, _):
        _sequence_transport(host, graph, monkeypatch, calls, epoch="reopened")
        result = _lifecycle(call, "release", request)
        assert result["private_material_cleanup"] == {"removed": 0, "absent": 0, "retained": 2}
        assert skill.is_file() and pages.is_file()
        assert calls.count("bound_withdraw") == calls.count("bound_withdraw_receipt") == 1


@pytest.mark.skipif(os.name != "nt", reason="Windows sharing denies the exclusive deletion handle")
def test_private_copy_with_an_open_read_handle_is_reported_retained(tmp_path):
    from core.conversation_framework.project_private_material import capture_file, retire_file

    data = b"private bytes"
    path = tmp_path / "private-copy.zip"
    path.write_bytes(data)
    proof = capture_file(path, len(data), _pin(data))
    assert proof["state"] == "pinned"
    with path.open("rb") as reader:
        assert retire_file(path, len(data), proof, lambda: None) == "retained"
        assert reader.read() == data and path.read_bytes() == data


def test_page_only_archive_native_import_freezes_bytes_and_exports_every_page(native):
    nav, files = _bundle()
    raw = codec.encode(nav, files)
    native.source.write_bytes(raw)
    with native.open() as (host, call, install):
        with pytest.raises(FrameworkError, match="native_operation_denied"):
            call("archive.preview_import", control_only=True)
        preview = call("archive.preview_import")
        assert preview["format"] == codec.FORMAT_V2 and not preview["skills"]
        assert not host._native_cleanup_scanned and not host._catalog.state.mutations
        assert preview["parts"]["pages"] == {"present": True, "size_bytes": sum(map(len, files.values()))}
        assert [page["page_id"] for page in preview["pages"]] == ["gallery", "desk"]
        native.source.write_bytes(b"changed after preview")
        first = install(preview)
        assert first["status"] == "imported", first
        assert first == {"status": "imported", "project_id": first["project_id"], "plugin_id": first["plugin_id"],
                         "registered_skill_count": 0, "bound_skill_count": 0, "page_count": 2}
        project = host._catalog.state.projects[first["project_id"]]
        assert project.project_plugin.directory_access == {} and project.project_plugin.state == "prepared"
        assert capture_archive_pages(host, host._native_actor, project) == (nav["pages"], files)
        assert list(native.bound.iterdir()) == [native.bound / "original.txt"]
        assert (native.bound / "original.txt").read_bytes() == b"keep"
        assert call("archive.inspect_skill", {"project_id": project.project_id, "expected_revision": project.revision}) == {"status": "absent"}

    native.source.write_bytes(raw)
    with native.open(epoch="restarted") as (host, call, install):
        assert install() == {**first, "status": "already_imported"}
        assert native.calls.count("bind") == 1
        project = host._catalog.state.projects[first["project_id"]]
        request = {"project_id": project.project_id, "expected_revision": project.revision}
        preview = call("archive.preview_export", request)
        selection = {"preview_ref": preview["preview_ref"], "include_chats": False, "include_folders": False}
        with pytest.raises(FrameworkError, match="complete_selection_required"):
            call("archive.export", {**selection, "include_pages": False})
        assert not native.output.exists()
        selection["preview_ref"] = call("archive.preview_export", request)["preview_ref"]
        assert call("archive.export", selection) == {"status": "saved"}
        assert codec.decode(native.output.read_bytes(), validate) == (nav, files)


def test_page_revision_change_invalidates_export_and_never_overwrites_on_reimport(native, monkeypatch):
    nav, files = _bundle()
    native.source.write_bytes(codec.encode(nav, files))
    with native.open() as (host, call, install):
        def current(action, payload, *, timeout=30):
            assert action == "project.pages.current" and payload == {}
            return {"current": True}

        monkeypatch.setattr(host, "_native_request", current)
        result = install()
        project = host._catalog.state.projects[result["project_id"]]
        revision = {"project_id": project.project_id, "expected_revision": project.revision}
        preview = call("archive.preview_export", revision)
        page_request = {**revision, "plugin_id": project.project_plugin.plugin_id}
        page_view = call("pages.list", page_request)
        changed = call("pages.reorder", {**page_request, "pages_revision": page_view["pages_revision"], "order": ["desk", "gallery"]})
        selection = {"preview_ref": preview["preview_ref"], "include_chats": False, "include_folders": False}
        with pytest.raises(FrameworkError, match="preview_changed"):
            call("archive.export", selection)
        assert not native.output.exists()
        duplicate = install()
        assert duplicate["status"] == "not_ready" and duplicate["reason"] == "original_material_changed"
        assert call("pages.list", page_request) == changed and native.calls.count("bind") == 1


def test_archive_is_nonreentrant_until_original_confirmation_finishes(native, monkeypatch):
    nav, files = _bundle()
    native.source.write_bytes(codec.encode(nav, files))
    with native.open() as (host, _, install):
        original = host._project_archive.native
        concurrent = []

        def confirm(action, **payload):
            if action == "confirm":
                with pytest.raises(FrameworkError, match="project_plugin_archive_busy"):
                    install()
                concurrent.append(action)
            return original(action, **payload)

        monkeypatch.setattr(host._project_archive, "native", confirm)
        first = install()
        assert first["status"] == "imported"
        assert install() == {**first, "status": "already_imported"}
        assert concurrent == ["confirm"]
        assert list(host._catalog.state.projects) == [first["project_id"]]
        assert len(host._catalog.state.mutations) == 1


def _owner_binding(project, inputs, origin_ref):
    """Synthetic proof for archive orchestration fault tests, not a Sequence registration."""
    binding = project.project_plugin
    records = []
    for slot, raw in inputs:
        records.append(ProjectPluginArchiveSkill(slot=slot, name=f"test-{slot}", archive_sha256=_pin(raw), origin_ref=origin_ref,
            registration={"skill": {"package_id": skill_package(binding.plugin_id, slot, origin_ref), "version": "b" * 64,
                                    "content_pin": "c" * 64}, "registration_id": "toolreg_" + uuid4().hex,
                          "registration_revision": 1, "operation_id": origin_ref}))
    return project.model_copy(update={"project_plugin": binding.model_copy(update={"archive_skills": records, "state": "active"})})


def test_archive_reports_limit_before_binding_any_directory(native, monkeypatch):
    from core.conversation_framework import project_bound_skills as owner

    nav, files = _bundle(("panel-guide", "caption-guide"))
    native.source.write_bytes(codec.encode(nav, files))
    monkeypatch.setattr(owner, "archive_skill_limit", lambda _host: 1)
    with native.open() as (host, call, install):
        preview = call("archive.preview_import")
        assert preview["skill_limit"] == 1 and len(preview["skills"]) == 2
        assert install(preview) == {"status": "not_ready", "phase": "skills", "reason": "skill_limit_exceeded", "skill_limit": 1}
        assert not host._catalog.state.mutations and not host._catalog.state.projects and "bind" not in native.calls


def test_archive_owner_unknown_stays_unready_and_only_checks_original_receipt(native, monkeypatch):
    from core.conversation_framework import project_bound_skills as owner

    nav, files = _bundle(("panel-guide",), page_ids=("gallery",))
    native.source.write_bytes(codec.encode(nav, files))
    calls, receipt_current = [], False

    def install_skills(host, actor, project, inputs, current, import_ref, *, reconcile=False):
        assert project == host._catalog.state.projects[project.project_id]
        assert host._catalog.state.mutations[import_ref].response["phase"] == "skills"
        assert inputs == [("skill-1", files["skills/skill-1.zip"])]
        calls.append((reconcile, import_ref))
        current()
        if not reconcile or not receipt_current:
            raise FrameworkError("project_plugin_archive_skill_result_unknown")
        return _owner_binding(project, inputs, import_ref)

    monkeypatch.setattr(owner, "install_archive_skills", install_skills)
    monkeypatch.setattr(owner, "capture_archive_skills", lambda *_: [("skill-1", files["skills/skill-1.zip"])])
    with native.open() as (host, call, install):
        assert install() == {"status": "unknown", "phase": "skills", "reason": "skill_result_unknown"}
        [project] = host._catalog.state.projects.values()
        assert not project.project_plugin.archive_skills
        with pytest.raises(FrameworkError, match="management_denied"):
            capture_archive_pages(host, host._native_actor, project)

    with native.open(epoch="restarted") as (host, call, install):
        assert install()["status"] == "unknown"
        receipt_current = True
        finished = install()
        assert finished == {"status": "already_imported", "project_id": project.project_id,
                            "plugin_id": project.project_plugin.plugin_id,
                            "registered_skill_count": 1, "bound_skill_count": 1, "page_count": 1}
        assert install() == finished
        [current] = host._catalog.state.projects.values()
        assert current.project_plugin.directory_access == {} and current.project_plugin.registration is None
        assert capture_archive_pages(host, host._native_actor, current)[0] == nav["pages"]
        assert [reconcile for reconcile, _ in calls] == [False, True, True]
        assert len({ref for _, ref in calls}) == 1 and native.calls.count("bind") == 1
        # An owner head/resource loss is not converted to a fresh registration.
        monkeypatch.setattr(owner, "capture_archive_skills", lambda *_: [])
        assert install()["status"] == "not_ready"
        assert len(calls) == 3


def test_stage_loss_offers_confirmed_continuation_without_recopy_or_register_replay(native, graph, monkeypatch):
    nav, files = _bundle(("panel-guide",), page_ids=("gallery",))
    native.source.write_bytes(codec.encode(nav, files))
    calls = []
    with native.open() as (host, _, install):
        _sequence_transport(host, graph, monkeypatch, calls, lose={"bound_stage"})
        stopped = install()
        assert stopped["reason"] == "skill_not_staged" and calls == ["bound_stage"]
        [original] = host._catalog.state.projects.values()
        [key] = host._catalog.state.mutations
        assert host._catalog.state.mutations[key].response["register_dispatched"] is False
        assert not original.project_plugin.archive_skills
        with pytest.raises(FrameworkError, match="management_denied"):
            capture_archive_pages(host, host._native_actor, original)

    with native.open(epoch="return") as (host, _, install):
        _sequence_transport(host, graph, monkeypatch, calls, epoch="return", lose={"bound_register"})
        desktop = host._project_archive.native
        def cancel(action, **payload):
            if action == "confirm":
                assert "继续导入" in payload["message"]
                return {"approved": False}
            return desktop(action, **payload)
        monkeypatch.setattr(host._project_archive, "native", cancel)
        assert install() == {"status": "cancelled"} and calls == ["bound_stage"]
        monkeypatch.setattr(host._project_archive, "native", desktop)
        assert install()["status"] == "unknown"
        assert "register_dispatched" not in host._catalog.state.mutations[key].response
        done = install()
        assert done["status"] == "already_imported" and done["project_id"] == original.project_id
        assert calls == ["bound_stage", "bound_stage", "bound_register", "bound_receipt"]
        assert native.calls.count("bind") == 1 and len(host._catalog.state.projects) == 1
        [project] = host._catalog.state.projects.values()
        assert project.project_plugin.archive_skills[0].origin_ref == key
        assert capture_archive_pages(host, host._native_actor, project)[0] == nav["pages"]
        assert list(native.bound.iterdir()) == [native.bound / "original.txt"]


def test_stage_continuation_refuses_changed_material_instead_of_replacing_it(native, graph, monkeypatch):
    from core.conversation_framework.project_bound_skills import _path
    nav, files = _bundle(("panel-guide",))
    native.source.write_bytes(codec.encode(nav, files))
    calls = []
    with native.open() as (host, _, install):
        _sequence_transport(host, graph, monkeypatch, calls, lose={"bound_stage"})
        result = install()
        [key] = host._catalog.state.mutations
        path = _path(host, result["plugin_id"], key, "skill-1")
        path.write_bytes(b"changed")
        assert install()["reason"] == "original_material_changed"
        assert path.read_bytes() == b"changed" and calls == ["bound_stage"]


def test_archive_owner_decline_cannot_activate_pages_or_be_replayed(native, monkeypatch):
    from core.conversation_framework import project_bound_skills as owner

    nav, files = _bundle(("panel-guide",), page_ids=("gallery",))
    native.source.write_bytes(codec.encode(nav, files))
    issued = []

    def decline(*args, **kwargs):
        issued.append(True)
        raise FrameworkError("project_plugin_archive_skill_not_applied")

    monkeypatch.setattr(owner, "install_archive_skills", decline)
    with native.open() as (host, _, install):
        result = install()
        assert result["status"] == "not_ready" and result["reason"] == "skill_not_applied"
        assert install() == result and issued == [True]
        [project] = host._catalog.state.projects.values()
        assert not project.project_plugin.archive_skills
        with pytest.raises(FrameworkError, match="management_denied"):
            capture_archive_pages(host, host._native_actor, project)


def test_multi_skill_archive_roundtrip_with_real_original_sequence_owner(native, graph, monkeypatch):
    from core.beichen_hub.capabilities.tool_package_contracts import ToolBindingKind
    from core.beichen_hub.sequence_protocol.project_bound_skills import PACKET, ProjectBoundSkills
    from core.beichen_hub.sequence_protocol.resources_access import SequenceResourcesAccess
    from core.beichen_hub.sequence_protocol.standard_skill_package import read_owned_standard_skill

    nav, files = _bundle(("panel-guide", "caption-guide"), page_ids=("gallery",))
    native.source.write_bytes(codec.encode(nav, files))
    accesses, sequence_calls = [], []

    with native.open() as (host, call, install):
        access = SequenceResourcesAccess(graph.state, graph.tools, graph.protocols, graph.registry)
        sequence = ProjectBoundSkills(graph.tools, lambda: access, host.root, "local")

        def transport(action, payload, *, timeout=30):
            assert action == "project.archive.bound_skills"
            sequence_calls.append(payload["action"])
            packet = dict(payload, owner_person_id="local", subject_id="person", workspace_id="space",
                          identity_epoch="initial", worker_generation=1)
            if payload["action"] == "bound_register":
                packet["commit_deadline_unix_ms"] = time_ns() // 1_000_000 + 3000
            reply = sequence.dispatch(PACKET.validate_python(packet), nullcontext)
            accesses.append(reply)
            return reply

        monkeypatch.setattr(host, "_native_request", transport)
        # Isolated owner's existing Settings state, no model or script invocation.
        host._catalog.commit(project_skill_limit=2, project_skill_limit_revision=1)
        result = install()
        assert result["status"] == "imported", (result, sequence_calls, accesses)
        assert (result["registered_skill_count"], result["bound_skill_count"], result["page_count"]) == (2, 2, 1)
        project = host._catalog.state.projects[result["project_id"]]
        binding = project.project_plugin
        assert binding.state == "active" and binding.directory_access == {} and binding.skill_access_revision is None
        assert [item.name for item in binding.archive_skills] == ["panel-guide", "caption-guide"]
        for item in binding.archive_skills:
            head = graph.tools.read_current_owned_head(item.registration.skill.package_id, ToolBindingKind.SKILL)
            assert head.registration_id == item.registration.registration_id
            skill = read_owned_standard_skill(head.definition, head.materials)
            assert skill.resource("references/layout.md") == b"First arrange panels, then add captions.\n"
        assert capture_archive_pages(host, host._native_actor, project)[0] == nav["pages"]
        assert install() == {**result, "status": "already_imported"}
        export = call("archive.preview_export", {"project_id": project.project_id, "expected_revision": project.revision})
        choice = {"preview_ref": export["preview_ref"], "include_chats": False, "include_folders": False}
        assert call("archive.export", choice) == {"status": "saved"}
        assert codec.decode(native.output.read_bytes(), validate) == (nav, files)
        assert sequence_calls.count("bound_register") == 1 and sequence_calls.count("bound_stage") == 1
