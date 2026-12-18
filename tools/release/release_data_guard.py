"""Admission for public program-only updates. A data migration needs a different review."""
from __future__ import annotations

from pathlib import Path

from release_provenance import canonical, digest, need, rows
from verify_internal_maintenance import DATA_GUARD, MODEL_LOCK, verify_receipt

HELPER = "runtime/maintenance/yichen-updater.exe"
TRUST = "runtime/maintenance/update.json"
MODEL_INVENTORY = "runtime/maintenance/builtin-model-assets.json"
POLICY = "all_user_data_and_external_dependencies"


def _member(manifest, name):
    matches = [row for row in manifest["program_files"] if row["path"] == name]
    need(len(matches) == 1 and matches[0]["size_bytes"] > 0, "release.data_guard_unbound_member:" + name)
    return matches[0]


def check_contract(source, target):
    """Compare the full typed contract, not just the schema version or a human release note."""
    for release in (source, target):
        activation = release["activation"]
        contract = release["maintenance"]
        need(release["data_directory"] == "data" and release["executable"] == "yichen.exe"
             and activation["maintenance_policy"] == "program_only_no_migration"
             and activation["startup_protocol"] == 2 and activation["selection"] == "whole_release"
             and contract["schema_version"] == 3 and contract["helper"] == HELPER
             and contract["persistent_owner_catalog"]["roots"] and contract["persistent_owner_catalog"]["owners"]
             and contract["owner_schema_matrix"] and contract["sidecar_schema_matrix"],
             "release.data_guard_not_program_only")
    need(target["activation"]["validated_from_build_ids"] == [source["build_id"]]
         and canonical(source["maintenance"]) == canonical(target["maintenance"]),
         "release.data_guard_contract_changed_review_required")
    # The delta validator already checks all members, case collisions and reserved paths.
    # A new top-level namespace could nevertheless claim a previously external user folder.
    def roots(release):
        return {row["path"].partition("/")[0] for row in release["program_files"]}

    need(roots(target) <= roots(source), "release.data_guard_new_program_root")
    for name in (TRUST, MODEL_INVENTORY):
        need(_member(source, name) == _member(target, name), "release.data_guard_changed_binding:" + name)
    need(source["model_assets"] == target["model_assets"] == "embedded", "release.data_guard_changed_models")
    return digest(source["maintenance"])


def verify(source, target, note, edge, gate_path: Path, sealed_inputs, compiled_gate):
    contract = check_contract(source, target)
    need(note["preserve_policy"] == POLICY and note["user_data_changes"] == [],
         "release.data_guard_migration_declared")
    # The *previously shipped* helper must recognize these exact target bytes.
    expected = {"schema_version": 1, "status": "metadata_compatible_only",
                "source_version": source["version"], "source_build_id": source["build_id"],
                "source_manifest_sha256": note["source_manifest_sha256"],
                "source_updater_sha256": _member(source, HELPER)["sha256"],
                "target_version": target["version"], "target_build_id": target["build_id"],
                "target_manifest_sha256": note["manifest_sha256"]}
    need(canonical(edge) == canonical(expected), "release.data_guard_previous_reader_mismatch")
    inputs = rows(sealed_inputs)
    need(all(inputs.get(path, {}).get("sha256") for path in (DATA_GUARD, MODEL_LOCK))
         and target["source_revision"] == sealed_inputs["source_revision"],
         "release.data_guard_source_unbound")
    # Re-read the native process result, exact mandatory tests and original output.
    # The summary embedded in Setup alone cannot establish that they actually ran.
    need(gate_path.parent.parent.name == ".validation", "release.data_guard_unowned_evidence")
    proof = verify_receipt(gate_path, sealed_inputs, root=gate_path.parents[2])
    need({**proof, "candidate_build_id": target["build_id"],
          "candidate_manifest_sha256": note["manifest_sha256"]} == compiled_gate,
         "release.data_guard_unbound_setup")
    return {"scope": "program_only_same_contract", "contract_sha256": contract,
            "source_updater_sha256": edge["source_updater_sha256"],
            "native_tests": proof["test_count"], "gate_sha256": proof["receipt_sha256"]}
