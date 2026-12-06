from __future__ import annotations

from dataclasses import replace
import hashlib
from io import BytesIO
import json
from zipfile import ZIP_DEFLATED, ZipFile

import pytest

from core.conversation_framework.contracts import FrameworkActor
from core.yichen_llm_workbench.v2.plugins import interactive_page
from core.yichen_llm_workbench.v2.plugins.manifest import (
    MANIFEST_NAME, MAX_FILES, MAX_FILE_BYTES, MAX_MANIFEST_BYTES, MAX_PACKAGE_BYTES,
    PluginPackageError, load_archive, load_package, package_from_files, parse_manifest,
)
from core.yichen_llm_workbench.v2.prompting.contributions import PromptContributionScope, PromptMode
from core.yichen_llm_workbench.v2.prompting.materials import AgentRole


OLD_MANIFEST = (
    b'{\n "schema_id":"yichen.llm_workbench.plugin.v1",'
    b'"plugin_id":"fixture.legacy","version":"1","display_name":"Legacy",'
    b'"files":["page.html","guide.md"],"page":"page.html",'
    b'"prompt_contributions":[{"contribution_id":"guide","slot":"task_context",'
    b'"material":"guide.md"}]\n}\n'
)


def encoded(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode("utf-8")


def manifest(**updates):
    return {
        "schema_id": "yichen.llm_workbench.plugin.v1", "plugin_id": "fixture.extension",
        "version": "1", "display_name": "Extension", "files": ["data.md"],
        "skills": ["data.md"], **updates,
    }


def extension(**updates):
    return manifest(**{"extension_api_version": 1, **updates})


def dep(dependency_id="component", kind="component", ref_id="fixture.component", **updates):
    return {"dependency_id": dependency_id, "kind": kind, "ref_id": ref_id, **updates}


def declarative(page_id="settings", asset="page.json", slot="plugin_settings", **updates):
    return {"page_id": page_id, "display_name": "Settings", "slot": slot,
            "presentation": {"kind": "declarative", "asset": asset}, **updates}


def component(**updates):
    return {"page_id": "panel", "display_name": "Panel", "slot": "workbench_plugin",
            "dependency_ids": ["component"], "presentation": {"kind": "component",
                "component_id": "fixture.component", "surface_id": "panel"}, **updates}


def component_manifest(**updates):
    return extension(**{"files": [], "skills": [], "dependencies": [dep()],
                        "pages": [component()], **updates})


def definition(title="Page"):
    return {"schema_id": "yichen.llm_workbench.plugin-page.v1", "title": title,
            "collections": [{"id": "items", "title": "Items", "item_label": "Item",
                "fields": [{"id": "name", "label": "Name", "kind": "text"}]}]}


def packed(contents):
    stream = BytesIO()
    with ZipFile(stream, "w", compression=ZIP_DEFLATED) as archive:
        for name, content in contents.items():
            archive.writestr(name, content)
    return stream.getvalue()


def all_sources(contents, root):
    root.mkdir()
    for name, content in contents.items():
        target = root.joinpath(*name.split("/"))
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(content)
    return (package_from_files(contents), load_package(root), load_archive(packed(contents)))


def test_old_static_package_golden_manual_digest_preserves_original_bytes_and_source(tmp_path):
    contents = {MANIFEST_NAME: OLD_MANIFEST, "page.html": b"<p>old</p>", "guide.md": b"Guide"}
    # Independent, explicitly framed golden input; no manifest model serialization.
    frame = (
        b"\x00\x00\x00\x08guide.md" + b"\x00\x00\x00\x00\x00\x00\x00\x05Guide"
        + b"\x00\x00\x00\x09page.html" + b"\x00\x00\x00\x00\x00\x00\x00\x0a<p>old</p>"
        + b"\x00\x00\x00\x12yichen-plugin.json"
        + len(OLD_MANIFEST).to_bytes(8, "big") + OLD_MANIFEST
    )
    expected = hashlib.sha256(frame).hexdigest()
    for package in all_sources(contents, tmp_path / "legacy"):
        assert package.digest == expected
        assert dict(package.files) == contents
        assert package.files[MANIFEST_NAME] == OLD_MANIFEST
        assert package.manifest.extension_api_version is None
        assert package.manifest.data_schema_version == 1
        assert package.manifest.pages == ()
        assert package.interactive_page is None
        assert package.page_definitions == {}
        scope = PromptContributionScope(PromptMode.CONVERSATION, AgentRole.GENERAL)
        assert package.contributions().project(scope).model_data()[0]["package_digest"] == expected


def test_old_single_interactive_page_retains_legacy_attribute_and_reserved_definition():
    raw = encoded(definition("Legacy"))
    value = manifest(files=["page.json"], skills=[], interactive_page="page.json")
    package = package_from_files({MANIFEST_NAME: encoded(value), "page.json": raw})
    assert package.interactive_page == interactive_page.parse_interactive_page(raw)
    assert package.page_definitions == {"legacy": package.interactive_page}
    assert package.page_definitions["legacy"] is package.interactive_page
    assert package.manifest.pages == ()
    assert package.files["page.json"] == raw


def test_multiple_pages_delegate_every_declarative_asset_to_existing_parser(monkeypatch):
    assets = {"settings.json": encoded(definition("Settings")),
              "channel.json": encoded(definition("Channel")),
              "workbench.data": encoded(definition("Workbench"))}
    value = extension(files=list(assets), skills=[], requested_features=["fixture.manage"],
        dependencies=[dep(), dep("channel", "channel", "fixture.channel")], pages=[
            declarative(asset="settings.json"),
            declarative("channel_control", "channel.json", "external_channel_control",
                        dependency_ids=["channel"], required_features=["fixture.manage"]),
            declarative("activity", "workbench.data", "workbench_plugin"), component(),
        ])
    calls = []
    real_parser = interactive_page.parse_interactive_page

    def capture(raw):
        calls.append(raw)
        return real_parser(raw)

    monkeypatch.setattr(interactive_page, "parse_interactive_page", capture)
    contents = {MANIFEST_NAME: encoded(value), **assets}
    package = package_from_files(contents)
    assert calls == list(assets.values())
    assert package.interactive_page is None
    assert set(package.page_definitions) == {"settings", "channel_control", "activity"}
    assert package.page_definitions["activity"].title == "Workbench"
    assert dict(package.files) == contents
    with pytest.raises(TypeError):
        package.page_definitions["other"] = package.page_definitions["settings"]
    with pytest.raises(ValueError):
        package.page_definitions["settings"].title = "Changed"
    mutable = dict(package.page_definitions)
    replaced = replace(package, page_definitions=mutable)
    mutable.clear()
    assert len(replaced.page_definitions) == 3


def test_reference_only_component_page_needs_no_asset_or_fabricated_definition(tmp_path):
    contents = {MANIFEST_NAME: encoded(component_manifest())}
    packages = all_sources(contents, tmp_path / "reference")
    assert len({package.digest for package in packages}) == 1
    for package in packages:
        assert package.manifest.files == ()
        assert dict(package.files) == contents
        assert package.interactive_page is None
        assert package.page_definitions == {}
        assert package.manifest.pages[0].presentation.component_id == "fixture.component"


@pytest.mark.parametrize("field,declarations,content", [
    ("skills", ["data.md"], b"Skill material"),
    ("tool_packages", ["data.md"], b'{"handler":"not_imported"}'),
    ("mcp_configs", ["data.md"], b'{"command":"not_started"}'),
    ("prompt_contributions", [{"contribution_id": "guide", "slot": "task_context",
                                "material": "data.md"}], b"Prompt material"),
])
@pytest.mark.parametrize("with_metadata", [False, True])
def test_existing_headless_contributions_remain_legal(field, declarations, content, with_metadata):
    value = manifest(**{"skills": [], field: declarations})
    if with_metadata:
        value.update(extension_api_version=1, requested_features=["fixture.use"])
    package = package_from_files({MANIFEST_NAME: encoded(value), "data.md": content})
    assert getattr(package.manifest, field)
    assert package.manifest.page is None
    assert package.interactive_page is None
    assert package.page_definitions == {}
    assert package.files["data.md"] == content


@pytest.mark.parametrize("files", [[], ["unused.bin"]])
@pytest.mark.parametrize("metadata", [
    {}, {"extension_api_version": 1},
    {"extension_api_version": 1, "dependencies": [dep()]},
    {"extension_api_version": 1, "requested_features": ["fixture.use"]},
    {"extension_api_version": 1, "data_schema_version": 2},
    {"extension_api_version": 1, "compatible_host_versions": ["1"]},
])
def test_metadata_or_unused_files_are_not_actual_contributions(files, metadata):
    value = manifest(**{"files": files, "skills": [], **metadata})
    with pytest.raises(PluginPackageError, match="plugin_manifest_invalid"):
        parse_manifest(encoded(value))


@pytest.mark.parametrize("updates", [
    {"data_schema_version": 2}, {"compatible_host_versions": ["host"]},
    {"requested_features": ["fixture.use"]},
    {"dependencies": [dep("other", "plugin", "fixture.other")]},
    {"pages": [declarative(asset="data.md")]},
])
@pytest.mark.parametrize("marker", [{}, {"extension_api_version": None}])
def test_nondefault_extension_fields_require_api_marker(updates, marker):
    with pytest.raises(PluginPackageError, match="plugin_manifest_invalid"):
        parse_manifest(encoded(manifest(**{**updates, **marker})))


@pytest.mark.parametrize("marker", [None, 1])
def test_explicit_default_extension_metadata_is_compatible(marker):
    value = manifest(extension_api_version=marker, data_schema_version=1,
                     compatible_host_versions=[], requested_features=[], dependencies=[], pages=[])
    assert parse_manifest(encoded(value)).extension_api_version == marker


def test_catalog_metadata_does_not_grant_extension_execution():
    from core.yichen_llm_workbench.v2.plugins.catalog import PluginEntry

    value = extension(requested_features=["fixture.use"])
    package = package_from_files({MANIFEST_NAME: encoded(value), "data.md": b"Skill"})
    entry = PluginEntry.from_package(package)
    assert entry.enabled is False
    assert package.manifest.requested_features == ("fixture.use",)


@pytest.mark.parametrize("updates", [
    {"extension_api_version": True}, {"extension_api_version": False},
    {"extension_api_version": 1.0}, {"extension_api_version": "1"},
    {"extension_api_version": 0}, {"extension_api_version": 2},
    {"data_schema_version": 0}, {"data_schema_version": -1},
    {"data_schema_version": 1 << 53},
    {"data_schema_version": True}, {"data_schema_version": 1.0},
    {"data_schema_version": "1"}, {"data_schema_version": None},
    {"compatible_host_versions": ["1", "1"]},
    {"compatible_host_versions": [">=1"]}, {"compatible_host_versions": [1]},
    {"compatible_host_versions": ["v" * 65]},
    {"requested_features": ["read", "read"]}, {"requested_features": ["Read"]},
    {"requested_features": [""]}, {"requested_features": ["f" * 129]},
    {"dependencies": [dep(), dep()]}, {"dependencies": [dep(kind="python")]},
    {"dependencies": [dep(dependency_id="Bad")]},
    {"dependencies": [dep(ref_id="bad/id")]},
    {"dependencies": [dep(version=">=1")]}, {"dependencies": [dep(version=1)]},
    {"dependencies": [{"dependency_id": "missing", "kind": "plugin"}]},
    {"dependencies": [dep(handler="unapproved.module:handler")]},
    {"official": True}, {"publisher_trust": "official"},
    {"lifecycle_hooks": []}, {"routes": ["/root"]},
])
def test_invalid_extension_metadata_fails_closed(updates):
    with pytest.raises(PluginPackageError, match="plugin_manifest_invalid"):
        parse_manifest(encoded(extension(**updates)))


@pytest.mark.parametrize("page", [
    component(page_id="legacy"), component(page_id="Bad"), component(page_id="bad/id"),
    component(page_id="p" * 129), component(display_name=""),
    component(display_name=" " * 4), component(display_name="x" * 81),
    component(display_name="bad\x00text"),
    component(required_features=["read", "read"]), component(required_features=["Bad"]),
    component(dependency_ids=["component", "component"]),
    component(dependency_ids=["missing"]), component(dependency_ids=[]),
    component(slot="plugin_settings"), component(slot="external_channel_control"),
    component(route="/settings/official"), component(handler="unapproved.module:handler"),
    component(presentation={"kind": "component", "component_id": "fixture.other", "surface_id": "panel"}),
    component(presentation={"kind": "component", "component_id": "fixture.component", "surface_id": "bad/id"}),
    component(presentation={"kind": "component", "component_id": "fixture.component"}),
    component(presentation={"kind": "component", "component_id": "fixture.component",
                            "surface_id": "panel", "handler": "unapproved.module:handler"}),
    component(presentation={"kind": "python", "handler": "unapproved.module:handler"}),
])
def test_invalid_page_ids_requirements_presentations_and_routes(page):
    with pytest.raises(PluginPackageError, match="plugin_manifest_invalid"):
        parse_manifest(encoded(component_manifest(pages=[page])))


@pytest.mark.parametrize("slot", ["root", "memory", "persona", "behavior", "beichen_memory", "channel_protocol"])
def test_no_unapproved_page_slots(slot):
    value = extension(files=["page.json"], skills=[], pages=[declarative(slot=slot)])
    with pytest.raises(PluginPackageError, match="plugin_manifest_invalid"):
        parse_manifest(encoded(value))


@pytest.mark.parametrize("dependencies", [
    [], [dep(kind="plugin")], [dep(ref_id="fixture.other")],
])
def test_component_page_requires_a_linked_matching_component_dependency(dependencies):
    with pytest.raises(PluginPackageError, match="plugin_manifest_invalid"):
        parse_manifest(encoded(component_manifest(dependencies=dependencies)))


@pytest.mark.parametrize("dependencies,dependency_ids", [
    ([], []),
    ([dep("channel", "channel", "fixture.channel")], []),
    ([dep("other", "plugin", "fixture.other")], ["other"]),
    ([dep("channel", "channel", "fixture.channel"), dep("other", "skill", "fixture.skill")], ["other"]),
])
def test_external_channel_page_requires_its_own_linked_channel_dependency(dependencies, dependency_ids):
    value = extension(files=["page.json"], skills=[], dependencies=dependencies,
        pages=[declarative(slot="external_channel_control", dependency_ids=dependency_ids)])
    with pytest.raises(PluginPackageError, match="plugin_manifest_invalid"):
        parse_manifest(encoded(value))


@pytest.mark.parametrize("legacy,path", [("page", "legacy.html"), ("interactive_page", "legacy.json")])
def test_new_pages_are_mutually_exclusive_with_each_legacy_page_field(legacy, path):
    value = component_manifest(**{"files": [path], legacy: path})
    with pytest.raises(PluginPackageError, match="plugin_manifest_invalid"):
        parse_manifest(encoded(value))


@pytest.mark.parametrize("asset", [
    "missing.json", "Page.json", "../page.json", "/page.json", "C:/page.json", "a\\b",
    "a//b", "a/./b", "a/../b", "con.json", "a%2fb", "a#b", "https://host/page.json",
    "bad\x00path", "bad\x7fpath", "a.", "a ",
])
def test_new_declarative_assets_must_be_safe_and_declared_exactly(asset):
    value = extension(files=["page.json"], skills=[], pages=[declarative(asset=asset)])
    with pytest.raises(PluginPackageError, match="plugin_manifest_invalid"):
        parse_manifest(encoded(value))


def test_declarative_presentation_cannot_declare_a_url_or_handler():
    for extra in ({"url": "https://host/page"}, {"handler": "unapproved.module:handler"}):
        page = declarative(presentation={"kind": "declarative", "asset": "page.json", **extra})
        value = extension(files=["page.json"], skills=[], pages=[page])
        with pytest.raises(PluginPackageError, match="plugin_manifest_invalid"):
            parse_manifest(encoded(value))


def test_duplicate_extension_json_members_are_rejected():
    raw = encoded(component_manifest()).replace(
        b'"page_id":"panel"', b'"page_id":"panel","page_id":"other"')
    with pytest.raises(PluginPackageError, match="plugin_manifest_duplicate_key"):
        parse_manifest(raw)


@pytest.mark.parametrize("updates", [
    {"compatible_host_versions": [f"v{i}" for i in range(17)]},
    {"requested_features": [f"f{i}" for i in range(33)]},
    {"dependencies": [dep()] + [dep(f"d{i}", "plugin", f"fixture.ref{i}") for i in range(32)]},
    {"pages": [component(page_id=f"p{i}") for i in range(17)]},
    {"pages": [component(), component()]},
    {"pages": [component(required_features=[f"f{i}" for i in range(33)])]},
    {"pages": [component(dependency_ids=[f"d{i}" for i in range(33)])]},
    {"files": [f"asset{i}.bin" for i in range(MAX_FILES + 1)]},
])
def test_extension_collection_bounds_and_page_uniqueness(updates):
    with pytest.raises(PluginPackageError, match="plugin_manifest_invalid"):
        parse_manifest(encoded(component_manifest(**updates)))


def test_extension_collection_and_text_bounds_are_inclusive():
    dependencies = [dep()] + [dep(f"d{i}", "plugin", f"fixture.ref{i}") for i in range(31)]
    ids = [item["dependency_id"] for item in dependencies]
    features = ["f" * 128] + [f"f{i}" for i in range(31)]
    versions = ["v" * 64] + [f"v{i}" for i in range(15)]
    pages = [component(page_id="p" * 128 if i == 0 else f"p{i}", display_name="D" * 80,
                       required_features=features, dependency_ids=ids) for i in range(16)]
    value = component_manifest(data_schema_version=2, dependencies=dependencies,
                              requested_features=features, compatible_host_versions=versions, pages=pages)
    package = package_from_files({MANIFEST_NAME: encoded(value)})
    assert len(package.manifest.dependencies) == 32
    assert len(package.manifest.pages) == 16
    assert package.manifest.requested_features == tuple(features)
    assert package.manifest.compatible_host_versions == tuple(versions)
    assert len(package.manifest.pages[0].dependency_ids) == 32
    assert package.manifest.data_schema_version == 2


@pytest.mark.parametrize("raw", [
    b"", b"not JSON", b"\xff",
    b'{"schema_id":"yichen.llm_workbench.plugin-page.v1","schema_id":"duplicate"}',
    encoded({**definition(), "route": "/root"}),
    b" " * (interactive_page.MAX_PAGE_SCHEMA_BYTES + 1),
], ids=["empty", "not-json", "invalid-utf8", "duplicate-key", "extra-route", "oversized"])
def test_new_declarative_pages_obey_existing_parser_validation_and_byte_bound(raw):
    value = extension(files=["page.json"], skills=[], pages=[declarative()])
    with pytest.raises(PluginPackageError, match="plugin_interactive_page_invalid"):
        package_from_files({MANIFEST_NAME: encoded(value), "page.json": raw})


def test_new_declarative_page_requires_exact_captured_assets():
    value = extension(files=["page.json"], skills=[], pages=[declarative()])
    raw = encoded(value)
    with pytest.raises(PluginPackageError):
        package_from_files({MANIFEST_NAME: raw})
    with pytest.raises(PluginPackageError):
        package_from_files({MANIFEST_NAME: raw, "page.json": encoded(definition()), "extra.bin": b""})


def test_reference_only_exception_does_not_bypass_manifest_file_or_package_byte_bounds():
    with pytest.raises(PluginPackageError, match="plugin_manifest_size"):
        parse_manifest(b" " * (MAX_MANIFEST_BYTES + 1))
    value = component_manifest(files=["extra.bin"])
    with pytest.raises(PluginPackageError, match="plugin_package_size"):
        package_from_files({MANIFEST_NAME: encoded(value), "extra.bin": b"x" * (MAX_FILE_BYTES + 1)})
    names = [f"asset{i}.bin" for i in range(MAX_PACKAGE_BYTES // MAX_FILE_BYTES)]
    value = component_manifest(files=names)
    block = b"x" * MAX_FILE_BYTES
    with pytest.raises(PluginPackageError, match="plugin_package_size"):
        package_from_files({MANIFEST_NAME: encoded(value), **{name: block for name in names}})


@pytest.mark.parametrize("kind", ["plugin", "component", "tool_group", "mcp", "skill", "channel"])
def test_permission_and_exact_version_metadata_is_neither_registration_nor_grant(kind):
    # Parsing is deliberately actor-free; actual admission belongs to the caller.
    actor = FrameworkActor(subject_id="subject", workspace_id="workspace")
    versions = ["10", "2", "V1", "v1", "1.0", "1"]
    value = component_manifest(requested_features=["core_admin"], compatible_host_versions=versions,
        dependencies=[dep(), dep("target", kind, "fixture.unregistered", version="01.0+Build")],
        pages=[component(required_features=["fixture.page"])])
    package = package_from_files({MANIFEST_NAME: encoded(value)})
    assert package.manifest.requested_features == ("core_admin",)
    assert package.manifest.pages[0].required_features == ("fixture.page",)
    assert package.manifest.compatible_host_versions == tuple(versions)
    assert package.manifest.dependencies[1].version == "01.0+Build"
    assert package.manifest.dependencies[1].kind == kind
    assert actor.features == frozenset()
    assert actor.core_admin is False
    assert package.interactive_page is None
    assert package.page_definitions == {}
