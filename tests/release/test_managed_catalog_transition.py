"""Shared metadata consumer only; never publish, install or start an App."""
from copy import deepcopy
import gzip
import hashlib
import importlib
import json
from pathlib import Path
import sys

import pytest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools/release"))
publisher = importlib.import_module("publish_internal_release")
SCOPE = "managed_20261106_external_state_declaration"
MANIFEST = "edcd04ed0b5cbcc07834a9f10eff88037301d23bcdd7ca79132c139218936f0e"
_FIXTURE = ROOT / "apps/yichen-maintenance/tests/fixtures/t13-20261105/yichen-release-manifest.json.gz"
_BYTES = gzip.decompress(_FIXTURE.read_bytes())
assert hashlib.sha256(_BYTES).hexdigest() == MANIFEST
_SOURCE = json.loads(_BYTES)


def values():
    old = {**_SOURCE, "maintenance": deepcopy(_SOURCE["maintenance"])}
    target = {"maintenance": deepcopy(old["maintenance"])}
    target["maintenance"]["persistent_owner_catalog"] = json.loads((ROOT / "architecture/persistent_owner_catalog.json").read_text(encoding="utf-8"))
    journal = {"program_only_validation": {"scope": "whole_release_program_only_reviewed_managed_state_declaration",
        "data_snapshot_unchanged": True, "owner_contracts_unchanged": False, "authenticated_owner_readback_performed": False},
        "read_only_inspection": {"schema_version": 1, "read_only": True, "supported": True, "block_reasons": []}}
    return old, target, journal, {"persistent_catalog": {"transition_scope": SCOPE, "source_target_equal": False}}


def test_managed_publisher_reuses_actual_upgrade_classifier_and_receipt_consumer():
    old, target, journal, update = values()
    assert publisher.validate_owner_transition(old, target, journal, update, MANIFEST) == SCOPE
    recorded = publisher._managed_declaration_limitations(old["maintenance"]["persistent_owner_catalog"])
    assert recorded["persistent_owner_catalog_transition"] == SCOPE
    assert recorded["source_catalog_sha256"] == "0c5b6dcc4e2449c719aec657c76679e25b780b88dcfc8f09850bc7e696d34854"
    assert recorded["reviewed_added_owner"] == "yichen.maintenance"
    assert recorded["reviewed_external_root"] == "MANAGED_INSTALLATION"
    for name in ("owner_contracts_unchanged", "data_migration_performed", "external_state_data_backup_claimed",
                 "os_token_backup_claimed", "external_dependencies_inference_verified"):
        assert recorded[name] is False


@pytest.mark.parametrize("change", ["build", "manifest", "source_catalog", "target_catalog", "data", "equal", "scope", "report_scope", "inspection"])
def test_managed_metadata_consumer_never_weakens_source_or_actual_commit_evidence(change):
    old, target, journal, update = values()
    manifest = MANIFEST
    if change == "build":
        old["build_id"] = "e" * 64
    elif change == "manifest":
        manifest = "e" * 64
    elif change == "source_catalog":
        old["maintenance"]["persistent_owner_catalog"]["source_bindings"][0]["sha256"] = "e" * 64
    elif change == "target_catalog":
        target["maintenance"]["persistent_owner_catalog"]["owners"][0]["leaves"][0]["probe_binding"]["gap"] = "unapproved retained owner change"
    elif change == "data":
        journal["program_only_validation"]["data_snapshot_unchanged"] = False
    elif change == "equal":
        journal["program_only_validation"]["owner_contracts_unchanged"] = True
    elif change == "scope":
        journal["program_only_validation"]["scope"] = "whole_release_program_only_reviewed_a08_catalog_declaration"
    elif change == "report_scope":
        update["persistent_catalog"]["transition_scope"] = "same_contract"
    else:
        journal["read_only_inspection"]["block_reasons"] = ["unverified store"]
    with pytest.raises(ValueError, match=r"release\."):
        publisher.validate_owner_transition(old, target, journal, update, manifest)
