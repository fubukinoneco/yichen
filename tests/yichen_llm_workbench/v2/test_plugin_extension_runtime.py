from __future__ import annotations

from dataclasses import replace
from hashlib import sha256
import json
from uuid import uuid4

import pytest

from core.conversation_framework import FrameworkActor, FrameworkError
from core.conversation_framework.plugins import PluginConversationPort
from core.yichen_llm_workbench.v2.contracts import canonical_json_bytes
from core.yichen_llm_workbench.v2.plugins.interactive_data import PageDataScope
from core.yichen_llm_workbench.v2.plugins.lifecycle import project_material, projection_is_current, split_material
from core.yichen_llm_workbench.v2.plugins.manifest import MANIFEST_NAME, PluginPackageError, load_package
from core.yichen_llm_workbench.v2.prompting import AgentRole

from .test_interactive_plugin_pages import (
    PLUGIN_ID, create, definition, enable, install, local, open_page, page_scope,
)


EXTENSION_ID = "fixture.extension"


def declaration(page_id, *, slot="workbench_plugin", features=(), dependencies=(), presentation=None):
    return {"page_id": page_id, "display_name": page_id.title(), "slot": slot,
            "required_features": list(features), "dependency_ids": list(dependencies),
            "presentation": {"kind": "declarative", "asset": page_id + ".json"}
                if presentation is None else presentation}


def write_extension(source, *, plugin_id=EXTENSION_ID, version="1", pages=None, dependencies=(),
                    materials=False, requested_features=(), compatible=(), data_version=1):
    source.mkdir(exist_ok=True)
    pages = (declaration("settings", slot="plugin_settings"), declaration("workspace")) if pages is None else tuple(pages)
    assets = {page["presentation"]["asset"]: json.dumps(definition()).encode("utf-8")
              for page in pages if page["presentation"]["kind"] == "declarative"}
    manifest = {"schema_id": "yichen.llm_workbench.plugin.v1", "plugin_id": plugin_id,
                "version": version, "display_name": plugin_id, "extension_api_version": 1,
                "data_schema_version": data_version, "compatible_host_versions": list(compatible),
                "requested_features": list(requested_features), "dependencies": list(dependencies),
                "pages": list(pages)}
    if materials:
        assets.update({"note.txt": (plugin_id + "-material").encode(),
                       "skill.md": (plugin_id + "-skill").encode()})
        manifest.update(skills=["skill.md"], prompt_contributions=[{
            "contribution_id": "context", "slot": "task_context", "material": "note.txt",
        }])
    manifest["files"] = list(assets)
    (source / MANIFEST_NAME).write_text(json.dumps(manifest), encoding="utf-8")
    for name, content in assets.items():
        (source / name).write_bytes(content)


def write_legacy_headless(source, plugin_id):
    source.mkdir(exist_ok=True)
    (source / MANIFEST_NAME).write_text(json.dumps({
        "schema_id": "yichen.llm_workbench.plugin.v1", "plugin_id": plugin_id, "version": "1",
        "display_name": plugin_id, "files": ["note.txt", "skill.md"], "skills": ["skill.md"],
        "prompt_contributions": [{"contribution_id": "context", "slot": "task_context", "material": "note.txt"}],
    }), encoding="utf-8")
    (source / "note.txt").write_text(plugin_id + "-material", encoding="utf-8")
    (source / "skill.md").write_text(plugin_id + "-skill", encoding="utf-8")


def listed(call):
    return {row["plugin_id"]: row for row in call("plugin.list")["plugins"]}


def pages(row):
    return {page["page_id"]: page for page in row["pages"]}


def open_declared(call, row, page_id):
    return call("plugin.interactive.open", **page_scope(row), page_id=page_id)


def selected_context(call, owner, plugin_ids):
    row = call("session.create", mutation_id=uuid4().hex, project_id=None, title="Plugin runtime") ["session"]
    scope = {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}
    call("plugin.selection.update", **scope, mutation_id=uuid4().hex, expected_revision=0, plugin_ids=list(plugin_ids))
    binding = owner.issue_binding(**scope)
    assert isinstance(owner._plugins, PluginConversationPort)
    return scope, binding, owner._issued[binding]


def test_two_declared_pages_use_real_handles_and_independent_preserved_data(local):
    call, owner, _, source = local
    write_extension(source)
    preview, installed = install(call)
    assert preview["plugin"]["has_page"] and preview["plugin"]["has_interactive_page"]
    assert set(pages(preview["plugin"])) == {"settings", "workspace"}
    assert "installation_id" not in installed["plugin"]
    enabled = enable(call, installed)
    row = enabled["plugin"]
    assert row["enabled"] and row["effective_state"] == "available"
    assert pages(row)["settings"]["slot"] == "plugin_settings"
    assert pages(row)["workspace"]["required_features"] == []
    with pytest.raises(FrameworkError, match="plugin_interactive_page_unavailable"):
        open_page(call, row)  # Omission still means legacy, never the first declaration.
    first = open_declared(call, row, "settings")
    second = open_declared(call, row, "workspace")
    assert first["page_id"] == "settings" and second["page_id"] == "workspace"
    left = create(call, first, {"name": "Left", "count": 1})
    right = create(call, second, {"name": "Right", "ready": False})
    assert left["page_id"] == "settings" and right["page_id"] == "workspace"
    with pytest.raises(FrameworkError, match="plugin_interactive_change_invalid"):
        call("plugin.interactive.update", instance_id=second["instance_id"], expected_revision=1,
             change={"kind": "replace", "record_id": left["records"][0]["record_id"], "values": {"name": "Stolen"}})
    with pytest.raises(FrameworkError, match="plugin_interactive_change_invalid"):
        call("plugin.interactive.update", instance_id=second["instance_id"], page_id="settings", expected_revision=1,
             change={"kind": "create", "collection_id": "stock", "values": {"name": "Forged page"}})
    with pytest.raises(FrameworkError, match="request_invalid"):
        call("plugin.interactive.session", instance_id=second["instance_id"], page_id="settings",
             project_id=uuid4().hex, conversation_id=uuid4().hex)
    path = owner._plugins._catalog.root / "page-data.json"
    before = path.read_bytes()
    with pytest.raises(FrameworkError, match="plugin_interactive_change_invalid"):
        create(call, first, {"name": "Bad", "unknown": "field"}, revision=1)
    assert path.read_bytes() == before
    stored = json.loads(before)["pages"]
    assert len(stored) == 2
    assert {item["scope"]["page_id"] for item in stored.values()} == {"settings", "workspace"}
    assert all(key == PageDataScope.model_validate(item["scope"]).key() for key, item in stored.items())
    disabled = enable(call, enabled, False)
    with pytest.raises(FrameworkError, match="plugin_interactive_instance_unavailable"):
        create(call, first, {"name": "Revoked"}, revision=1)
    assert call("plugin.interactive.close", instance_id=first["instance_id"])["closed"]
    enabled = enable(call, disabled)
    assert open_declared(call, enabled["plugin"], "settings")["records"] == left["records"]
    assert open_declared(call, enabled["plugin"], "workspace")["records"] == right["records"]


def test_original_six_field_legacy_key_file_records_and_response_shapes_are_retained(local):
    call, owner, actor, source = local
    _, installed = install(call)
    row = enable(call, installed)["plugin"]
    assert row["package_digest"] == load_package(source).digest
    entry = owner._plugins._catalog.state.entries[PLUGIN_ID]
    original = {"workspace_id": actor[0].workspace_id, "subject_id": actor[0].subject_id,
                "plugin_id": entry.plugin_id, "version": entry.version, "package_digest": entry.package_digest,
                "installation_id": entry.installation_id}
    key = sha256(canonical_json_bytes(original)).hexdigest()
    assert PageDataScope(**original).key() == key
    assert PageDataScope(**original, page_id="legacy").key() == key
    assert PageDataScope(**original).model_dump(mode="json") == original
    assert len({key, PageDataScope(**original, page_id="one").key(),
                PageDataScope(**original, page_id="two").key()}) == 3
    with pytest.raises(ValueError):
        PageDataScope(**original, page_id="../other")
    record = {"record_id": uuid4().hex, "collection_id": "stock", "values": {"name": "Historical", "count": 0}}
    path = owner._plugins._catalog.root / "page-data.json"
    path.write_bytes(canonical_json_bytes({"version": 1, "pages": {
        key: {"scope": original, "revision": 7, "records": [record]},
    }}))
    opened = open_page(call, row)
    assert set(opened) == {"plugin_id", "package_digest", "instance_id", "page", "revision", "records"}
    assert opened["revision"] == 7 and opened["records"] == [record]
    changed = create(call, opened, {"name": "Appended"}, revision=7)
    assert set(changed) == {"instance_id", "revision", "records"}
    kept = json.loads(path.read_bytes())["pages"]
    assert set(kept) == {key} and kept[key]["scope"] == original
    assert kept[key]["records"][0] == record and kept[key]["revision"] == 8
    assert call("plugin.interactive.close", instance_id=opened["instance_id"]) == {
        "instance_id": opened["instance_id"], "closed": True,
    }


def test_live_feature_requirements_are_not_grants_and_revoked_actor_can_close(local):
    call, owner, actor, source = local
    admin = actor[0]
    write_extension(source, requested_features=("fixture.package",), pages=(
        declaration("private", features=("fixture.edit",)), declaration("public"),
    ))
    _, installed = install(call)
    row = enable(call, installed)["plugin"]
    # The existing owner permits core_admin to bypass feature requirements only.
    admin_page = open_declared(call, row, "private")
    create(call, admin_page, {"name": "Admin data"})
    session = call("session.create", mutation_id=uuid4().hex, project_id=None, title="Selected")["session"]
    scope = {"project_id": session["project_id"], "conversation_id": session["session"]["conversation_id"]}
    call("plugin.selection.update", **scope, mutation_id=uuid4().hex, expected_revision=0, plugin_ids=[EXTENSION_ID])
    member = FrameworkActor("member", admin.workspace_id, features=frozenset({
        "plugin.read", "plugin.use", "session.read", "session.send", "fixture.package", "fixture.edit",
    }))
    owner.set_grant(**scope, subject_id=member.subject_id, expected_revision=session["revision"],
                    rights=frozenset({"read", "send"}), registered_actor=member)
    actor[0] = member
    opened = open_declared(call, row, "private")
    assert opened["records"] == []
    assert call("plugin.interactive.session", instance_id=opened["instance_id"], **scope)["title"] == "Selected"
    actor[0] = replace(member, permission_revision=1, features=member.features - {"fixture.edit"})
    projection = listed(call)[EXTENSION_ID]
    assert projection["enabled"] and pages(projection)["public"]["effective_state"] == "available"
    assert pages(projection)["private"]["required_features"] == ["fixture.edit"]
    assert pages(projection)["private"]["effective_reason"] == "plugin_access_denied"
    with pytest.raises(FrameworkError, match="plugin_access_denied"):
        open_declared(call, row, "private")
    for operation, payload in (
        ("plugin.interactive.update", {"expected_revision": 0,
            "change": {"kind": "create", "collection_id": "stock", "values": {"name": "Stale"}}}),
        ("plugin.interactive.session", scope),
    ):
        with pytest.raises(FrameworkError, match="plugin_interactive_instance_unavailable"):
            call(operation, instance_id=opened["instance_id"], **payload)
    assert call("plugin.interactive.close", instance_id=opened["instance_id"])["closed"]
    assert opened["instance_id"] not in owner._plugins._pages._instances
    actor[0] = replace(actor[0], permission_revision=2, features=actor[0].features - {"fixture.package"})
    projection = listed(call)[EXTENSION_ID]
    assert projection["requested_features"] == ["fixture.package"]
    assert projection["effective_state"] == "blocked"
    assert all(page["effective_reason"] == "plugin_access_denied" for page in projection["pages"])
    with pytest.raises(FrameworkError, match="plugin_access_denied"):
        open_declared(call, row, "public")


@pytest.mark.parametrize("linked", [True, False])
def test_live_plugin_dependency_revocation_blocks_only_its_consumers(local, linked):
    call, owner, _, source = local
    dependency_id = "fixture.dependency"
    write_extension(source, plugin_id=dependency_id, pages=(), materials=True)
    _, installed = install(call)
    enable(call, installed)
    dependency = {"dependency_id": "service", "kind": "plugin", "ref_id": dependency_id, "version": "1"}
    write_extension(source, materials=True, dependencies=(dependency,), pages=(
        declaration("settings", dependencies=("service",) if linked else ()), declaration("workspace"),
    ))
    _, installed = install(call)
    enabled = enable(call, installed)
    row = enabled["plugin"]
    opened = open_declared(call, row, "settings")
    independent = open_declared(call, row, "workspace")
    scope, binding, context = selected_context(call, owner, [EXTENSION_ID])
    port = owner._plugins
    material = port.turn_material(context, AgentRole("general"))
    assert EXTENSION_ID + "-material" in material.user_data
    skill_ref = material.skill_refs[0]
    assert port.read_skill(context, skill_ref, 0)["text"] == EXTENSION_ID + "-skill"
    assert call("plugin.interactive.session", instance_id=opened["instance_id"], **scope)["title"] == "Plugin runtime"
    disabled = call("plugin.enable", mutation_id=uuid4().hex, expected_revision=enabled["revision"],
         plugin_id=dependency_id, enabled=False)
    projection = listed(call)[EXTENSION_ID]
    assert projection["enabled"]
    assert pages(projection)["settings"]["effective_reason"] == "plugin_dependency_not_enabled"
    with pytest.raises(FrameworkError, match="plugin_dependency_not_enabled"):
        open_declared(call, row, "settings")
    with pytest.raises(FrameworkError, match="plugin_dependency_not_enabled"):
        create(call, opened, {"name": "After revocation"})
    with pytest.raises(FrameworkError, match="plugin_dependency_not_enabled"):
        call("plugin.interactive.session", instance_id=opened["instance_id"], **scope)
    current = port.turn_material(context, AgentRole("general"))
    if linked:
        assert projection["effective_state"] == "available"
        assert pages(projection)["workspace"]["effective_state"] == "available"
        assert create(call, independent, {"name": "Independent"})["revision"] == 1
        assert current == material and port.has_skill(context, skill_ref)
    else:
        assert projection["effective_state"] == "blocked"
        assert pages(projection)["workspace"]["effective_reason"] == "plugin_dependency_not_enabled"
        with pytest.raises(FrameworkError, match="plugin_dependency_not_enabled"):
            create(call, independent, {"name": "Blocked package"})
        assert port._active_packages(context) == ()
        assert current.user_data is None and current.skill_refs == ()
        assert not port.has_skill(context, skill_ref)
        with pytest.raises(FrameworkError, match="plugin_skill_unavailable"):
            port.read_skill(context, skill_ref, 0)
    enable(call, disabled)
    with pytest.raises(FrameworkError, match="plugin_interactive_instance_unavailable"):
        create(call, opened, {"name": "Old handle cannot revive"})
    assert open_declared(call, row, "settings")["revision"] == 0
    if linked:
        assert create(call, independent, {"name": "Independent still current"}, revision=1)["revision"] == 2
        assert port.has_skill(context, skill_ref)
    else:
        assert not port.has_skill(context, skill_ref)
        assert port.turn_material(context, AgentRole("general")).skill_refs != material.skill_refs
    assert binding is not None  # Keep the actual issued binding alive for its context.


def test_component_reference_is_installable_but_never_claimed_executable(local):
    call, owner, _, source = local
    write_extension(source, pages=(declaration("component", dependencies=("component",), presentation={
        "kind": "component", "component_id": "fixture.component", "surface_id": "main",
    }),), dependencies=({"dependency_id": "component", "kind": "component", "ref_id": "fixture.component"},))
    preview, installed = install(call)
    assert pages(preview["plugin"])["component"]["presentation_kind"] == "component"
    enabled = enable(call, installed)
    row = enabled["plugin"]
    assert row["enabled"] and row["effective_state"] == "blocked"
    assert not row["has_page"] and not row["has_interactive_page"]
    entry = owner._plugins._catalog.state.entries[EXTENSION_ID]
    assert entry.installation_id is not None and entry.has_component_projection and not entry.supports_local_enable
    assert pages(row)["component"]["effective_reason"] == "plugin_component_adapter_unavailable"
    with pytest.raises(FrameworkError, match="plugin_component_adapter_unavailable"):
        open_declared(call, row, "component")
    _, binding, context = selected_context(call, owner, [EXTENSION_ID])
    assert owner._plugins._active_packages(context) == ()
    assert owner._plugins.turn_material(context, AgentRole("general")).user_data is None
    assert not owner._plugins._pages._instances
    assert not (owner._plugins._catalog.root / "page-data.json").exists()
    assert binding is not None


def test_component_mapping_uses_actual_installation_and_freezes_task_scope(local):
    call, owner, actors, source = local
    component = "yichen.inspiration_generator"
    surface = component + ".surface.main"
    projection = "a" * 48
    instance = "instance-" + "b" * 32
    write_extension(source, materials=True, dependencies=({"dependency_id": "component", "kind": "component",
        "ref_id": component, "version": "0.1.9"},), pages=(declaration("component", dependencies=("component",),
        presentation={"kind": "component", "component_id": component, "surface_id": surface}),))
    path = source / MANIFEST_NAME
    manifest = json.loads(path.read_text(encoding="utf-8"))
    manifest["prompt_contributions"][0]["mode"] = "task"
    manifest["lifecycle"] = [{"hook_id": "restrict", "phase": "before_tool", "action": "deny", "descriptor_ref": "tool:canonical"}]
    path.write_text(json.dumps(manifest), encoding="utf-8")
    _, installed = install(call)
    calls = []
    observation = {"version": "0.1.9", "surfaces": [surface], "available": True, "generation": 2}

    def component_request(operation, payload):
        calls.append((operation, payload))
        if operation == "catalog":
            return {"components": {component: observation}}
        if operation == "open":
            return {"projection_id": projection}
        if operation == "check":
            if payload["mapping"] != binding:
                raise FrameworkError("plugin_revision_conflict")
            return {"current": True, "admission_proof": "c" * 48}
        return {"closed": True}

    port = owner._plugins
    def req():
        return port.native_requirements(None, lambda: (1, 1, 1, {}), component_request)

    with req():
        enabled = enable(call, installed)
        row = enabled["plugin"]
        assert pages(row)["component"]["effective_state"] == "available"
        assert pages(row)["component"]["component_id"] == component
        assert call("plugin.component.open", **page_scope(row), page_id="component", component_instance_id=instance) == {"projection_id": projection}
        binding = calls[-1][1]
        actual = port._catalog.state.entries[EXTENSION_ID]
        assert binding["installation_id"] == actual.installation_id and binding["component_id"] == component
        assert binding["requested_instance"] == instance and binding["activation_id"] == actual.activation_id
        link = {**binding, "instance_id": instance, "projection_id": projection}
        snapshot = port.task_plugin_snapshot(actors[0], link)
        assert snapshot is not None and EXTENSION_ID + "-material" in project_material(snapshot, snapshot).user_data
        assert call("plugin.component.check", **page_scope(row), page_id="component", component_instance_id=instance,
                    projection_id=projection, issue_proof=True)["current"] is True
        with pytest.raises(FrameworkError, match="request_invalid"):
            call("plugin.component.open", **page_scope(row), page_id="component", component_id="forged")

    observation["generation"] = 4
    with req():
        current = port.task_plugin_snapshot(actors[0], link)
        assert current is None and project_material(snapshot, current).user_data is None
        with pytest.raises(FrameworkError, match="plugin_revision_conflict"):
            call("plugin.component.check", **page_scope(row), page_id="component", component_instance_id=instance,
                 projection_id=projection, issue_proof=True)
    with req():
        disabled = enable(call, enabled, False)
        assert call("plugin.component.close", projection_id=projection) == {"closed": True}
    with req():
        enable(call, disabled)
        assert port.task_plugin_snapshot(actors[0], link) is None


@pytest.mark.parametrize("requirements,reason", [
    ({"compatible": ("0.1.9",)}, "plugin_compatibility_unverified"),
    ({"data_version": 2}, "plugin_data_schema_unsupported"),
])
def test_unverified_compatibility_and_unmigrated_data_fail_closed_even_for_admin(local, requirements, reason):
    call, owner, _, source = local
    write_extension(source, materials=True, **requirements)
    _, installed = install(call)
    row = enable(call, installed)["plugin"]
    assert row["enabled"] and row["effective_state"] == "blocked" and row["effective_reason"] == reason
    projection = listed(call)[EXTENSION_ID]
    assert all(page["effective_reason"] == reason for page in projection["pages"])
    with pytest.raises(FrameworkError, match=reason):
        open_declared(call, row, "settings")
    with pytest.raises(FrameworkError, match="request_invalid"):
        call("plugin.interactive.open", **page_scope(row), page_id="settings", trusted_host_version="0.1.9")
    _, binding, context = selected_context(call, owner, [EXTENSION_ID])
    assert owner._plugins._active_packages(context) == ()
    assert owner._plugins.turn_material(context, AgentRole("general")).skill_refs == ()
    assert not (owner._plugins._catalog.root / "page-data.json").exists()
    assert binding is not None


@pytest.mark.parametrize("kind", ["component", "channel", "tool_group", "mcp", "skill"])
@pytest.mark.parametrize("linked", [True, False])
def test_missing_domain_dependency_adapters_remain_inert_and_scoped(local, kind, linked):
    call, owner, _, source = local
    dependency = {"dependency_id": "owner", "kind": kind, "ref_id": "fixture.owner", "version": "1"}
    write_extension(source, materials=True, dependencies=(dependency,), pages=(
        declaration("settings", dependencies=("owner",) if linked else ()), declaration("workspace"),
    ))
    _, installed = install(call)
    row = enable(call, installed)["plugin"]
    reason = "plugin_dependency_" + kind + "_owner_unavailable"
    assert row["dependencies"] == [dependency]
    assert pages(row)["settings"]["effective_reason"] == reason
    with pytest.raises(FrameworkError, match=reason):
        open_declared(call, row, "settings")
    if linked:
        assert row["effective_state"] == "available"
        assert open_declared(call, row, "workspace")["revision"] == 0
    else:
        assert row["effective_state"] == "blocked"
        assert pages(row)["workspace"]["effective_reason"] == reason
    assert owner._plugins.mcp is None


def test_exact_plugin_dependency_version_and_cycle_detection_use_the_catalog(local):
    call, _, _, source = local
    write_extension(source, plugin_id="fixture.target", pages=(), materials=True)
    _, installed = install(call)
    enable(call, installed)
    write_extension(source, dependencies=({"dependency_id": "target", "kind": "plugin",
        "ref_id": "fixture.target", "version": "2"},), pages=(declaration("settings", dependencies=("target",)),))
    _, installed = install(call)
    row = enable(call, installed)["plugin"]
    assert pages(row)["settings"]["effective_reason"] == "plugin_dependency_version_mismatch"
    with pytest.raises(FrameworkError, match="plugin_dependency_version_mismatch"):
        open_declared(call, row, "settings")
    for plugin_id, target in (("fixture.cycle_a", "fixture.cycle_b"), ("fixture.cycle_b", "fixture.cycle_a")):
        write_extension(source, plugin_id=plugin_id, dependencies=({"dependency_id": "other", "kind": "plugin",
            "ref_id": target, "version": "1"},), pages=(declaration("settings", dependencies=("other",)),))
        _, installed = install(call)
        enable(call, installed)
    inventory = listed(call)
    for plugin_id in ("fixture.cycle_a", "fixture.cycle_b"):
        assert inventory[plugin_id]["effective_reason"] == "plugin_dependency_cycle"
        with pytest.raises(FrameworkError, match="plugin_dependency_cycle"):
            open_declared(call, inventory[plugin_id], "settings")
    assert call("session.create", mutation_id=uuid4().hex, project_id=None, title="Official path")["session"]["title"] == "Official path"


def test_protected_slots_are_rejected_or_hidden_and_features_do_not_grant_core_admin(local):
    call, _, actor, source = local
    write_extension(source, pages=(declaration("protected", slot="identity"),))
    with pytest.raises(PluginPackageError, match="plugin_manifest_invalid"):
        load_package(source)
    with pytest.raises(FrameworkError, match="plugin_manifest_invalid"):
        call("plugin.import.preview", request_id=uuid4().hex)
    assert listed(call) == {}
    write_extension(source, dependencies=({"dependency_id": "channel", "kind": "channel", "ref_id": "fixture.channel"},),
        pages=(declaration("channel", slot="external_channel_control", features=("fixture.channel.manage",),
                           dependencies=("channel",)), declaration("workspace")))
    _, installed = install(call)
    row = enable(call, installed)["plugin"]
    assert pages(row)["channel"]["effective_reason"] == "plugin_dependency_channel_owner_unavailable"
    with pytest.raises(FrameworkError, match="plugin_dependency_channel_owner_unavailable"):
        open_declared(call, row, "channel")
    actor[0] = FrameworkActor("member", actor[0].workspace_id,
        features=frozenset({"plugin.read", "plugin.use", "fixture.channel.manage"}))
    assert set(pages(listed(call)[EXTENSION_ID])) == {"workspace"}
    with pytest.raises(FrameworkError, match="plugin_access_denied"):
        open_declared(call, row, "channel")
    assert open_declared(call, row, "workspace")["revision"] == 0


def test_channel_page_rechecks_native_catalog_and_preserves_independent_page(local):
    call, owner, _, source = local
    write_extension(source, compatible=("0.2.0",),
        dependencies=({"dependency_id": "channel", "kind": "channel", "ref_id": "napcat.qq.main",
                       "version": "0.1.0"},),
        pages=(declaration("channel", slot="external_channel_control", dependencies=("channel",)),
               declaration("settings", slot="plugin_settings"), declaration("workspace")))
    _, installed = install(call)
    enabled = enable(call, installed)
    port = owner._plugins
    calls = []
    channels = {"napcat.qq.main": "0.1.0"}
    generation = 1

    def read():
        calls.append("catalog")
        return 3, 7, generation, dict(channels)

    assert listed(call)[EXTENSION_ID]["effective_reason"] == "plugin_compatibility_unverified"
    with port.native_requirements("0.2.0", read):
        row = listed(call)[EXTENSION_ID]
        assert all(page["effective_state"] == "available" for page in pages(row).values())
        assert calls == ["catalog"]
    with port.native_requirements("0.2.0", read):
        channel = open_declared(call, row, "channel")
        record = create(call, channel, {"name": "Channel setting"})
    with port.native_requirements("0.2.0", read):
        assert open_declared(call, row, "channel")["records"] == record["records"]
    generation = 2
    with port.native_requirements("0.2.0", read):
        with pytest.raises(FrameworkError, match="plugin_interactive_instance_unavailable"):
            create(call, channel, {"name": "Channel registration changed"}, revision=1)
        channel = open_declared(call, row, "channel")
    channels["napcat.qq.main"] = "0.2.0"
    with port.native_requirements("0.2.0", read):
        assert pages(listed(call)[EXTENSION_ID])["channel"]["effective_reason"] == "plugin_dependency_version_mismatch"
        with pytest.raises(FrameworkError, match="plugin_dependency_version_mismatch"):
            create(call, channel, {"name": "Stale"}, revision=1)
        assert open_declared(call, row, "workspace")["revision"] == 0
    disabled = enable(call, enabled, False)
    with port.native_requirements(None, read):
        with pytest.raises(FrameworkError, match="plugin_not_enabled"):
            open_declared(call, disabled["plugin"], "channel")


def test_frozen_material_cannot_adopt_new_package_or_revive_after_reenable(local):
    call, owner, _, source = local
    write_extension(source, materials=True)
    _, installed = install(call)
    enabled = enable(call, installed)
    scope, binding, _ = selected_context(call, owner, [EXTENSION_ID])
    original_pair, original = split_material(binding.read_plugin_material("general"))
    assert EXTENSION_ID + "-material" in original_pair[0]
    assert original is not None and original.sources[0].package_digest == enabled["plugin"]["package_digest"]
    write_extension(source, plugin_id="fixture.new", materials=True)
    _, installed = install(call)
    new_enabled = enable(call, installed)
    selected = call("plugin.selection.update", **scope, mutation_id=uuid4().hex, expected_revision=1,
                    plugin_ids=[EXTENSION_ID, "fixture.new"])
    _, additional = split_material(binding.read_plugin_material("general"))
    assert "fixture.new-material" not in project_material(original, additional).user_data
    disabled = call("plugin.enable", plugin_id=EXTENSION_ID, enabled=False,
                    expected_revision=new_enabled["revision"], mutation_id=uuid4().hex)
    call("plugin.enable", plugin_id=EXTENSION_ID, enabled=True,
         expected_revision=disabled["revision"], mutation_id=uuid4().hex)
    call("plugin.selection.update", **scope, mutation_id=uuid4().hex,
         expected_revision=selected["revision"] + 1, plugin_ids=[EXTENSION_ID, "fixture.new"])
    _, current = split_material(binding.read_plugin_material("general"))
    assert not projection_is_current(project_material(original, original), current)
    assert project_material(original, current).user_data is None


def test_one_damaged_extension_does_not_suppress_legacy_headless_material_or_core(local):
    call, owner, _, source = local
    write_extension(source, pages=(), materials=True)
    _, installed = install(call)
    damaged = enable(call, installed)["plugin"]
    legacy_id = "fixture.legacy_headless"
    write_legacy_headless(source, legacy_id)
    _, installed = install(call)
    legacy = enable(call, installed)["plugin"]
    assert not legacy["has_page"] and "effective_state" not in legacy
    _, binding, context = selected_context(call, owner, [EXTENSION_ID, legacy_id])
    catalog = owner._plugins._catalog
    catalog._object_path(damaged["package_digest"]).write_bytes(b"invalid package object")
    catalog._cache.clear()
    inventory = listed(call)
    assert inventory[EXTENSION_ID]["effective_reason"] == "plugin_object_unavailable"
    assert "effective_state" not in inventory[legacy_id]
    active = owner._plugins._active_packages(context)
    assert [package.manifest.plugin_id for package in active] == [legacy_id]
    material = owner._plugins.turn_material(context, AgentRole("general"))
    assert legacy_id + "-material" in material.user_data
    assert EXTENSION_ID + "-material" not in material.user_data
    assert len(material.skill_refs) == 1
    assert owner._plugins.read_skill(context, material.skill_refs[0], 0)["text"] == legacy_id + "-skill"
    assert call("session.create", mutation_id=uuid4().hex, project_id=None, title="Core survives")["session"]["title"] == "Core survives"
    assert binding is not None
