"""Metadata-only contract tests; no App, installer or inference is executed."""
from copy import deepcopy
import gzip
import importlib
import json
from pathlib import Path
import sys

import pytest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools/release"))
publisher = importlib.import_module("publish_internal_release")
pipeline = importlib.import_module("release_pipeline")
BUILD = "f402a63ede9a9832020692912bdd34073e6fcd06e00096a83f6103d254466bb8"
MANIFEST = "3d7a708d712a43f8368c753188fa55ccfdf3c7c9ed44f83ef3d939c052711fea"
SCOPE = "managed_20261106_external_state_declaration"


def values():
    fixture = ROOT / "apps/yichen-maintenance/tests/fixtures/a08-20261104/yichen-release-manifest.json.gz"
    old = json.loads(gzip.decompress(fixture.read_bytes()))
    target = {"maintenance": deepcopy(old["maintenance"])}
    target["maintenance"]["persistent_owner_catalog"] = json.loads((ROOT / "architecture/persistent_owner_catalog.json").read_text(encoding="utf-8"))
    journal = {"program_only_validation": {"scope": "whole_release_program_only_reviewed_managed_state_declaration",
        "data_snapshot_unchanged": True, "owner_contracts_unchanged": False, "authenticated_owner_readback_performed": False},
        "read_only_inspection": {"schema_version": 1, "read_only": True, "supported": True, "block_reasons": []}}
    update = {"persistent_catalog": {"transition_scope": SCOPE, "source_target_equal": False}}
    return old, target, journal, update


def test_reviewed_a08_publisher_delegates_to_the_same_source_pinned_classifier_and_receipt_gate():
    assert publisher.validate_owner_transition(*values(), MANIFEST) == SCOPE


@pytest.mark.parametrize("change", ["build", "manifest", "catalog", "data", "inspection", "scope"])
def test_reviewed_a08_publication_rejects_unknown_source_or_weakened_transaction_evidence(change):
    old, target, journal, update = values()
    manifest = MANIFEST
    if change == "build": old["build_id"] = "e" * 64
    elif change == "manifest": manifest = "e" * 64
    elif change == "catalog": target["maintenance"]["persistent_owner_catalog"]["owners"][0]["leaves"][0]["probe_binding"]["gap"] = "unapproved old owner change"
    elif change == "data": journal["program_only_validation"]["data_snapshot_unchanged"] = False
    elif change == "inspection": journal["read_only_inspection"]["block_reasons"] = ["unproved owner"]
    else: update["persistent_catalog"]["transition_scope"] = "same_contract"
    with pytest.raises(ValueError, match=r"release\."):
        publisher.validate_owner_transition(old, target, journal, update, manifest)


@pytest.mark.parametrize("cpu", [{}, {"status": "failed", "enabled": True, "kind": "installed_owner_cpu_speech_acceptance"},
    {"status": "passed", "enabled": False, "kind": "installed_owner_cpu_speech_acceptance"}])
def test_reviewed_scope_does_not_relax_pipeline_cpu_passed_gate(monkeypatch, cpu):
    target = {"build_id": "a" * 64}
    update = {"kind": "internal_release_same_schema_update", "status": "passed",
        "persistent_catalog": {"transition_scope": SCOPE, "source_target_equal": False},
        "seals": {"baseline_build": BUILD, "baseline_manifest_sha256": MANIFEST, "candidate_build": target["build_id"],
            "candidate_manifest_sha256": "b" * 64, "installer_sha256": "c" * 64}, "installed_cpu_speech": cpu}
    monkeypatch.setattr(pipeline, "manifest", lambda plan: (target, {"sha256": "b" * 64}))
    monkeypatch.setattr(pipeline, "compiled", lambda plan: ({"sha256": "c" * 64}, {}))
    monkeypatch.setattr(pipeline, "json_ref", lambda path: (update, {"path": str(path), "sha256": "d" * 64}))
    plan = {"root": str(ROOT), "config": {}, "source_build_id": BUILD, "source_manifest_sha256": MANIFEST}
    with pytest.raises(ValueError, match="pipeline.installed_cpu_acceptance_missing"):
        pipeline.outputs(plan, "upgrade", ROOT / ".validation/inert-unit-no-output", ROOT / ".validation")
