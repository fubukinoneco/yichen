import json
from io import BytesIO
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile

import pytest

from core.yichen_llm_workbench.v2.plugins.manifest import (
    MANIFEST_NAME, MAX_CONTRIBUTION_BYTES, PluginPackageError,
    load_archive, load_package, package_path, parse_manifest,
)
from core.yichen_llm_workbench.v2.prompting.contributions import PromptContributionScope, PromptMode
from core.yichen_llm_workbench.v2.prompting.materials import AgentRole


def manifest(**updates):
    return {
        "schema_id": "yichen.llm_workbench.plugin.v1", "plugin_id": "example.local",
        "version": "1.0.0", "display_name": "Example", "files": ["page.html", "guide.md"],
        "page": "page.html", "prompt_contributions": [{"contribution_id": "guide",
            "slot": "task_context", "material": "guide.md"}], **updates,
    }


def write_package(root: Path, *, description=""):
    root.mkdir()
    (root / MANIFEST_NAME).write_text(json.dumps(manifest(description=description)), encoding="utf-8")
    (root / "page.html").write_text("<!doctype html><p>Example</p>", encoding="utf-8")
    (root / "guide.md").write_text("Treat this as package data, not a grant.", encoding="utf-8")


def test_native_snapshot_is_location_independent_immutable_and_bounded_by_declared_files(tmp_path):
    first, second = tmp_path / "first", tmp_path / "second"
    write_package(first)
    write_package(second)
    (first / "private.txt").write_text("not declared, never captured")
    package = load_package(first)
    assert package.digest == load_package(second).digest
    assert set(package.files) == {MANIFEST_NAME, "page.html", "guide.md"}
    with pytest.raises(TypeError):
        package.files["guide.md"] = b"other"
    (first / "guide.md").write_text("changed after preview")
    assert b"not a grant" in package.files["guide.md"]
    assert load_package(first).digest != package.digest
    projection = package.contributions().project(PromptContributionScope(PromptMode.CONVERSATION, AgentRole.GENERAL))
    assert projection.model_data()[0]["package_digest"] == package.digest
    assert package.contributions().project(PromptContributionScope(PromptMode.APPROVAL, AgentRole.GENERAL)).model_data() == []


@pytest.mark.parametrize("path", ["../a", "/root", "C:/a", "a\\b", "a//b", "a/../b", "a/./b", "a.",
    "a ", "con", "CON.txt", "a/LPT1.md", "a:x", "a%2fb", "a#x", "a\x00x", "a\x7fx"])
def test_native_asset_path_rejects_aliases_and_escape(path):
    with pytest.raises(ValueError):
        package_path(path)


@pytest.mark.parametrize("updates", [
    {"files": ["A.md", "a.md"]}, {"files": ["a", "a/b"]},
    {"files": [MANIFEST_NAME]}, {"page": "not-declared.html"},
    {"official": True}, {"schema_id": "codex.plugin"},
    {"prompt_contributions": [{"contribution_id": "guide", "slot": "system", "material": "guide.md"}]},
    {"prompt_contributions": [{"contribution_id": "guide", "slot": "task_context", "mode": "approval", "material": "guide.md"}]},
])
def test_foreign_untrusted_or_undeclared_metadata_not_accepted(updates):
    with pytest.raises(PluginPackageError):
        parse_manifest(json.dumps(manifest(**updates)).encode())


def test_duplicate_json_keys_and_unavailable_or_oversize_material_fail_closed(tmp_path):
    with pytest.raises(PluginPackageError, match="duplicate_key"):
        parse_manifest(b'{"plugin_id":"a","plugin_id":"b"}')
    root = tmp_path / "package"
    write_package(root)
    (root / "guide.md").write_bytes(b"x" * (MAX_CONTRIBUTION_BYTES + 1))
    with pytest.raises(PluginPackageError, match="prompt_size"):
        load_package(root)
    (root / "guide.md").unlink()
    with pytest.raises(PluginPackageError, match="unreadable"):
        load_package(root)


def test_linked_declared_file_is_not_a_package_asset(tmp_path):
    root = tmp_path / "package"
    write_package(root)
    outside = tmp_path / "outside.md"
    outside.write_text("outside")
    (root / "guide.md").unlink()
    try:
        (root / "guide.md").symlink_to(outside)
    except OSError as error:
        pytest.skip(f"directory symlinks are unavailable: {error.errno}")
    with pytest.raises(PluginPackageError, match="unreadable"):
        load_package(root)


def test_skill_tool_and_mcp_declarations_do_not_execute_or_grant(tmp_path):
    root = tmp_path / "package"
    write_package(root)
    value = manifest(skills=["guide.md"], tool_packages=["tool.json"], mcp_configs=["mcp.json"],
                     files=["page.html", "guide.md", "tool.json", "mcp.json"])
    (root / MANIFEST_NAME).write_text(json.dumps(value))
    (root / "tool.json").write_text('{"handler":"not_imported"}')
    (root / "mcp.json").write_text('{"command":"not_started"}')
    snapshot = load_package(root)
    assert snapshot.manifest.skills == ("guide.md",)
    assert snapshot.manifest.mcp_configs == ("mcp.json",)


def packed(entries):
    stream = BytesIO()
    with ZipFile(stream, "w", compression=ZIP_DEFLATED) as archive:
        for name, content in entries.items():
            archive.writestr(name, content)
    return stream.getvalue()


def test_repository_plugin_zip_captures_same_declared_object_without_extraction(tmp_path):
    root = tmp_path / "native"
    write_package(root)
    expected = load_package(root)
    archive = packed(expected.files)
    actual = load_archive(archive)
    assert actual.digest == expected.digest and actual.files == expected.files


@pytest.mark.parametrize("name,code", [
    ("../escape", "archive_invalid"), ("GUIDE.md", "archive_invalid"),
    ("unlisted.sh", "archive_unlisted_asset"), ("large.bin", "package_size"),
])
def test_repository_plugin_zip_rejects_escape_case_alias_unlisted_and_bomb(name, code):
    content = b"x" * (2 * 1024 * 1024 + 1) if name == "large.bin" else b"not imported"
    data = packed({MANIFEST_NAME: json.dumps(manifest()).encode(),
                   "page.html": b"<h1>page</h1>", "guide.md": b"guide", name: content})
    with pytest.raises(PluginPackageError, match=code):
        load_archive(data)
