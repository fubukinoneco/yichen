"""No real GCM, GitHub writes, credentials, or release files in these fixtures."""
from __future__ import annotations

import base64
from contextlib import ExitStack
from copy import deepcopy
import hashlib
import importlib.util
from io import BytesIO
import json
import os
from pathlib import Path
from types import SimpleNamespace
from urllib.error import HTTPError

import pytest


@pytest.fixture
def tool(monkeypatch, tmp_path):
    root = Path(__file__).resolve().parents[2] / "tools/release"
    monkeypatch.syspath_prepend(str(root))
    spec = importlib.util.spec_from_file_location("private_github_publisher", root / "publish-private-github-release.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    monkeypatch.setattr(module, "ROOT", tmp_path)
    monkeypatch.setattr(module, "REVIEW_ROOT", tmp_path / ".validation")
    for path in (module.REVIEWED_UPGRADE_SOURCES, module.LATEST_ARCHIVE_UPGRADE_SOURCES, module.PREVIOUS_DELIVERY_UPGRADE_SOURCES,
                 module.PREDECESSOR_UPGRADE_SOURCES, module.HISTORICAL_UPGRADE_SOURCES, module.BROWSER_MODULE_UPGRADE_SOURCES):
        asset(tmp_path, path, (root.parents[1] / path).read_bytes())
    return module


def asset(root, path, data):
    target = root / path
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_bytes(data)
    return {"name": target.name, "path": path, "size_bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()}


def record(root, path, value):
    return asset(root, path, json.dumps(value, ensure_ascii=True).encode("utf-8"))


def plan_header(tool, kind, tag):
    return {"schema_version": 1, "repository": tool.REPOSITORY, "repository_id": tool.REPOSITORY_ID,
            "kind": kind, "tag": tag, "source_commit": "a" * 40, "title": "Synthetic review",
            "notes": tool.WIN11_NOTICE_021 + "\nNo real release." if tag == "v0.2.1" else "No real release."}


def load_plan(tool, plan):
    pin = record(tool.ROOT, ".validation/plan.json", plan)
    return tool.release_plan(tool.ROOT / pin["path"], pin["sha256"]), pin["sha256"]


def test_formal_target_never_falls_through_to_a_generic_single_source_plan(tool):
    from formal_upgrade_policy import REVIEW_FILE

    record(tool.ROOT, REVIEW_FILE, {"schema_version": 2, "target_version": "0.2.0", "target_support_sha256": None})
    plan = {**plan_header(tool, "application", "v0.2.0"), "source_build_id": "a" * 64}
    with pytest.raises(ValueError, match="baseline file-delta plan"):
        load_plan(tool, plan)
    plan.update(schema_version=2, human_bundle={"fixture": True}, source_build_ids=["a" * 64])
    with pytest.raises(ValueError, match="formal_upgrade_review_required"):
        load_plan(tool, plan)


def test_post_baseline_cannot_fall_through_to_an_unreviewed_single_source_plan(tool):
    plan = {**plan_header(tool, "application", "v0.2.1"), "source_build_id": "a" * 64}
    with pytest.raises(ValueError, match="require a reviewed schema-2 plan"):
        load_plan(tool, plan)


def test_reviewed_021_delta_only_carries_model_controls(tool):
    from tools.release import builtin_model_assets as model
    lock = (Path(__file__).resolve().parents[2] / model.SOURCE_LOCK).read_bytes()
    stock = model.model_rows_from_source(lock)
    catalog = json.dumps({"schema_version": 1, "kind": model.ASSET_KIND, "files": stock}).encode()
    data = {model.SOURCE_CATALOG: lock, model.MODEL_CATALOG: catalog}
    framework = [{"path": path, "size_bytes": len(raw), "sha256": hashlib.sha256(raw).hexdigest()}
                 for path, raw in data.items()]
    target = {"version": "0.2.1", "model_assets": "embedded", "program_files": framework}
    asset(tool.ROOT, model.SOURCE_LOCK, lock)
    extent = lambda name, limit: data[name]
    assert tool.published_model_rows("v0.2.1", target, extent) == stock
    with pytest.raises(ValueError, match="payload_in_framework_inventory"):
        tool.published_model_rows("v0.2.1", dict(target, program_files=framework + [stock[0]]), extent)
    with pytest.raises(ValueError, match="missing its built-in model"):
        tool.published_model_rows("v0.2.1", dict(target, program_files=[]), extent)
    assert tool.published_model_rows("v0.2.0", {"version": "0.2.0", "program_files": []}, extent) == []
    (tool.ROOT / model.SOURCE_LOCK).write_bytes(b"{}")
    with pytest.raises(ValueError, match="differ from the reviewed file list"):
        tool.published_model_rows("v0.2.1", target, extent)


@pytest.fixture
def dependency_plan(tool):
    plan = plan_header(tool, "dependencies", "sovits-deps-synthetic")
    plan["assets"] = [asset(tool.ROOT, f"var/build-tools/synthetic/wheelhouse/{tool.wheel_identity(name)[0]}", b"fake wheel")
                      for name in tool.SOURCES]
    return plan


class MockGitHub:
    def __init__(self, tool, plan):
        self.tool, self.plan = tool, plan
        self.calls, self.uploads = [], []
        self.draft = None
        self.existing_tag = self.existing_release = self.public_repo = self.wrong_source = self.unknown_post = False
        self.create_tag_with_draft = self.unknown_patch = False
        self.published_latest = None
        self.immutable = None
        self.stable_tag = "v0.1.2"
        self.stable_id = 13
        self.stable_commit = "2" * 40

    def request(self, method, suffix, *, body=None, upload=None, missing_ok=False):
        self.calls.append((method, suffix, deepcopy(body)))
        p, t = self.plan, self.tool
        if method == "GET":
            if suffix == "/actions/permissions":
                return {"enabled": False}
            if suffix == "/immutable-releases":
                assert missing_ok
                return self.immutable
            if suffix == "/user":
                return {"login": t.OWNER}
            if suffix == "/":
                return {"id": t.REPOSITORY_ID, "url": t.REPOSITORY_API, "full_name": t.REPOSITORY, "private": not self.public_repo,
                        "permissions": {"push": True}, "default_branch": "main"}
            if suffix == "/commits/main":
                return {"sha": "b" * 40 if self.wrong_source else p["source_commit"]}
            if suffix == f"/commits/{p['tag']}":
                return {"sha": p["source_commit"]}
            if suffix == f"/git/ref/tags/{p['tag']}":
                assert missing_ok
                return {"ref": f"refs/tags/{p['tag']}"} if self.existing_tag else None
            if suffix == f"/git/ref/tags/{self.stable_tag}":
                return {"ref": f"refs/tags/{self.stable_tag}"}
            if suffix == f"/commits/refs/tags/{self.stable_tag}":
                return {"sha": self.stable_commit}
            if suffix == "/releases?per_page=30&page=1":
                return [self.draft] if self.draft else [{"id": 50, "tag_name": p["tag"]}] if self.existing_release else []
            if suffix in {"/releases/42", f"/releases/tags/{p['tag']}"}:
                return deepcopy(self.draft)
            if suffix == "/releases/latest":
                if self.draft and not self.draft["draft"]:
                    if self.published_latest is not None:
                        return deepcopy(self.published_latest)
                    if not self.draft["prerelease"]:
                        return deepcopy(self.draft)
                return {"id": self.stable_id, "tag_name": self.stable_tag, "draft": False, "prerelease": False}
        if method == "POST" and suffix == "/releases":
            self.draft = {**body, "id": 42, "url": t.REPOSITORY_API + "/releases/42", "assets": [],
                          "upload_url": t.UPLOAD_API + "/releases/42/assets{?name,label}"}
            self.existing_tag = self.create_tag_with_draft
            if self.unknown_post:
                raise ValueError("synthetic POST outcome unknown")
            return deepcopy(self.draft)
        if method == "POST" and suffix == "/releases/42/assets":
            row, stream = upload
            data = stream.read()
            self.uploads.append(data)
            asset_id = 101 + len(self.draft["assets"])
            result = {"id": asset_id, "name": row["name"], "size": len(data), "digest": "sha256:" + hashlib.sha256(data).hexdigest(),
                      "state": "uploaded", "url": t.REPOSITORY_API + f"/releases/assets/{asset_id}"}
            self.draft["assets"].append(result)
            return deepcopy(result)
        if method == "PATCH" and suffix == "/releases/42":
            self.draft.update(body, published_at="2026-11-08T00:00:00Z")
            self.existing_tag = True
            if self.unknown_patch:
                raise ValueError("synthetic PATCH outcome unknown")
            return deepcopy(self.draft)
        raise AssertionError(f"unexpected mocked operation: {method} {suffix}")

    def writes(self):
        return [row for row in self.calls if row[0] != "GET"]


def stage(tool, api, plan, assets, digest, evidence, **kwargs):
    evidence.mkdir(exist_ok=True)
    with ExitStack() as stack:
        return tool.stage_draft(api, plan, assets, tool.verified_assets(assets, stack), digest, evidence, **kwargs)


def receipt_at(evidence):
    return json.loads((evidence / "draft-receipt.json").read_bytes())


@pytest.mark.parametrize("tag_created_with_draft", [False, True])
def test_dependency_draft_and_publish_are_separate_and_never_latest(tool, dependency_plan, tag_created_with_draft):
    (plan, assets), digest = load_plan(tool, dependency_plan)
    api = MockGitHub(tool, plan)
    api.create_tag_with_draft = tag_created_with_draft
    evidence = tool.REVIEW_ROOT / "new-review"
    assert stage(tool, api, plan, assets, digest, evidence) == 42
    assert all(call[0] == "POST" for call in api.writes()) and len(api.uploads) == 3
    assert api.draft["draft"] is True and api.draft["make_latest"] == "false"
    receipt = receipt_at(evidence)
    assert receipt["status"] == "verified_draft_not_published"
    assert tool.publish_verified(api, plan, assets, receipt, digest, evidence) == 42
    assert api.writes()[-1] == ("PATCH", "/releases/42", {"draft": False, "prerelease": True, "make_latest": "false"})
    release = json.loads((evidence / "published-release.json").read_bytes())
    repo = json.loads((evidence / "repository.json").read_bytes())
    assert release["prerelease"] is True and len(release["assets"]) == 3
    assert repo == {"id": tool.REPOSITORY_ID, "full_name": tool.REPOSITORY, "url": tool.REPOSITORY_API, "private": True}
    found_id, bindings = tool.verify_release(api.draft, plan, assets, draft=False)
    assert found_id == release["id"] and bindings == {row["name"]: row for row in release["assets"]}


@pytest.mark.parametrize("failure,message", [("existing_tag", "tag already exists"), ("existing_release", "release already uses"),
                                             ("public_repo", "privacy or write authority"), ("wrong_source", "published main differs")])
def test_preflight_never_mutates_remote_conflicts(tool, dependency_plan, failure, message):
    (plan, assets), digest = load_plan(tool, dependency_plan)
    api = MockGitHub(tool, plan)
    setattr(api, failure, True)
    evidence = tool.REVIEW_ROOT / "new-review"
    with pytest.raises(ValueError, match=message):
        stage(tool, api, plan, assets, digest, evidence)
    assert api.writes() == [] and list(evidence.iterdir()) == []


def test_unknown_draft_and_modified_verified_draft_do_not_replay(tool, dependency_plan):
    (plan, assets), digest = load_plan(tool, dependency_plan)
    api = MockGitHub(tool, plan)
    api.unknown_post = True
    unknown = tool.REVIEW_ROOT / "unknown"
    with pytest.raises(ValueError, match="outcome unknown"):
        stage(tool, api, plan, assets, digest, unknown)
    assert (unknown / "draft-intent.json").is_file() and not (unknown / "draft-receipt.json").exists()
    with pytest.raises(ValueError, match="release already uses"):
        stage(tool, api, plan, assets, digest, unknown)
    assert len(api.writes()) == 1

    api = MockGitHub(tool, plan)
    evidence = tool.REVIEW_ROOT / "verified"
    stage(tool, api, plan, assets, digest, evidence)
    api.draft["assets"][0]["digest"] = "sha256:" + "0" * 64
    with pytest.raises(ValueError, match="uploaded asset differs"):
        tool.publish_verified(api, plan, assets, receipt_at(evidence), digest, evidence)
    assert not (evidence / "publish-intent.json").exists()
    assert all(call[0] == "POST" for call in api.writes())


def test_tag_appearing_after_review_and_unknown_publication_do_not_replay(tool, dependency_plan):
    (plan, assets), digest = load_plan(tool, dependency_plan)
    api = MockGitHub(tool, plan)
    evidence = tool.REVIEW_ROOT / "verified"
    stage(tool, api, plan, assets, digest, evidence)
    receipt = receipt_at(evidence)
    api.existing_tag = True
    with pytest.raises(ValueError, match="tag appeared or changed"):
        tool.publish_verified(api, plan, assets, receipt, digest, evidence)
    assert not (evidence / "publish-intent.json").exists()
    api.existing_tag = False
    api.unknown_patch = True
    with pytest.raises(ValueError, match="PATCH outcome unknown"):
        tool.publish_verified(api, plan, assets, receipt, digest, evidence)
    assert (evidence / "publish-intent.json").is_file() and not (evidence / "published-receipt.json").exists()
    with pytest.raises(ValueError, match="publication already attempted"):
        tool.publish_verified(api, plan, assets, receipt, digest, evidence)
    assert len([row for row in api.writes() if row[0] == "PATCH"]) == 1


def test_app_requires_exact_signed_machine_and_reviewed_human_assets(tool):
    plan = {**plan_header(tool, "application", "v0.1.3"), "build_id": "c" * 64, "source_build_id": "d" * 64,
            "manifest_sha256": "e" * 64, "dependency_lock_sha256": "f" * 64}
    part = asset(tool.ROOT, "build/delivery/program.zip", b"fixture archive")
    human = asset(tool.ROOT, "dist/YiChen-0.1.3-Windows-x64-Setup.zip", b"fixture installer bundle")
    signature = asset(tool.ROOT, "build/delivery/update.json.minisig", b"fixture signature; no crypto claimed")
    note = record(tool.ROOT, "build/delivery/update.json", {"schema_version": 1, "platform": "windows-x86_64", "version": "0.1.3",
                  **{key: plan[key] for key in ("build_id", "manifest_sha256", "dependency_lock_sha256")},
                  "supported_sources": [plan["source_build_id"]], "program": {"name": "program.zip", "format": "zip", "parts": [part]}})
    plan["assets"] = [part, signature, note, human]
    bundle = record(tool.ROOT, ".validation/bundle.json", {"status": "package_integrity_checked_not_installation_accepted",
                    "version": "0.1.3", "build_id": plan["build_id"], "volumes": [human]})
    plan["human_bundle"] = {key: bundle[key] for key in ("path", "sha256")}
    (approved, assets), digest = load_plan(tool, plan)
    api = MockGitHub(tool, approved)
    api.stable_tag = "v0.1.6"
    with pytest.raises(ValueError, match="not newer than the current stable release"):
        stage(tool, api, approved, assets, digest, tool.REVIEW_ROOT / "older-app")
    assert api.writes() == []
    api.stable_tag = "v0.1.2"
    evidence = tool.REVIEW_ROOT / "app"
    stage(tool, api, approved, assets, digest, evidence)
    assert tool.publish_verified(api, approved, assets, receipt_at(evidence), digest, evidence) == 42
    assert api.writes()[-1] == ("PATCH", "/releases/42", {"draft": False, "prerelease": False, "make_latest": "true"})

    plan["assets"].append(asset(tool.ROOT, "dist/unknown.zip", b"must not upload"))
    with pytest.raises(ValueError, match="unexpected or missing"):
        load_plan(tool, plan)
    plan["assets"].pop()
    plan["source_build_id"] = "0" * 64
    with pytest.raises(ValueError, match="differs from the reviewed target or supported source"):
        load_plan(tool, plan)


@pytest.fixture
def reviewed_application(tool):
    review = json.loads((tool.ROOT / tool.REVIEWED_UPGRADE_SOURCES).read_bytes())
    builds = [row["build_id"] for row in review["sources"]]
    assert review["target_version"] == "0.1.8"
    assert [row["version"] for row in review["sources"]] == ["0.1.2", "0.1.3", "0.1.4", "0.1.5", "0.1.6", "0.1.7"]
    plan = {**plan_header(tool, "application", f"v{review['target_version']}"), "schema_version": 2,
            "build_id": "c" * 64, "source_build_ids": builds.copy(), "manifest_sha256": "e" * 64,
            "dependency_lock_sha256": "f" * 64}
    return plan, builds


def with_machine_assets(tool, plan, builds, *, split=False, expanded_size=None):
    asset_names = ["program.zip.001", "program.zip.002"] if split else ["program.zip"]
    parts = [asset(tool.ROOT, f"build/delivery/{name}", b"fixture archive") for name in asset_names]
    signature = asset(tool.ROOT, "build/delivery/update.json.minisig", b"fixture signature; no crypto claimed")
    program = {"name": "program.zip", "format": "7zip_split_zip" if split else "zip", "parts": parts}
    if expanded_size is not None:
        program["expanded_size_bytes"] = expanded_size
    note = record(tool.ROOT, "build/delivery/update.json", {"schema_version": 1, "platform": "windows-x86_64",
                  "version": plan["tag"][1:], **{key: plan[key] for key in ("build_id", "manifest_sha256", "dependency_lock_sha256")},
                  "supported_sources": builds, "program": program})
    return {**plan, "assets": [*parts, signature, note]}


@pytest.fixture
def application_prerelease(tool):
    rows = json.loads((tool.ROOT / tool.BROWSER_MODULE_UPGRADE_SOURCES).read_bytes())["sources"]
    assert [row["version"] for row in rows] == ["0.1.8", "0.1.8"]
    builds = [row["build_id"] for row in rows]
    assert len(set(builds)) == 2
    plan = with_machine_assets(tool, {**plan_header(tool, "application_prerelease", "v0.1.9"), "schema_version": 2,
                  "build_id": "c" * 64, "source_build_ids": builds, "manifest_sha256": "e" * 64,
                  "dependency_lock_sha256": "f" * 64}, builds, split=True)
    volumes = [asset(tool.ROOT, f"dist/YiChen-0.1.9-Windows-x64-Setup.zip.{i:03}", b"fixture installer volume")
               for i in (1, 2)]
    bundle = record(tool.ROOT, ".validation/bundle.json", {"schema_version": 1,
                    "status": "package_integrity_checked_not_installation_accepted", "version": "0.1.9",
                    "build_id": plan["build_id"], "descriptor_sha256": "1" * 64,
                    "members": ["YiChen-0.1.9-Setup.exe", "payload/program.zip.001", "payload/program.zip.002",
                                "INSTALL.txt", "repair.bat"], "volumes": volumes})
    return {**plan, "assets": [*plan["assets"], *volumes],
            "human_bundle": {key: bundle[key] for key in ("path", "sha256")}}


def test_exact_application_prerelease_uses_formal_assets_and_never_becomes_latest(tool, application_prerelease):
    (plan, assets), digest = load_plan(tool, application_prerelease)
    api = MockGitHub(tool, plan)
    api.stable_tag = "v0.1.8"
    evidence = tool.REVIEW_ROOT / "app-prerelease"
    assert stage(tool, api, plan, assets, digest, evidence) == 42
    assert api.draft["draft"] is True and api.draft["prerelease"] is True and api.draft["make_latest"] == "false"
    assert len(api.uploads) == 6 and all(row[0] == "POST" for row in api.writes())
    assert receipt_at(evidence)["kind"] == "application_prerelease"
    assert tool.publish_verified(api, plan, assets, receipt_at(evidence), digest, evidence) == 42
    assert api.writes()[-1] == ("PATCH", "/releases/42", {"draft": False, "prerelease": True, "make_latest": "false"})
    assert api.calls[-1] == ("GET", "/releases/latest", None)
    published = json.loads((evidence / "published-release.json").read_bytes())
    assert published["tag_name"] == "v0.1.9" and published["prerelease"] is True and published["draft"] is False
    assert json.loads((evidence / "repository.json").read_bytes())["private"] is True


@pytest.mark.parametrize("latest_id", [42, 13])
def test_application_prerelease_requires_readback_outside_latest(tool, application_prerelease, latest_id):
    (plan, assets), digest = load_plan(tool, application_prerelease)
    api = MockGitHub(tool, plan)
    api.published_latest = {"id": latest_id, "tag_name": plan["tag"], "draft": False, "prerelease": False}
    evidence = tool.REVIEW_ROOT / "unexpected-latest"
    stage(tool, api, plan, assets, digest, evidence)
    with pytest.raises(ValueError, match="latest-release classification|outside the latest stable release"):
        tool.publish_verified(api, plan, assets, receipt_at(evidence), digest, evidence)
    assert (evidence / "publish-intent.json").is_file() and not (evidence / "published-receipt.json").exists()


@pytest.mark.parametrize("overrides,message", [
    ({"kind": "application", "prerelease": True}, "only the exact v0.1.9 application tag"),
    ({"tag": "v0.1.8"}, "only the exact v0.1.9 application tag"),
    ({"tag": "v0.2.0"}, "only the exact v0.1.9 application tag"),
    ({"schema_version": 1}, "requires a schema-2 plan"),
    ({"human_bundle": None}, "reviewed formal installer bundle"),
])
def test_application_prerelease_cannot_reclassify_stable_or_bypass_formal_bundle(tool, application_prerelease, overrides, message):
    with pytest.raises(ValueError, match=message):
        load_plan(tool, {**application_prerelease, **overrides})


def test_application_prerelease_refuses_machine_or_formal_bundle_substitution(tool, application_prerelease):
    plan = application_prerelease
    with pytest.raises(ValueError, match="signed machine update controls are missing"):
        load_plan(tool, {**plan, "assets": [row for row in plan["assets"] if row["name"] != "update.json.minisig"]})
    bundle_path = plan["human_bundle"]["path"]
    bundle = json.loads((tool.ROOT / bundle_path).read_bytes())
    bundle["members"][0] = "YiChen-Isolated-Setup.exe"
    changed = record(tool.ROOT, bundle_path, bundle)
    with pytest.raises(ValueError, match="does not describe the formal installer layout"):
        load_plan(tool, {**plan, "human_bundle": {"path": bundle_path, "sha256": changed["sha256"]}})


@pytest.mark.parametrize("side", ["plan", "signed_note"])
def test_application_prerelease_binds_both_reviewed_predecessors_in_order(tool, application_prerelease, side):
    plan = application_prerelease
    builds = plan["source_build_ids"]
    if side == "plan":
        plan["source_build_ids"] = builds[::-1]
    else:
        note_asset = next(row for row in plan["assets"] if row["name"] == "update.json")
        note = json.loads((tool.ROOT / note_asset["path"]).read_bytes())
        note["supported_sources"] = builds[:1]
        plan["assets"][plan["assets"].index(note_asset)] = record(tool.ROOT, note_asset["path"], note)
    with pytest.raises(ValueError, match="sources differ from the reviewed|signed update note differs"):
        load_plan(tool, plan)


def test_reviewed_application_plan_binds_all_sources(tool, reviewed_application):
    plan, builds = reviewed_application
    plan = with_machine_assets(tool, plan, builds)
    (approved, assets), _ = load_plan(tool, plan)
    assert approved == plan
    assert set(assets) == {"program.zip", "update.json", "update.json.minisig"}


def make_file_delta_plan(tool, monkeypatch, version, build_id, sources, validated, *, additional_files=None):
    from tests.release.test_signed_update import add_powershell_fixture, candidate, lock as file_lock
    from tools.release.windows_release_policy import requires_bundled_powershell

    root, manifest, catalog = candidate(tool.ROOT)
    manifest.update(version=version, package_profile="internal", build_id=build_id)
    manifest["activation"]["validated_from_build_ids"] = validated
    if requires_bundled_powershell(version):
        add_powershell_fixture(root, manifest, catalog, monkeypatch)
    key = base64.b64encode(b"Ed" + b"k" * 40).decode("ascii")
    config = record(tool.ROOT, "assets/maintenance/update.json", {"repository": tool.REPOSITORY,
                    "repository_id": tool.REPOSITORY_ID, "minisign_public_key": key})
    update_raw = (tool.ROOT / config["path"]).read_bytes()
    (root / tool.UPDATE_CONFIG).write_bytes(update_raw)
    manifest["program_files"].append(file_lock(tool.UPDATE_CONFIG, update_raw))
    for name, content in (additional_files or {}).items():
        (root / name).write_bytes(content)
        manifest["program_files"].append(file_lock(name, content))
    raw = record(tool.ROOT, "dist/delta/delta-manifest.json", manifest)
    file_rows = sorted(manifest["program_files"], key=lambda row: row["path"])
    packed, files = b"", []
    for row in file_rows:
        files.append({**row, "asset": "delta-001.bin", "offset": len(packed)})
        packed += (root / row["path"]).read_bytes()
    payload = asset(tool.ROOT, "dist/delta/delta-001.bin", packed)
    lock = next(row["sha256"] for row in files if row["path"] == "runtime/maintenance/dependencies.json")
    plan = with_machine_assets(tool, {**plan_header(tool, "application", f"v{version}"), "schema_version": 2,
                  "build_id": manifest["build_id"], "source_build_ids": sources, "manifest_sha256": raw["sha256"],
                  "dependency_lock_sha256": lock}, sources, expanded_size=raw["size_bytes"] + len(packed))
    index = record(tool.ROOT, "dist/delta/update-delta.json", {"schema_version": 1, "kind": "yichen_file_delta_v1",
                   "target": {"version": manifest["version"], "build_id": plan["build_id"],
                              "manifest_sha256": raw["sha256"], "manifest_size_bytes": raw["size_bytes"]},
                   "procedure_id": None, "assets": [{key: payload[key] for key in ("name", "size_bytes", "sha256")}],
                   "files": files})
    delta_signature = asset(tool.ROOT, "dist/delta/update-delta.json.minisig", b"inert fixture signature")
    plan["assets"] = [row for row in plan["assets"] if row["name"] in tool.MACHINE_CONTROLS] + [raw, index, delta_signature, payload]
    if version not in (tool.FORMAL_TARGET_VERSION, "0.2.1"):
        return plan

    bundle_volume = asset(tool.ROOT, f"dist/YiChen-{version}-Windows-x64-Setup.zip", b"Fixture Setup ZIP")
    bundle = record(tool.ROOT, ".validation/bundle.json", {"schema_version": 1,
                    "status": "package_integrity_checked_not_installation_accepted", "version": version,
                    "build_id": plan["build_id"], "descriptor_sha256": "1" * 64,
                    "members": [f"YiChen-{version}-Setup.exe", "payload/program.zip", "INSTALL.txt", "repair.bat"],
                    "volumes": [bundle_volume]})
    plan["human_bundle"] = {key: bundle[key] for key in ("path", "sha256")}
    plan["assets"].append(bundle_volume)
    if version != tool.FORMAL_TARGET_VERSION:
        return plan

    def require_candidate(candidate):
        assert candidate == manifest

    monkeypatch.setattr(tool, "load_policy", lambda _root: SimpleNamespace(online_sources=[], require_candidate=require_candidate))
    return plan


@pytest.fixture
def file_delta_plan(tool, monkeypatch):
    return make_file_delta_plan(tool, monkeypatch, "0.2.0", "b" * 64, [], ["1" * 64, "2" * 64])


def test_formal_baseline_admits_only_repair_delta_and_installer_assets(tool, file_delta_plan):
    (_, assets), _ = load_plan(tool, file_delta_plan)
    assert set(assets) == tool.MACHINE_CONTROLS | tool.DELTA_CONTROLS | {"delta-001.bin", "YiChen-0.2.0-Windows-x64-Setup.zip"}
    assert "program.zip" not in assets


@pytest.mark.parametrize(("planned", "signed", "count", "accepted"), [
    ("a" * 64, "a" * 64, 1, True),
    ("a" * 64, "e" * 64, 1, False),
    (None, "a" * 64, 1, False),
    ("a" * 64, None, 1, False),
    ("a" * 64, "a" * 64, 2, False),
])
def test_future_delta_publisher_requires_the_reviewed_exact_source_manifest(tool, monkeypatch, planned, signed, count, accepted):
    sources = ["1" * 64, "2" * 64][:count]
    plan = make_file_delta_plan(tool, monkeypatch, "0.2.3", "c" * 64, sources, sources)
    if planned is not None:
        plan["source_manifest_sha256"] = planned
    if signed is not None:
        note_asset = next(row for row in plan["assets"] if row["name"] == "update.json")
        note = json.loads((tool.ROOT / note_asset["path"]).read_bytes())
        note["source_manifest_sha256"] = signed
        plan["assets"][plan["assets"].index(note_asset)] = record(tool.ROOT, note_asset["path"], note)
    if accepted:
        assert load_plan(tool, plan)[0][0] == plan
    else:
        with pytest.raises(ValueError, match="exact source manifest requires|signed update note differs"):
            load_plan(tool, plan)


def test_021_requires_full_setup_independent_of_online_volume_count(tool, monkeypatch):
    base = [tool.BASE_020_FOR_021]
    plan = make_file_delta_plan(tool, monkeypatch, "0.2.1", "c" * 64, base, base)
    with pytest.raises(ValueError, match="exact released 0.2.0 build"):
        load_plan(tool, dict(plan, source_build_ids=[]))
    with pytest.raises(ValueError, match="requires its reviewed full offline installer"):
        load_plan(tool, dict(plan, human_bundle=None))
    path = plan["human_bundle"]["path"]
    bundle = json.loads((tool.ROOT / path).read_bytes())
    bundle["members"][1:2] = ["payload/program.zip.001", "payload/program.zip.002"]
    changed = record(tool.ROOT, path, bundle)
    plan["human_bundle"]["sha256"] = changed["sha256"]
    assert load_plan(tool, plan)[0][0] == plan


def test_021_immutable_repo_refused_before_first_write(tool, monkeypatch):
    base = tool.BASE_020_FOR_021
    plan = make_file_delta_plan(tool, monkeypatch, "0.2.1", "c" * 64, [base], [base])
    api = MockGitHub(tool, plan)
    api.immutable = {"enabled": True, "enforced_by_owner": True}
    with pytest.raises(ValueError, match="immutable releases"):
        tool.verify_repository(api, plan)
    assert all(call[0] == "GET" for call in api.calls)


def test_021_release_notes_cannot_omit_the_windows_11_only_notice(tool, monkeypatch):
    base = tool.BASE_020_FOR_021
    plan = make_file_delta_plan(tool, monkeypatch, "0.2.1", "c" * 64, [base], [base])
    with pytest.raises(ValueError, match="Windows 11 x64 only"):
        load_plan(tool, dict(plan, notes="Windows x64"))


def test_first_021_upload_uses_only_the_unchanged_old_clients_machine_files(tool, monkeypatch):
    base = [tool.BASE_020_FOR_021]
    plan = make_file_delta_plan(tool, monkeypatch, "0.2.1", "c" * 64, base, base)
    (_, full), _ = load_plan(tool, plan)
    machine = tool.machine_assets_021(plan, full)
    assert machine.keys() == tool.MACHINE_CONTROLS | tool.DELTA_CONTROLS | {"delta-001.bin"}
    assert all(row is full[name] for name, row in machine.items())
    with pytest.raises(ValueError, match="unexpected non-machine"):
        tool.machine_assets_021(plan, dict(full, **{"models.zip": {}}))
    with pytest.raises(ValueError, match="incomplete"):
        tool.machine_assets_021(plan, {n: row for n, row in full.items() if n != "update.json.minisig"})


@pytest.mark.parametrize("fault", [None, "corrupt", "range_ignored"])
def test_online_release_must_serve_a_signed_partial_extent_before_becoming_latest(tool, monkeypatch, fault):
    fixture = make_file_delta_plan(tool, monkeypatch, "0.2.1", "c" * 64, [tool.BASE_020_FOR_021], [tool.BASE_020_FOR_021])
    (plan, assets), digest = load_plan(tool, fixture)
    api, evidence = MockGitHub(tool, plan), tool.REVIEW_ROOT / "verified"
    with pytest.raises(ValueError, match="only accepts smoke-bound machine files"):
        stage(tool, api, plan, assets, digest, evidence, package_smoke_sha256="f" * 64)
    assert not api.writes()
    assets = tool.machine_assets_021(plan, assets)
    stage(tool, api, plan, assets, digest, evidence, package_smoke_sha256="f" * 64)
    receipt = receipt_at(evidence)

    def read_range(asset_id, count, span):
        start, end, size = span
        assert api.draft["draft"] and receipt["assets"]["delta-001.bin"]["id"] == asset_id
        assert 0 < start <= end < size and count == end - start + 1 < size
        if fault == "range_ignored":
            raise ValueError("exact_range_not_served")
        packed = assets["delta-001.bin"]["path"].read_bytes()
        return (b"" if fault == "corrupt" else packed[start:end + 1]), True

    api.read_range = read_range
    if fault:
        with pytest.raises(ValueError, match="digest differs|exact_range_not_served"):
            tool.publish_verified(api, plan, assets, receipt, digest, evidence)
        assert api.draft["draft"] and not (evidence / "publish-intent.json").exists()
        assert not any(call[0] == "PATCH" for call in api.writes())
    else:
        tool.publish_verified(api, plan, assets, receipt, digest, evidence)
        intent = json.loads((evidence / "publish-intent.json").read_bytes())
        assert intent["verified_draft_range"]["status"] == 206 and api.draft["draft"] is False


@pytest.mark.parametrize(("version", "target", "sources", "validated"), [
    ("0.3.0", "b", ["1", "2"], ["1", "2", "3"]),
    ("0.3.1", "c", ["b"], ["1", "b"]),
    ("42.7.1", "d", [], []),
])
def test_future_delta_release_edges_are_bound_to_plan_note_and_target_not_historical_catalogs(
        tool, monkeypatch, version, target, sources, validated):
    monkeypatch.setattr(tool, "reviewed_upgrade_sources", lambda *_a: pytest.fail("Read historical upgrade policy."))
    monkeypatch.setattr(tool, "load_policy", lambda *_a: pytest.fail("Read 0.2.0 Setup policy."))
    plan = make_file_delta_plan(tool, monkeypatch, version, target * 64, [s * 64 for s in sources], [s * 64 for s in validated])
    (approved, assets), _ = load_plan(tool, plan)
    assert approved == plan
    assert set(assets) == tool.MACHINE_CONTROLS | tool.DELTA_CONTROLS | {"delta-001.bin"}


@pytest.mark.parametrize(("sources", "expected"), [(["1"], "online_sources_not_validated"),
    (["2", "2"], "invalid application source build"), (["c"], "invalid application source build")])
def test_future_delta_release_refuses_even_matching_plan_and_note_without_validated_target_edges(
        tool, monkeypatch, sources, expected):
    plan = make_file_delta_plan(tool, monkeypatch, "0.3.1", "c" * 64, [s * 64 for s in sources], ["2" * 64])
    with pytest.raises(ValueError, match=expected):
        load_plan(tool, plan)


@pytest.mark.parametrize(("fault", "expected"), [
    ("null_source_binding", "signed update note differs"),
    ("expanded_size", "expanded size differs"),
])
def test_future_delta_publication_does_not_stage_notes_the_client_cannot_read(tool, monkeypatch, fault, expected):
    plan = make_file_delta_plan(tool, monkeypatch, "0.3.1", "c" * 64, ["b" * 64], ["b" * 64])
    entry = next(row for row in plan["assets"] if row["name"] == "update.json")
    note = json.loads((tool.ROOT / entry["path"]).read_bytes())
    if fault == "null_source_binding":
        note["source_manifest_sha256"] = None
    else:
        note["program"]["expanded_size_bytes"] += 1
    plan["assets"][plan["assets"].index(entry)] = record(tool.ROOT, entry["path"], note)
    with pytest.raises(ValueError, match=expected):
        load_plan(tool, plan)


@pytest.mark.parametrize("case, expected", [("missing_signature", "controls are missing"),
    ("extra_archive", "unexpected or missing"), ("offset", "inventory differs"), ("source", "signed update note differs"),
    ("payload", "release asset differs"), ("manifest", "target manifest or signature differs")])
def test_file_delta_cannot_escape_reviewed_asset_set(tool, file_delta_plan, case, expected):
    plan = file_delta_plan
    replacements = {"offset": "update-delta.json", "source": "update.json", "payload": "delta-001.bin", "manifest": "delta-manifest.json"}
    if case == "extra_archive":
        plan["assets"].append(asset(tool.ROOT, "dist/program.zip", b"whole archive is not a delta asset"))
    elif case == "missing_signature":
        plan["assets"] = [row for row in plan["assets"] if row["name"] != "update-delta.json.minisig"]
    else:
        original = next(row for row in plan["assets"] if row["name"] == replacements[case])
        path = original["path"]
        if case in ("offset", "source"):
            value = json.loads((tool.ROOT / path).read_bytes())
            if case == "offset":
                value["files"][0]["offset"] = 1
            else:
                value["supported_sources"] = ["a" * 64]
            replacement = record(tool.ROOT, path, value)
        else:
            replacement = asset(tool.ROOT, path, b"other content")
        plan["assets"][plan["assets"].index(original)] = replacement
    with pytest.raises(ValueError, match=expected):
        load_plan(tool, plan)


@pytest.mark.parametrize("fault", [None, "signature", "shipped_config"])
def test_delta_staging_requires_production_signatures_and_same_shipped_trust_config(tool, file_delta_plan, monkeypatch, fault):
    (plan, assets), _ = load_plan(tool, file_delta_plan)
    fake = asset(tool.ROOT, "var/build-tools/minisign.exe", b"synthetic verifier")
    key = base64.b64encode(b"Ed" + b"k" * 40).decode("ascii")
    if fault == "shipped_config":
        record(tool.ROOT, "assets/maintenance/update.json", {"repository": tool.REPOSITORY,
               "repository_id": tool.REPOSITORY_ID, "minisign_public_key": key, "app_id": 70})
    names = []

    def inspect(command, **_kwargs):
        assert command[1:4] == ["-V", "-P", key]
        name = Path(command[5]).name
        assert Path(command[7]).name == name + ".minisig"
        names.append(name)
        return SimpleNamespace(returncode=int(fault == "signature" and name == "update-delta.json"))

    monkeypatch.setattr(tool.subprocess, "run", inspect)
    with ExitStack() as stack:
        files = tool.verified_assets(assets, stack)
        verify = lambda: tool.verify_delta_for_stage(plan, assets, files, tool.ROOT / fake["path"], fake["sha256"])
        if fault == "signature":
            with pytest.raises(ValueError, match="signature verification failed"):
                verify()
        elif fault == "shipped_config":
            with pytest.raises(ValueError, match="does not carry the reviewed GitHub trust configuration"):
                verify()
        else:
            verify()
            assert all(stream.tell() == 0 for stream in files.values())
    assert names == ["update.json", "update-delta.json"]


@pytest.mark.parametrize(("catalog", "tag", "count"), [
    ("HISTORICAL_UPGRADE_SOURCES", "v0.1.4", 2),
    ("PREDECESSOR_UPGRADE_SOURCES", "v0.1.5", 3),
    ("PREVIOUS_DELIVERY_UPGRADE_SOURCES", "v0.1.6", 4),
    ("LATEST_ARCHIVE_UPGRADE_SOURCES", "v0.1.7", 5),
])
def test_historical_source_plan_remains_bound_to_its_original_sources(tool, reviewed_application, catalog, tag, count):
    current, builds = reviewed_application
    historical_tag, historical_builds = tool.reviewed_upgrade_sources(getattr(tool, catalog))
    assert historical_tag == tag
    assert historical_builds == builds[:count]
    historical = {**current, "tag": historical_tag, "source_build_ids": historical_builds}
    plan = with_machine_assets(tool, historical, historical_builds)
    (approved, _), _ = load_plan(tool, plan)
    assert approved == plan
    with pytest.raises(ValueError, match="sources differ from the reviewed short-slot source catalog"):
        load_plan(tool, with_machine_assets(tool, {**historical, "source_build_ids": builds}, builds))
    legacy = {**historical, "schema_version": 1, "source_build_id": historical_builds[0]}
    del legacy["source_build_ids"]
    with pytest.raises(ValueError, match="requires a schema-2 plan"):
        load_plan(tool, with_machine_assets(tool, legacy, historical_builds[:1]))


@pytest.mark.parametrize("side", ["plan", "note", "both"])
@pytest.mark.parametrize("change", ["missing", "extra", "tampered", "reordered"])
def test_reviewed_application_sources_reject_mismatch_even_with_pinned_metadata(tool, reviewed_application, side, change):
    plan, builds = reviewed_application
    changed = {"missing": builds[:-1], "extra": [*builds, "0" * 64], "tampered": [*builds[:-1], "1" * 64],
               "reordered": builds[::-1]}[change]
    if side in ("plan", "both"):
        plan["source_build_ids"] = changed
    plan = with_machine_assets(tool, plan, changed if side in ("note", "both") else builds)
    error = "signed update note differs" if side == "note" else "sources differ from the reviewed short-slot source catalog"
    with pytest.raises(ValueError, match=error):
        load_plan(tool, plan)


@pytest.mark.parametrize("legacy_schema", [False, True])
def test_reviewed_application_cannot_fall_back_to_a_singleton_plan(tool, reviewed_application, legacy_schema):
    plan, builds = reviewed_application
    plan["source_build_id"] = builds[0]
    if legacy_schema:
        del plan["source_build_ids"]
        plan["schema_version"] = 1
    plan = with_machine_assets(tool, plan, builds[:1] if legacy_schema else builds)
    with pytest.raises(ValueError, match="requires a schema-2 plan|sources differ from the reviewed"):
        load_plan(tool, plan)


def test_verified_file_handle_rejects_same_size_tamper_before_api_call(tool, dependency_plan):
    (plan, assets), digest = load_plan(tool, dependency_plan)
    row = next(iter(assets.values()))
    row["path"].write_bytes(b"evil wheel")
    api = MockGitHub(tool, plan)
    with pytest.raises(ValueError, match="asset digest differs"):
        stage(tool, api, plan, assets, digest, tool.REVIEW_ROOT / "local-failure")
    assert not api.calls


@pytest.mark.skipif(os.name != "nt", reason="publisher requires pinned Windows file handles")
@pytest.mark.parametrize(("version", "bad_signature"), [("0.2.1", False), ("0.2.1", True), ("0.2.2", False)])
def test_verify_local_plan_checks_both_signatures_without_publication(tool, monkeypatch, version, bad_signature, capsys):
    base = tool.BASE_020_FOR_021 if version == "0.2.1" else "b" * 64
    plan = make_file_delta_plan(tool, monkeypatch, version, "c" * 64, [base], [base])
    (_, _), digest = load_plan(tool, plan)
    fake = asset(tool.ROOT, "var/build-tools/minisign.exe", b"synthetic verifier")
    monkeypatch.setattr(tool, "existing_publisher_token", lambda *_: pytest.fail("credential access"))
    monkeypatch.setattr(tool, "GitHub", lambda *_: pytest.fail("network access"))
    seen = []

    def verify(argv, **_kwargs):
        assert argv[1] == "-V"
        seen.append(Path(argv[5]).name)
        return SimpleNamespace(returncode=int(bad_signature and len(seen) == 2))

    monkeypatch.setattr(tool.subprocess, "run", verify)
    args = ["--verify-local-plan", "--plan", str(tool.REVIEW_ROOT / "plan.json"), "--plan-sha256", digest,
            "--minisign", str(tool.ROOT / fake["path"]), "--minisign-sha256", fake["sha256"],
            "--require-online-from", base]
    with pytest.raises(SystemExit) as wrong_predecessor:
        tool.main(args[:-1] + ["a" * 64])
    assert wrong_predecessor.value.code == 2 and "required installed builds" in capsys.readouterr().err
    assert not seen
    if bad_signature:
        with pytest.raises(SystemExit) as failure:
            tool.main(args)
        assert failure.value.code == 2 and "signature verification failed" in capsys.readouterr().err
    elif version == "0.2.1":
        # Even valid signatures cannot publish a 0.2.1 without its two model controls.
        with pytest.raises(SystemExit) as failure:
            tool.main(args)
        assert failure.value.code == 2 and "missing its built-in model" in capsys.readouterr().err
    else:
        tool.main(args)
        assert "no GitHub access" in capsys.readouterr().out
    assert seen == ["update.json", "update-delta.json"]


@pytest.mark.skipif(os.name != "nt", reason="publisher requires Windows")
@pytest.mark.parametrize("mode", ["--stage-reviewed-draft", "--publish-verified-draft"])
@pytest.mark.parametrize("smoke", ["missing", "wrong_build"])
def test_021_external_stage_requires_bound_package_smoke_before_credentials(
        tool, monkeypatch, mode, smoke, capsys):
    base = tool.BASE_020_FOR_021
    plan = make_file_delta_plan(tool, monkeypatch, "0.2.1", "c" * 64, [base], [base])
    (_, _), digest = load_plan(tool, plan)
    monkeypatch.setattr(tool, "existing_publisher_token", lambda *_: pytest.fail("credential access"))
    monkeypatch.setattr(tool, "GitHub", lambda *_: pytest.fail("network access"))
    args = [mode, "--plan", str(tool.REVIEW_ROOT / "plan.json"), "--plan-sha256", digest,
            "--evidence", str(tool.REVIEW_ROOT / "new-evidence"), "--credential-manager", "unused.exe"]
    if mode == "--publish-verified-draft":
        args.extend(["--draft-receipt-sha256", "d" * 64])
    if smoke == "wrong_build":
        from tools.verify import windows_021_packaged_smoke
        def reject(path, pin, **bindings):
            assert bindings == dict(build_id=plan["build_id"], manifest_sha256=plan["manifest_sha256"],
                                    installer_bundle_receipt_sha256=plan["human_bundle"]["sha256"])
            raise ValueError("different packaged build")
        monkeypatch.setattr(windows_021_packaged_smoke, "verify_receipt", reject)
        args.extend(["--update-channel-only", "--package-smoke-receipt", str(tool.REVIEW_ROOT / "stale.json"),
                     "--package-smoke-sha256", "a" * 64])
    with pytest.raises(SystemExit) as failure:
        tool.main(args)
    assert failure.value.code == 2
    assert ("full-package smoke acceptance" if smoke == "missing" else "different packaged build") in capsys.readouterr().err
    assert not (tool.REVIEW_ROOT / "new-evidence").exists()


@pytest.mark.skipif(os.name != "nt", reason="Windows file-sharing contract")
def test_pinned_upload_handle_denies_concurrent_writes(tool, tmp_path):
    file = tmp_path / "program.zip"
    file.write_bytes(b"fixture archive")
    with tool.open_asset(file) as stream:
        with pytest.raises(PermissionError):
            file.write_bytes(b"other content")
        assert stream.read() == b"fixture archive"


def test_transport_encodes_wheel_plus_and_does_not_follow_redirect(tool):
    api = tool.GitHub("synthetic_only_not_a_credential")
    calls = []

    def redirect(request, timeout):
        calls.append(request)
        raise HTTPError(request.full_url, 302, "do not display remote content", {"Location": "https://example.invalid"}, BytesIO())

    api._opener = SimpleNamespace(open=redirect)
    asset_name = tool.wheel_identity("g2p-en")[0]
    with pytest.raises(ValueError, match="GitHub HTTP 302"):
        api.request("POST", "/releases/42/assets", upload=({"name": asset_name, "size_bytes": 1}, BytesIO(b"a")))
    assert len(calls) == 1
    assert calls[0].full_url == tool.UPLOAD_API + "/releases/42/assets?name=" + asset_name.replace("+", "%2B")
    assert tool.NoRedirect().redirect_request(calls[0], None, 302, "", {}, "https://example.invalid") is None
    with pytest.raises(ValueError, match="invalid GitHub release write target"):
        api.request("POST", "/other")


def test_existing_publisher_lookup_does_not_prompt_or_emit_secret(tool, tmp_path, monkeypatch, capsys):
    manager = tmp_path / "git-credential-manager.exe"
    manager.write_bytes(b"inert fixture, never executed")
    token = b"synthetic_only_not_a_credential"

    def fake_run(args, *, input, capture_output, env, timeout):
        assert args == [str(manager), "get"] and capture_output and timeout == 30
        assert input == b"protocol=https\nhost=github.com\nusername=fubukinoneco\n\n"
        assert env["GCM_INTERACTIVE"] == env["GCM_TRACE"] == env["GCM_TRACE_SECRETS"] == "0"
        return SimpleNamespace(returncode=0, stdout=b"password=" + token + b"\n")

    monkeypatch.setattr(tool.subprocess, "run", fake_run)
    assert tool.existing_publisher_token(manager) == token.decode("ascii")
    assert capsys.readouterr() == ("", "")
