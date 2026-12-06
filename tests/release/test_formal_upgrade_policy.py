from __future__ import annotations

import json

import pytest

from tools.release import formal_upgrade_policy as policy


@pytest.fixture
def reviewed_root(tmp_path):
    def write(path, value):
        target = tmp_path / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(json.dumps(value), encoding="utf-8")

    documents = {
        "architecture/release_schema_matrix.json": {"fixture": "postgres"},
        "architecture/sidecar_schema_matrix.json": {"fixture": "sidecar"},
        "architecture/persistent_owner_catalog.json": {"fixture": "owners"},
    }
    for path, document in documents.items():
        write(path, document)
    support = {"schema_version": 3, "postgres_major_version": 17, "design_layout_version": 5,
               "helper": "runtime/maintenance/yichen-updater.exe",
               **dict(zip(("owner_schema_matrix", "sidecar_schema_matrix", "persistent_owner_catalog"), documents.values()))}
    write(policy.SETUP_SOURCES_FILE, {"schema_version": 1, "source_version": "0.1.8", "sources": [
        {"version": "0.1.8", "build_id": build * 64, "manifest_sha256": manifest * 64, "catalog_sha256": "f" * 64}
        for build, manifest in (("a", "d"), ("b", "e"))]})
    write(policy.REVIEW_FILE, {"schema_version": 2, "target_version": "0.2.0",
                               "target_support_sha256": policy._digest(support)})
    return tmp_path


@pytest.mark.parametrize("changed_input", ["release_schema_matrix.json", "sidecar_schema_matrix.json", "persistent_owner_catalog.json"])
def test_formal_review_binds_all_support_inputs_and_keeps_exact_source_order(reviewed_root, changed_input):
    formal = policy.load_policy(reviewed_root)
    assert formal.candidate_sources == ["a" * 64, "b" * 64]
    assert formal.online_sources == []
    assert formal.desktop_manifest_sha256 is None
    (reviewed_root / "architecture" / changed_input).write_text('{"fixture":"changed"}', encoding="utf-8")
    with pytest.raises(ValueError, match="formal_upgrade_target_support_changed"):
        policy.load_policy(reviewed_root)


def test_formal_review_requires_target_support_but_forbids_desktop_predecessor(tmp_path):
    path = tmp_path / policy.REVIEW_FILE
    path.parent.mkdir()
    pending = {"schema_version": 2, "target_version": "0.2.0", "target_support_sha256": None}
    path.write_text(json.dumps(pending), encoding="utf-8")
    with pytest.raises(ValueError, match=policy.REVIEW_REQUIRED):
        policy.load_policy(tmp_path)
    desktop = {"version": "0.1.9", "build_id": "c" * 64, "manifest_sha256": "d" * 64}
    for invalid in (
        {**pending, "target_support_sha256": ""},
        {**pending, "desktop_source": None},
        {**pending, "schema_version": 1, "target_support_sha256": "b" * 64, "desktop_source": desktop},
        {**pending, "target_support_sha256": "b" * 64, "desktop_source": desktop},
    ):
        path.write_text(json.dumps(invalid), encoding="utf-8")
        with pytest.raises(ValueError, match=policy.INVALID):
            policy.load_policy(tmp_path)


def test_formal_candidate_has_exact_two_setup_sources_but_no_online_predecessor():
    support = {"fixture": "only the declared target"}
    formal = policy.FormalUpgradePolicy(("a" * 64, "b" * 64), policy._digest(support))
    manifest = {"version": "0.2.0", "schema_version": 2, "release_channel": "internal", "package_profile": "internal",
                "release_role": "update", "distribution": "portable-release", "build_id": "e" * 64,
                "temporary_auth_bypass_capable": False, "maintenance": support,
                "activation": {"startup_protocol": 2, "validated_from_build_ids": formal.candidate_sources}}
    formal.require_candidate(manifest)
    assert formal.online_sources == []
    for source_list in [formal.online_sources, list(reversed(formal.candidate_sources)),
                        [*formal.setup_builds, "c" * 64], formal.candidate_sources[:1]]:
        changed = {**manifest, "activation": {**manifest["activation"], "validated_from_build_ids": source_list}}
        with pytest.raises(ValueError, match="candidate_binding_mismatch"):
            formal.require_candidate(changed)
    for change in [{"maintenance": {}}, {"version": "0.2.0+test"}, {"release_role": "upgrade_probe"},
                   {"build_id": formal.setup_builds[0]}, {"build_id": None}, {"activation": None}]:
        with pytest.raises(ValueError, match="candidate_binding_mismatch"):
            formal.require_candidate({**manifest, **change})
