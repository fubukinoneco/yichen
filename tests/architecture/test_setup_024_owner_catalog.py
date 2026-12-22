from __future__ import annotations

import copy
import json

import pytest

from tools.architecture import check_release_schema_matrix as catalog_gate


def _catalog():
    return catalog_gate.validate_persistent_catalog(json.loads(
        catalog_gate.PERSISTENT_CATALOG_PATH.read_text(encoding="utf-8")
    ))


@pytest.mark.parametrize("change", ["root", "path", "version", "authorization", "survivor"])
def test_removal_receipts_are_installation_local_and_require_the_original_recovery_chain(change):
    catalog = _catalog()
    runtime = next(owner for owner in catalog["owners"] if owner["owner"] == "yichen.runtime")
    control = next(leaf for leaf in runtime["leaves"] if leaf["leaf_id"] == "installer-backup-removal")
    assert control["parent"] == "installer-backup"
    assert control["root_binding"]["paths"] == [
        ".yu/u-{session}/manual-backup-removal/completed.json",
        ".yu/u-{session}/manual-backup-removal/intent.json",
    ]
    if change == "root":
        control["root_binding"]["root_id"] = "SYSTEM"
    elif change == "path":
        control["root_binding"]["paths"].pop()
    elif change == "version":
        descriptor = control["format_descriptor"]
        descriptor["read_versions"] = descriptor["write_versions"] = [2]
    elif change == "authorization":
        control["writer_bindings"].remove("s0751")
    else:
        control["dependencies"].remove("leaf:yichen.runtime/release-slots")
    with pytest.raises(ValueError, match="footprint|exact versioned owner contract"):
        catalog_gate.validate_catalog_coverage(catalog_gate.validate_persistent_catalog(catalog))


def test_setup_024_cold_recovery_controls_keep_their_own_roots_and_versions():
    catalog = _catalog()
    catalog_gate.validate_catalog_coverage(catalog)
    owners = {owner["owner"]: {leaf["leaf_id"]: leaf for leaf in owner["leaves"]}
              for owner in catalog["owners"]}
    runtime = owners["yichen.runtime"]
    installer = runtime["installer-backup"]
    recovery = runtime["local-024-setup-recovery"]
    stage = runtime["local-024-setup-recovery-stage"]
    assert recovery["parent"] == "installer-backup"
    assert recovery["root_binding"]["root_id"] == installer["root_binding"]["root_id"] == "INSTALLATION"
    assert ".yu/u-{session}/p17-recovery/{file}" in installer["root_binding"]["paths"]
    assert ".yu/u-{session}/local-023-to-024-recovery/yichen-updater.exe" in recovery["root_binding"]["paths"]
    assert stage["root_binding"]["root_id"] == "SYSTEM"
    assert stage["root_binding"]["paths"] == ["local-023-to-024-stage-{session}/{file}"]
    assert stage["parent"] == "maintenance-pending"
    assert stage["preservation"] == recovery["preservation"] == "pending_responsibility"

    changed = copy.deepcopy(catalog)
    changed_runtime = next(owner for owner in changed["owners"] if owner["owner"] == "yichen.runtime")
    changed_installer = next(leaf for leaf in changed_runtime["leaves"] if leaf["leaf_id"] == "installer-backup")
    binding = next(field["descriptor"] for field in changed_installer["format_descriptor"]["fields"]
                   if field["name"] == "local_024_binding")
    binding["read_versions"] = binding["write_versions"] = [2]
    with pytest.raises(ValueError, match="Local 0.2.4 Setup binding and cold-recovery controls must remain V1"):
        catalog_gate.validate_catalog_coverage(catalog_gate.validate_persistent_catalog(changed))


def test_setup_024_projection_covers_admission_without_hashing_its_generated_review(tmp_path):
    binding = next(source for source in _catalog()["source_bindings"] if source["source_id"] == "s0718")
    owner_source = catalog_gate.ROOT / binding["path"]
    source = owner_source.read_text(encoding="utf-8")
    isolated = tmp_path / owner_source.name
    isolated.write_text(source, encoding="utf-8")
    # The review itself will contain the digest of the support that includes this binding.
    assert not (tmp_path / "reviewed_local_upgrade_0_2_4.json").exists()
    assert catalog_gate.source_snapshot(isolated, binding["selector"]) == {"sha256": binding["sha256"]}
    modified = source.replace('const SOURCE_VERSION: &str = "0.2.3";',
                              'const SOURCE_VERSION: &str = "0.2.2";')
    assert modified != source
    isolated.write_text(modified, encoding="utf-8")
    assert catalog_gate.source_snapshot(isolated, binding["selector"])["sha256"] != binding["sha256"]
