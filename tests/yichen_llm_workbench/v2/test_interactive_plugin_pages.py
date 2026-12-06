from __future__ import annotations

import json
from dataclasses import replace
from types import SimpleNamespace
from uuid import uuid4

import pytest

from core.conversation_framework import ConversationFramework, FrameworkActor, FrameworkError
from core.conversation_framework.native_host import NativeConversationHost
from core.conversation_framework.plugin_delivery import PLUGIN_REPOSITORY_COMMIT, PLUGIN_REPOSITORY_PREVIEW, PLUGIN_REPOSITORY_RECEIPT
from core.yichen_llm_workbench.v2.plugins import interactive_data
from core.yichen_llm_workbench.v2.plugins.manifest import MANIFEST_NAME, PluginPackageError, load_package


PREFIX = "conversation.framework."
PLUGIN_ID = "fixture.inventory"


def definition(*, allow_context=True):
    return {"schema_id": "yichen.llm_workbench.plugin-page.v1", "title": "Inventory", "allow_conversation_context": allow_context,
            "collections": [{"id": "stock", "title": "Stock", "item_label": "Item", "fields": [
                {"id": "name", "label": "Name", "kind": "text", "required": True},
                {"id": "count", "label": "Count", "kind": "number"},
                {"id": "ready", "label": "Ready", "kind": "checkbox"},
                {"id": "note", "label": "Note", "kind": "textarea"},
                {"id": "bin", "label": "Bin", "kind": "select", "options": [{"value": "west", "label": "West"}]},
            ]}]}


def write_package(source, *, plugin_id=PLUGIN_ID, version="1", static=False, page=None):
    source.mkdir(exist_ok=True)
    entry = "index.html" if static else "page.json"
    (source / MANIFEST_NAME).write_text(json.dumps({"schema_id": "yichen.llm_workbench.plugin.v1", "plugin_id": plugin_id,
        "version": version, "display_name": "Inventory", "files": [entry],
        "page" if static else "interactive_page": entry}), encoding="utf-8")
    content = "<p>Static legacy</p><script>not allowed</script>" if static else json.dumps(definition() if page is None else page)
    (source / entry).write_text(content, encoding="utf-8")


def install(call):
    preview = call("plugin.import.preview", request_id=uuid4().hex)
    installed = call("plugin.import.commit", mutation_id=uuid4().hex, preview_id=preview["preview_id"],
                     expected_revision=preview["revision"])
    return preview, installed


def enable(call, installed, value=True):
    return call("plugin.enable", plugin_id=installed["plugin"]["plugin_id"], expected_revision=installed["revision"],
                mutation_id=uuid4().hex, enabled=value)


def page_scope(row):
    return {"plugin_id": row["plugin_id"], "expected_digest": row["package_digest"]}


def open_page(call, row):
    return call("plugin.interactive.open", **page_scope(row))


def create(call, instance, values, *, revision=0):
    return call("plugin.interactive.update", instance_id=instance["instance_id"], expected_revision=revision,
                change={"kind": "create", "collection_id": "stock", "values": values})


@pytest.mark.parametrize("catalog_fault", ["invalid", "writer_held"])
def test_optional_catalog_cannot_block_default_native_host(tmp_path, catalog_fault):
    from core.yichen_llm_workbench.v2.plugins.catalog import PluginCatalog

    root = tmp_path / "conversation_plugins"
    root.mkdir()
    holder = None
    if catalog_fault == "invalid":
        (root / "catalog.json").write_bytes(b"not a catalog")
    else:
        holder = PluginCatalog(root)

    def call(owner, operation, **payload):
        wire = {"owner_person_id": "person", "subject_id": "subject", "workspace_id": "workspace",
                "identity_epoch": "epoch", "operation": operation, "payload": payload}
        with owner.invocation(wire) as request:
            return owner.dispatch(request.operation, request.payload)

    try:
        owner = NativeConversationHost(roots=SimpleNamespace(data_root=tmp_path), model_options=lambda: (),
                                      tool_options=lambda: (), gateway=None)
        try:
            row = call(owner, PREFIX + "session.create", mutation_id=uuid4().hex, project_id=None, title="Core still works")
            assert row["session"]["title"] == "Core still works"
            wire = {"owner_person_id": "person", "subject_id": "subject", "workspace_id": "workspace", "identity_epoch": "epoch",
                    "operation": "llm.interactive.model_options", "payload": {}}
            with owner.invocation(wire):
                session = row["session"]
                binding = owner.issue_binding(session["project_id"], session["session"]["conversation_id"])
                with pytest.raises(FrameworkError, match="plugin_catalog_unavailable"):
                    binding.read_plugin_material("general")
            for operation in (PREFIX + "plugin.list", PLUGIN_REPOSITORY_PREVIEW,
                              PLUGIN_REPOSITORY_COMMIT, PLUGIN_REPOSITORY_RECEIPT):
                with pytest.raises(FrameworkError, match="plugin_catalog_unavailable"):
                    call(owner, operation)
            with pytest.raises(FrameworkError, match="plugin_mcp_registry_unavailable"):
                call(owner, PREFIX + "plugin.mcp.list")
        finally:
            owner.close()
    finally:
        if holder is not None:
            holder.close()
    if catalog_fault == "invalid":
        assert (root / "catalog.json").read_bytes() == b"not a catalog"


def test_native_declarative_page_is_reviewed_and_bound_to_installation(tmp_path):
    source = tmp_path / "package"
    write_package(source)
    roots = SimpleNamespace(data_root=tmp_path / "private")

    class Gateway:
        def request(self, **request):
            assert request["payload"]["action"] == "plugin.select-directory"
            return {"path": str(source)}

    def open_owner():
        return NativeConversationHost(roots=roots, model_options=lambda: (), tool_options=lambda: (),
                                      gateway=Gateway(), enable_plugin_mcp=False)

    owner = open_owner()

    def call(operation, **payload):
        wire = {"owner_person_id": "native-person", "subject_id": "native-subject", "workspace_id": "workspace",
                "identity_epoch": "local-epoch", "operation": PREFIX + operation, "payload": payload}
        with owner.invocation(wire) as request:
            return owner.dispatch(request.operation, request.payload)

    try:
        preview = call("plugin.import.preview", request_id=uuid4().hex)
        assert preview["plugin"]["has_page"] and preview["plugin"]["has_interactive_page"]
        assert "installation_id" not in preview["plugin"] and not call("plugin.list")["plugins"]
        updated = definition()
        updated["title"] = "Changed after capture"
        write_package(source, page=updated)
        installed = call("plugin.import.commit", mutation_id=uuid4().hex, preview_id=preview["preview_id"],
                         expected_revision=preview["revision"])
        with pytest.raises(FrameworkError, match="plugin_not_enabled"):
            open_page(call, installed["plugin"])
        enabled = enable(call, installed)
        page = open_page(call, enabled["plugin"])
        assert page["page"]["title"] == "Inventory" and page["revision"] == 0 and page["records"] == []
        assert not (roots.data_root / "conversation_plugins" / "page-data.json").exists()
        with pytest.raises(FrameworkError, match="plugin_revision_conflict"):
            call("plugin.interactive.open", plugin_id=PLUGIN_ID, expected_digest="a" * 64)
        with pytest.raises(FrameworkError, match="actor_denied"):
            owner.dispatch(PREFIX + "plugin.interactive.update", {"instance_id": page["instance_id"],
                "expected_revision": 0, "change": {"kind": "create", "collection_id": "stock", "values": {"name": "Forged"}}})
        values = {"name": "Native item", "count": 1.5, "ready": False, "note": "A\nB", "bin": "west"}
        first = create(call, page, values)
        assert first["revision"] == 1 and first["records"][0]["values"] == values
        instance = {"instance_id": page["instance_id"]}
        assert call("plugin.interactive.close", **instance) == {**instance, "closed": True}
        assert call("plugin.interactive.close", **instance)["closed"]
        with pytest.raises(FrameworkError, match="plugin_interactive_instance_unavailable"):
            create(call, page, {"name": "Closed"}, revision=1)
        owner.close()
        owner = open_owner()
        page = open_page(call, enabled["plugin"])
        assert page["records"] == first["records"] and page["revision"] == 1
        record = page["records"][0]["record_id"]
        change = {"kind": "replace", "record_id": record, "values": {"name": "Replaced"}}
        changed = call("plugin.interactive.update", instance_id=page["instance_id"], expected_revision=1, change=change)
        assert changed["revision"] == 2 and changed["records"][0]["values"] == {"name": "Replaced"}
        with pytest.raises(FrameworkError, match="plugin_revision_conflict"):
            call("plugin.interactive.update", instance_id=page["instance_id"], expected_revision=1, change=change)
        disabled = enable(call, enabled, False)
        with pytest.raises(FrameworkError, match="plugin_not_enabled"):
            open_page(call, disabled["plugin"])
        enabled = enable(call, disabled)
        with pytest.raises(FrameworkError, match="plugin_interactive_instance_unavailable"):
            create(call, page, {"name": "Revoked"}, revision=2)
        page = open_page(call, enabled["plugin"])
        assert page["revision"] == 2 and page["records"] == changed["records"]
        call("plugin.remove", plugin_id=PLUGIN_ID, mutation_id=uuid4().hex, expected_revision=enabled["revision"],
             confirm_internal_only=True)
        with pytest.raises(FrameworkError, match="plugin_interactive_instance_unavailable"):
            create(call, page, {"name": "Uninstalled"}, revision=2)
        write_package(source)  # even the identical bytes get a new installation namespace
        _, installed = install(call)
        enabled = enable(call, installed)
        assert enabled["plugin"]["package_digest"] == page["package_digest"]
        new_page = open_page(call, enabled["plugin"])
        assert new_page["revision"] == 0 and new_page["records"] == []
        kept = json.loads((roots.data_root / "conversation_plugins" / "page-data.json").read_text(encoding="utf-8"))
        assert len(kept["pages"]) == 1 and next(iter(kept["pages"].values()))["records"] == changed["records"]
    finally:
        owner.close()


@pytest.fixture
def local(tmp_path):
    source = tmp_path / "package"
    write_package(source)
    admin = FrameworkActor("admin", "workspace", core_admin=True)
    actor = [admin]
    owner = ConversationFramework(tmp_path / "framework", resolve_actor=lambda: actor[0], model_options=lambda: (),
        tool_options=lambda: (), plugin_data_root=tmp_path / "plugins", select_plugin_directory=lambda: source)

    def call(operation, **payload):
        return owner.dispatch(PREFIX + operation, payload)

    try:
        yield call, owner, actor, source
    finally:
        owner.close()


def test_core_delete_settles_while_plugin_write_is_unknown_and_recovers_only_deleted_ids(tmp_path, monkeypatch):
    from core.yichen_llm_workbench.v2.plugins import catalog as plugin_catalog

    source = tmp_path / "package"
    write_package(source)
    admin = FrameworkActor("admin", "workspace", core_admin=True)
    actor = [admin]

    def reopen():
        return ConversationFramework(tmp_path / "framework", resolve_actor=lambda: actor[0], model_options=lambda: (),
            plugin_data_root=tmp_path / "plugins", select_plugin_directory=lambda: source)

    def call(operation, **payload):
        return owner.dispatch(PREFIX + operation, payload)

    def session(title):
        row = call("session.create", mutation_id=uuid4().hex, project_id=None, title=title)["session"]
        return {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}, row

    owner = reopen()
    try:
        _, installed = install(call)
        enabled = enable(call, installed)
        page = open_page(call, enabled["plugin"])
        create(call, page, {"name": "Keep installed data"})
        removed, row = session("Selected to be deleted")
        retained, _ = session("Selected to stay")
        ordinary, _ = session("No selection")
        for scope in (removed, retained):
            call("plugin.selection.update", **scope, mutation_id=uuid4().hex, expected_revision=0, plugin_ids=[PLUGIN_ID])
        catalog_path = tmp_path / "plugins" / "catalog.json"
        data_path = tmp_path / "plugins" / "page-data.json"
        data_before = data_path.read_bytes()
        install_before = json.loads(catalog_path.read_bytes())["entries"]
        real_write = plugin_catalog._atomic_write_bytes
        attempts = []

        def lose_ack(path, payload, *, stage):
            attempts.append(stage)
            real_write(path, payload, stage=stage)
            raise OSError("lost plugin mutation acknowledgement")

        with monkeypatch.context() as fault:
            fault.setattr(plugin_catalog, "_atomic_write_bytes", lose_ack)
            with pytest.raises(FrameworkError, match="plugin_result_unknown"):
                call("plugin.selection.update", **retained, mutation_id=uuid4().hex,
                     expected_revision=1, plugin_ids=[PLUGIN_ID])
            for scope in (removed, retained, ordinary):
                with pytest.raises(FrameworkError, match="plugin_catalog_unavailable"):
                    owner.issue_binding(**scope).read_plugin_material("general")
            actor[0] = FrameworkActor("ungranted", admin.workspace_id, features=frozenset({"session.read", "session.send"}))
            with pytest.raises(FrameworkError, match="session_denied"):
                owner.issue_binding(**ordinary)
            actor[0] = admin
            delete = {**removed, "mutation_id": uuid4().hex, "expected_revision": row["revision"],
                      "expected_owner_epoch": row["owner_epoch"]}
            result = call("session.delete", **delete)
            assert result["session"]["state"] == "closed" and call("session.delete", **delete) == result
            with pytest.raises(FrameworkError, match="session_denied"):
                owner.issue_binding(**removed)
        assert attempts == ["workbench.plugin.catalog"]
        assert set(json.loads(catalog_path.read_bytes())["selections"]) == {removed["conversation_id"], retained["conversation_id"]}
    finally:
        owner.close()

    owner = reopen()
    try:
        owner.recover_cleanup()
        durable = json.loads(catalog_path.read_bytes())
        assert durable["entries"] == install_before and data_path.read_bytes() == data_before
        assert set(durable["selections"]) == {retained["conversation_id"]}
        assert call("plugin.selection.read", **retained)["plugin_ids"] == [PLUGIN_ID]
        with pytest.raises(FrameworkError, match="session_denied"):
            call("plugin.selection.read", **removed)
        assert call("session.delete", **delete) == result
    finally:
        owner.close()


def test_explicit_session_selection_and_live_acl_do_not_expand_plugin_access(local):
    call, owner, actor, _ = local
    admin = actor[0]
    _, installed = install(call)
    row = enable(call, installed)["plugin"]
    instance = open_page(call, row)
    first = create(call, instance, {"name": "Admin-only"})
    project = call("project.create", mutation_id=uuid4().hex, title="Private project")
    session = call("session.create", mutation_id=uuid4().hex, project_id=project["project"]["project_id"], title="Selected conversation")["session"]
    another = call("session.create", mutation_id=uuid4().hex, project_id=session["project_id"], title="Not selected")["session"]
    scope = {"project_id": session["project_id"], "conversation_id": session["session"]["conversation_id"]}
    other = {**scope, "conversation_id": another["session"]["conversation_id"]}

    def context(ref, target=scope):
        return call("plugin.interactive.session", instance_id=ref["instance_id"], **target)

    with pytest.raises(FrameworkError, match="plugin_interactive_session_denied"):
        context(instance)
    call("plugin.selection.update", **scope, mutation_id=uuid4().hex, expected_revision=0, plugin_ids=[PLUGIN_ID])
    assert context(instance) == {"instance_id": instance["instance_id"], **scope,
                                 "title": "Selected conversation", "project_title": "Private project"}
    with pytest.raises(FrameworkError, match="plugin_interactive_session_denied"):
        context(instance, other)
    member = FrameworkActor("member", "workspace", features=frozenset({"plugin.read", "plugin.use", "project.read", "session.read"}))
    actor[0] = member
    member_instance = open_page(call, row)
    assert member_instance["revision"] == 0 and not member_instance["records"]
    with pytest.raises(FrameworkError, match="plugin_interactive_instance_unavailable"):
        create(call, instance, {"name": "Not admin"}, revision=1)
    call("plugin.interactive.close", instance_id=instance["instance_id"])
    with pytest.raises(FrameworkError, match="plugin_interactive_session_denied"):
        context(member_instance)
    actor[0] = admin
    assert context(instance)["title"] == session["title"]  # foreign close did not revoke
    owner.set_grant(**scope, subject_id=member.subject_id, expected_revision=session["revision"],
                    rights=frozenset({"read"}), registered_actor=member)
    actor[0] = member
    assert context(member_instance) == {"instance_id": member_instance["instance_id"], **scope,
                                       "title": "Selected conversation", "project_title": None}
    with pytest.raises(FrameworkError, match="plugin_interactive_change_invalid"):
        call("plugin.interactive.update", instance_id=member_instance["instance_id"], expected_revision=0,
             change={"kind": "remove", "record_id": first["records"][0]["record_id"]})
    actor[0] = replace(member, permission_revision=1)
    with pytest.raises(FrameworkError, match="plugin_interactive_instance_unavailable"):
        context(member_instance)
    actor[0] = replace(member, workspace_id="visitor")
    with pytest.raises(FrameworkError, match="plugin_workspace_denied"):
        open_page(call, row)
    actor[0] = admin
    owner.set_grant(**scope, subject_id=member.subject_id, expected_revision=session["revision"] + 1, rights=frozenset())
    actor[0] = member
    with pytest.raises(FrameworkError, match="plugin_interactive_session_denied"):
        context(member_instance)
    actor[0] = admin
    call("plugin.selection.update", **scope, mutation_id=uuid4().hex, expected_revision=1, plugin_ids=[])
    with pytest.raises(FrameworkError, match="plugin_interactive_session_denied"):
        context(instance)


def test_data_validation_capacity_and_unknown_write_do_not_replay(local, monkeypatch):
    call, _, _, source = local
    write_package(source, page=definition(allow_context=False))
    _, installed = install(call)
    row = enable(call, installed)["plugin"]
    page = open_page(call, row)
    assert page["page"]["allow_conversation_context"] is False
    session = call("session.create", mutation_id=uuid4().hex, project_id=None, title="Would be selected")["session"]
    scope = {"project_id": session["project_id"], "conversation_id": session["session"]["conversation_id"]}
    call("plugin.selection.update", **scope, mutation_id=uuid4().hex, expected_revision=0, plugin_ids=[PLUGIN_ID])
    with pytest.raises(FrameworkError, match="plugin_interactive_session_denied"):
        call("plugin.interactive.session", instance_id=page["instance_id"], **scope)
    for values in ({}, {"name": " "}, {"name": "\0"}, {"name": "Valid", "unknown": "x"},
                   {"name": "Valid", "count": True}, {"name": "Valid", "count": 2**53},
                   {"name": "Valid", "count": float("nan")}, {"name": "Valid", "bin": "other"},
                   {"name": "Valid", "ready": "false"}, {"name": "Valid", "note": "x" * 2049}):
        with pytest.raises(FrameworkError, match="plugin_interactive_change_invalid"):
            create(call, page, values)
    monkeypatch.setattr(interactive_data, "MAX_PAGE_RECORD_BYTES", 280)
    with pytest.raises(FrameworkError, match="plugin_interactive_data_capacity"):
        create(call, page, {"name": "Valid", "note": "x" * 300})
    original = interactive_data._atomic_write_bytes

    def lose_ack(*args, **kwargs):
        original(*args, **kwargs)
        raise OSError("lost acknowledgement")

    with monkeypatch.context() as fault:
        fault.setattr(interactive_data, "_atomic_write_bytes", lose_ack)
        with pytest.raises(FrameworkError, match="plugin_result_unknown"):
            create(call, page, {"name": "Exactly once"})
    with pytest.raises(FrameworkError, match="plugin_interactive_instance_unavailable"):
        create(call, page, {"name": "Exactly once"})
    reopened = open_page(call, row)
    assert reopened["revision"] == 1 and [record["values"] for record in reopened["records"]] == [{"name": "Exactly once"}]
    removed = call("plugin.interactive.update", instance_id=reopened["instance_id"], expected_revision=1,
                   change={"kind": "remove", "record_id": reopened["records"][0]["record_id"]})
    assert removed["revision"] == 2 and not removed["records"]


def test_bad_declarations_are_not_installed_and_legacy_static_page_is_still_inert(local):
    call, _, _, source = local
    data = definition()
    data["collections"][0]["fields"][0]["onchange"] = "must_not_execute()"
    write_package(source, page=data)
    with pytest.raises(PluginPackageError, match="plugin_interactive_page_invalid"):
        load_package(source)
    with pytest.raises(FrameworkError, match="plugin_interactive_page_invalid"):
        call("plugin.import.preview", request_id=uuid4().hex)
    assert call("plugin.list")["plugins"] == []
    data = definition()
    data["collections"][0]["fields"].append(data["collections"][0]["fields"][0])
    write_package(source, page=data)
    with pytest.raises(PluginPackageError, match="plugin_interactive_page_invalid"):
        load_package(source)
    write_package(source, static=True)
    _, installed = install(call)
    enabled = enable(call, installed)
    row = enabled["plugin"]
    assert row["has_page"] and not row["has_interactive_page"]
    content = call("plugin.page", **page_scope(row))["content"]
    assert "Static legacy" in content and "not allowed" not in content and "default-src 'none'" in content
    with pytest.raises(FrameworkError, match="plugin_interactive_page_unavailable"):
        open_page(call, row)
    enable(call, enabled, False)
    with pytest.raises(FrameworkError, match="plugin_not_enabled"):
        call("plugin.page", **page_scope(row))
