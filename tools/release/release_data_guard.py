"""Admission for public program-only updates. A data migration needs a different review."""
from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path

import release_local_026 as local
from release_provenance import canonical, digest, need, rows
from release_source_inputs import ROLLING_INPUTS, ROOT, digest_file
from verify_internal_maintenance import DATA_GUARD, MODEL_LOCK, verify_receipt

HELPER = "runtime/maintenance/yichen-updater.exe"
TRUST = "runtime/maintenance/update.json"
MODEL_INVENTORY = "runtime/maintenance/builtin-model-assets.json"
POLICY = "all_user_data_and_external_dependencies"


@dataclass(frozen=True)
class ReviewedEdge:
    source_sha256: str
    source_contract: str
    target_contract: str
    local_setup: bool


def _member(manifest, name):
    matches = [row for row in manifest["program_files"] if row["path"] == name]
    need(len(matches) == 1 and matches[0]["size_bytes"] > 0, "release.data_guard_unbound_member:" + name)
    return matches[0]


def _same_contract(source, target, *, codec_review):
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
    old, new = source["maintenance"], target["maintenance"]
    setup = target.get("version") == local.VERSION
    if codec_review is not None or setup:
        need(isinstance(codec_review, ReviewedEdge) and codec_review.local_setup is setup
             and codec_review.source_contract == digest(old) and codec_review.target_contract == digest(new),
             "release.data_guard_contract_changed_review_required")
    if setup:
        local.validate(source, codec_review.source_sha256, new)
    elif codec_review is not None and canonical(old) != canonical(new):
        def projection(contract):
            catalog = contract["persistent_owner_catalog"]
            bindings = [{key: value for key, value in row.items() if key != "sha256"}
                        for row in catalog["source_bindings"]]
            return {**contract, "persistent_owner_catalog": {**catalog, "source_bindings": bindings}}

        old, new = projection(old), projection(new)
    if not setup:
        need(canonical(old) == canonical(new), "release.data_guard_contract_changed_review_required")
    # The delta validator already checks all members, case collisions and reserved paths.
    # A new top-level namespace could nevertheless claim a previously external user folder.
    def roots(release):
        return {row["path"].partition("/")[0] for row in release["program_files"]}

    need(roots(target) <= roots(source), "release.data_guard_new_program_root")
    for name in (TRUST, MODEL_INVENTORY):
        need(_member(source, name) == _member(target, name), "release.data_guard_changed_binding:" + name)
    need(source["model_assets"] == target["model_assets"] == "embedded", "release.data_guard_changed_models")
    return digest(target["maintenance"])


def check_contracts(sources, target, *, reviewed=None):
    builds = [source["build_id"] for source in sources]
    need(bool(builds) and len(builds) == len(set(builds))
         and target["activation"]["validated_from_build_ids"] == builds,
         "release.data_guard_contract_changed_review_required")
    if target.get("version") == local.VERSION:
        need(set(builds) == {s["build_id"] for s in local.policy()["predecessors"]}
             and set(reviewed or {}) == set(builds), local.ERROR)
    for source in sources:
        contract = _same_contract(source, target, codec_review=(reviewed or {}).get(source["build_id"]))
    return contract


def check_contract(source, target):
    return check_contracts([source], target)


def check_reader(source, target, source_sha256, target_sha256, edge):
    # Ordinary updates use the shipped reader. The local-only pair instead
    # proves target-helper readback and cannot satisfy a forward-reader gate.
    expected = {"schema_version": 1, "status": "metadata_compatible_only",
                "source_version": source["version"], "source_build_id": source["build_id"],
                "source_manifest_sha256": source_sha256,
                "source_updater_sha256": _member(source, HELPER)["sha256"],
                "target_version": target["version"], "target_build_id": target["build_id"],
                "target_manifest_sha256": target_sha256}
    if target["version"] == local.VERSION:
        local.validate(source, source_sha256, target["maintenance"])
        expected.update(status=local.READER_STATUS, target_updater_sha256=_member(target, HELPER)["sha256"])
    need(canonical(edge) == canonical(expected), "release.data_guard_previous_reader_mismatch")


def verify_gate(target, note, gate_path: Path, sealed_inputs, compiled_gate, *, rolling=False):
    need(note["preserve_policy"] == POLICY and note["user_data_changes"] == [],
         "release.data_guard_migration_declared")
    inputs = rows(sealed_inputs)
    required = (*ROLLING_INPUTS, MODEL_LOCK) if rolling else (DATA_GUARD, MODEL_LOCK)
    need(all(inputs.get(path, {}).get("sha256") for path in required)
         and target["source_revision"] == sealed_inputs["source_revision"],
         "release.data_guard_source_unbound")
    if rolling:
        # A different collector or verifier can give the same report fields different meanings.
        for path in ROLLING_INPUTS:
            need(inputs[path]["size_bytes"] == (ROOT / path).stat().st_size
                 and inputs[path]["sha256"] == digest_file(ROOT / path),
                 "release.data_guard_rolling_tool_changed:" + path)
    # Re-read the native process result, exact mandatory tests and original output.
    # The summary embedded in Setup alone cannot establish that they actually ran.
    need(gate_path.parent.parent.name == ".validation", "release.data_guard_unowned_evidence")
    proof = verify_receipt(gate_path, sealed_inputs, root=gate_path.parents[2])
    need({**proof, "candidate_build_id": target["build_id"],
          "candidate_manifest_sha256": note["manifest_sha256"]} == compiled_gate,
         "release.data_guard_unbound_setup")
    return {"native_tests": proof["test_count"], "gate_sha256": proof["receipt_sha256"]}


def verify(source, target, note, edge, gate_path: Path, sealed_inputs, compiled_gate):
    contract = check_contract(source, target)
    check_reader(source, target, note["source_manifest_sha256"], note["manifest_sha256"], edge)
    return {"scope": "program_only_same_contract", "contract_sha256": contract,
            "source_updater_sha256": edge["source_updater_sha256"],
            **verify_gate(target, note, gate_path, sealed_inputs, compiled_gate)}
