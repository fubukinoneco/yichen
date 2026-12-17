"""Acceptance of an explicit, real Painting Studio ZIP, not a synthetic bundle."""

from base64 import b64decode
import json
import os
from pathlib import Path

import pytest

from core.beichen_hub.capabilities.tool_package_contracts import ToolBindingKind
from core.beichen_hub.sequence_protocol.package_archive import hash_bytes, read_archive
from core.beichen_hub.sequence_protocol.skill_resources import read_standard_resource
from core.beichen_hub.sequence_protocol.standard_skill_package import read_owned_standard_skill
from core.conversation_framework import FrameworkError
from core.conversation_framework.project_archive import validate
from core.conversation_framework import project_archive_codec as codec
from core.conversation_framework.project_plugin_pages import PROJECT_MEDIA_DOCUMENT, PROJECT_MEDIA_ENTRY
from tests.beichen_hub.test_sequence_owned_async import graph  # noqa: F401
from tests.conversation_framework.test_project_archive_v2 import _sequence_transport, native  # noqa: F401


SKILL_PREFIX = "yichen-painting-studio/"
STUDIO_PREFIX = "pages/painting-home/"
GALLERY_PREFIX = "pages/painting-gallery/"


@pytest.fixture(scope="module")
def painting_package():
    if not (archive := os.environ.get("YICHEN_PAINTING_PROJECT_ARCHIVE")):
        pytest.skip("Set YICHEN_PAINTING_PROJECT_ARCHIVE to the final authored ZIP")
    raw = Path(archive).read_bytes()
    nav, payload = codec.decode(raw, validate)
    return raw, nav, payload, read_archive(payload["skills/skill-1.zip"])


def report(name, summary):
    if evidence := os.environ.get("YICHEN_ARTIFACT_EVIDENCE"):
        (Path(evidence) / name).write_text(json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(summary, ensure_ascii=False))


def test_exact_painting_archive_publishes_one_complete_skill_and_two_ordered_pages(painting_package, native, graph, monkeypatch):
    raw, nav, payload, original = painting_package
    assert (len(nav["skills"]), nav["root_count"], nav["folders"]) == (1, 1, False)
    home, gallery = nav["pages"]
    assert (home["page_id"], home["title"]) == ("painting-home", "绘画工作室")
    assert gallery == {
        "page_id": "painting-gallery", "title": "图库管理", "entry": PROJECT_MEDIA_ENTRY,
        "assets": [{"path": PROJECT_MEDIA_ENTRY, "sha256": hash_bytes(PROJECT_MEDIA_DOCUMENT)}],
    }
    assert {name: data for name, data in payload.items() if name.startswith(GALLERY_PREFIX)} == {
        GALLERY_PREFIX + PROJECT_MEDIA_ENTRY: PROJECT_MEDIA_DOCUMENT,
    }
    assert "chats.json" not in payload
    native.source.write_bytes(raw)
    sequence_calls = []

    with native.open() as (host, call, install):
        _sequence_transport(host, graph, monkeypatch, sequence_calls)
        host._catalog.commit(project_skill_limit=1, project_skill_limit_revision=1)
        preview = call("archive.preview_import")
        assert preview["parts"]["skill"]["present"] and preview["parts"]["pages"]["present"]
        page_ids = [page["page_id"] for page in preview["pages"]]
        assert page_ids == ["painting-home", "painting-gallery"]
        assert [skill["name"] for skill in preview["skills"]] == ["yichen-painting-studio"]
        result = install(preview)
        assert result["status"] == "imported", result
        assert (result["registered_skill_count"], result["bound_skill_count"], result["page_count"]) == (1, 1, 2)
        project = host._catalog.state.projects[result["project_id"]]
        binding = project.project_plugin
        assert binding.state == "active" and binding.directory_access == {} and binding.skill_access_revision is None
        assert len(project.directory_grants()) == 1 and len(binding.archive_skills) == 1
        assert [node.name for node in native.bound.iterdir()] == ["original.txt"]
        assert (native.bound / "original.txt").read_bytes() == b"keep"
        bound_skill = binding.archive_skills[0]
        head = graph.tools.read_current_owned_head(bound_skill.registration.skill.package_id, ToolBindingKind.SKILL)
        assert head.registration_id == bound_skill.registration.registration_id
        resource = read_owned_standard_skill(head.definition, head.materials)
        assert {entry.path: resource.resource(entry.path) for entry in resource.manifest} == {
            name.removeprefix(SKILL_PREFIX): content for name, content in original.items()
        }
        branch_paths = [
            "原始项目/标准控制流程目录/MOSS结构化图片控制流程/流程正文.md",
            "原始项目/标准控制流程目录/长剧情视频构建流程/流程正文.md",
            "原始项目/标准控制流程目录/长剧情视频构建流程/任务状态.schema.json",
            "原始项目/使用文档/13 图片管理使用手册.md",
            "原始项目/control/templates/registry.json",
        ]
        for path in branch_paths:
            source = original[SKILL_PREFIX + path]
            expected_pin = hash_bytes(source)
            cursor, parts = 1, []
            while cursor is not None:
                part = read_standard_resource(resource, path=path, start_line=cursor, version=head.definition.version,
                                              budget_bytes=12 * 1024)
                assert part["status"] == "text" and part["sha256"] == expected_pin
                parts.append(part["text"])
                assert part["next_line"] is None or part["next_line"] > cursor
                cursor = part["next_line"]
            assert "".join(parts) == source.decode("utf-8-sig")
        key = {"project_id": project.project_id, "plugin_id": binding.plugin_id, "expected_revision": project.revision}
        view = call("pages.list", key)
        studio_row, gallery_row = view["pages"]
        assert [row["page_id"] for row in view["pages"]] == page_ids
        assert "local_view" not in studio_row and gallery_row["local_view"] == "project-media.v1"
        home_request = dict(key, page_id=studio_row["page_id"], page_revision=studio_row["revision"])
        gallery_request = dict(key, page_id=gallery_row["page_id"], page_revision=gallery_row["revision"])
        resolved = call("pages.resolve", home_request)
        assert {asset["path"]: b64decode(asset["bytes_base64"], validate=True) for asset in resolved["assets"]} == {
            name.removeprefix(STUDIO_PREFIX): data for name, data in payload.items() if name.startswith(STUDIO_PREFIX)
        }
        media_root = native.bound / "image manger"
        with pytest.raises(FrameworkError) as denied:
            call("pages.resolve", gallery_request)
        assert denied.value.code == "conversation.framework.project_plugin_page_source_unavailable"
        assert not media_root.exists()
        media_root.mkdir()
        gallery_resolved = call("pages.resolve", gallery_request)
        assert gallery_resolved == {
            "page_id": "painting-gallery", "page_revision": gallery_row["revision"], "local_view": "project-media.v1",
            "root_fingerprint": hash_bytes(str(media_root.resolve()).encode("utf-8"))[:16],
        }
        assert install() == {**result, "status": "already_imported"}

    with native.open(epoch="reopened") as (host, call, install):
        _sequence_transport(host, graph, monkeypatch, sequence_calls, epoch="reopened")
        assert install() == {**result, "status": "already_imported"}
        assert native.calls.count("bind") == 1
        assert call("pages.list", key) == view
        assert call("pages.resolve", home_request) == resolved
        assert call("pages.resolve", gallery_request) == gallery_resolved
        exported = call("archive.preview_export", {"project_id": key["project_id"], "expected_revision": key["expected_revision"]})
        assert call("archive.export", {"preview_ref": exported["preview_ref"], "include_chats": False,
                                       "include_folders": False}) == {"status": "saved"}
        assert native.output.read_bytes() == raw
        assert not list(media_root.iterdir()) and (native.bound / "original.txt").read_bytes() == b"keep"
        assert sequence_calls.count("bound_stage") == sequence_calls.count("bound_register") == 1

    summary = {"archive_sha256": hash_bytes(raw), "registered": 1, "bound": 1,
               "page_ids": page_ids, "skills_resource_members": len(resource.manifest), "branch_readbacks": len(branch_paths),
               "studio_assets_resolved": len(resolved["assets"]), "gallery_declaration_members": 1,
               "gallery_local_view": gallery_resolved["local_view"], "missing_gallery_root_rejected": True,
               "gallery_root_fingerprint_verified": True, "repeat_and_restart_idempotent": True,
               "roundtrip_bytes_equal": True, "native_picker_and_rust_ipc": "isolated fixture",
               "models_or_gallery_started": False}
    report("exact-import-verification.json", summary)


def test_painting_archive_preserves_original_author_materials_and_offline_workspace(painting_package):
    if not (baseline := os.environ.get("YICHEN_PAINTING_PROJECT_BASELINE")):
        pytest.skip("Set YICHEN_PAINTING_PROJECT_BASELINE to the previous authored ZIP")
    raw = Path(baseline).read_bytes()
    baseline_sha256 = hash_bytes(raw)
    assert baseline_sha256 == "1150952e636154e5c84f795690970044a5e3d0d933a2db229a6effdccacecc42"
    old_nav, old_payload = codec.decode(raw, validate)
    _, nav, payload, current = painting_package
    for key in ("name", "format", "root_count", "folders"):
        assert nav[key] == old_nav[key]
    previous = read_archive(old_payload["skills/skill-1.zip"])
    assert len(previous) == 83 and previous.keys() == current.keys()
    changed = {name.removeprefix(SKILL_PREFIX) for name in previous if previous[name] != current[name]}
    assert changed == {"SKILL.md", "本机绑定.md"}

    old_studio = {name: data for name, data in old_payload.items() if name.startswith(STUDIO_PREFIX)}
    new_studio = {name: data for name, data in payload.items() if name.startswith(STUDIO_PREFIX)}
    assert old_studio.keys() == new_studio.keys()
    assert {name.removeprefix(STUDIO_PREFIX) for name in old_studio if old_studio[name] != new_studio[name]} == {
        "catalog.js", "index.html",
    }

    def catalog(assets):
        return json.loads(assets[STUDIO_PREFIX + "catalog.js"].removeprefix(b"globalThis.PAINTING_STUDIO = ").removesuffix(b";\n"))

    before = catalog(old_studio)
    binding, *manuals = before["documents"]
    assert binding["path"] == "本机绑定.md"
    binding = {**binding, "body": current[SKILL_PREFIX + "本机绑定.md"].decode("utf-8")}
    assert catalog(new_studio) == {**before, "documents": [binding, *manuals]}
    report("baseline-preservation.json", {"baseline_archive_sha256": baseline_sha256, "original_skill_members": len(previous),
                                          "unchanged_skill_members": len(previous) - len(changed), "changed_skill_members": sorted(changed),
                                          "studio_assets": len(old_studio), "templates_preserved": len(before["templates"]),
                                          "unchanged_manual_view_documents": len(manuals), "studio_js_and_css_unchanged": True})
