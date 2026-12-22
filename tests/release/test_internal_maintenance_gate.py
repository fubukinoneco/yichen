from __future__ import annotations

import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys

import pytest


ROOT = Path(__file__).resolve().parents[2]
TOOLS = ROOT / "tools/release"
sys.path.insert(0, str(TOOLS))
import release_source_inputs as source
import verify_internal_maintenance as gate
from tests.release.fixtures.maintenance_gate_v2 import (add_sealed_inputs, frozen_inputs, stdout_fixture,
                                                        write_inert_receipt, write_observations)


def test_source_export_runs_only_one_child_and_binds_the_actual_source_inventory(tmp_path, monkeypatch):
    root = tmp_path / "tree"
    root.mkdir()
    raw = b'{"version":"0.1.4"}'
    (root / "package.json").write_bytes(raw)
    path = tmp_path / "export-receipt.json"
    source.write_new_json(path, {"kind": "d05_local_snapshot_receipt", "plan_sha256": "1" * 64,
                                "publication_authorized": False, "git_created": False, "uploaded": False,
                                "files": [{"path": "package.json", "size_bytes": len(raw),
                                           "sha256": hashlib.sha256(raw).hexdigest()}]})
    export = (path, source.digest_file(path))
    assert source.selected("tools/release/verify_internal_maintenance.py")
    assert source.selected("tools/release/verify_internal_release_fresh.py")
    monkeypatch.setattr(gate, "_ntfs_required", lambda path: None)
    calls = []

    def inert_child(evidence, label, args, allowed, *, temporary_directory):
        calls.append(args)
        assert label == gate.LABEL and allowed == {0}
        assert temporary_directory.parent == evidence and temporary_directory.is_dir()
        return write_observations(evidence)

    monkeypatch.setattr(gate, "run_step", inert_child)
    frozen = source.snapshot(root, source_export=export)
    evidence = root / ".validation/gate"
    report = gate.execute_v2(evidence, export, root=root)
    proof = gate.verify_receipt(evidence / "receipt.json", frozen, root=root)
    assert report["status"] == "passed"
    assert proof["source_inputs_sha256"] == frozen["inputs_sha256"]
    assert calls == [["cargo", "test", "-p", "yichen-maintenance", "--lib", "--locked", "--offline", "internal_", "--", "--format", "pretty"]]
    with pytest.raises(FileExistsError):
        gate.execute_v2(evidence, export, root=root)


@pytest.mark.parametrize("failure", ["source_changed", "child_failed", "no_tests"])
def test_failed_or_inconclusive_run_never_yields_a_pass(tmp_path, monkeypatch, failure):
    evidence = tmp_path / ".validation/failed"
    state = frozen_inputs()
    monkeypatch.setattr(gate, "_ntfs_required", lambda path: None)
    monkeypatch.setattr(gate, "snapshot", lambda *_a, **_kw: state)

    def inert_child(path, *_args, **_kwargs):
        nonlocal state
        result = write_observations(path)
        if failure == "source_changed":
            state = frozen_inputs(b"changed while testing")
        elif failure == "child_failed":
            raise gate.StepObservationFailure("child failed", {**result, "natural_exit_code": 7})
        else:
            (path / f"{gate.LABEL}.stdout.log").write_bytes(stdout_fixture(()))
        return result

    monkeypatch.setattr(gate, "run_step", inert_child)
    with pytest.raises(ValueError):
        gate.execute_v2(evidence, root=tmp_path)
    value = source.read_json(evidence / "receipt.json")
    assert value["status"] == "HOLD_failed_or_unknown_no_replay"
    with pytest.raises(ValueError, match="v2_pass_required"):
        gate.verify_receipt(evidence / "receipt.json", state, root=tmp_path)


@pytest.mark.parametrize("raw", [stdout_fixture(()), stdout_fixture(gate.V2_REQUIRED[:-1]),
                                  stdout_fixture((*gate.V2_REQUIRED, gate.V2_REQUIRED[-1])),
                                  stdout_fixture().replace(b"0 ignored", b"1 ignored"),
                                  stdout_fixture().replace(b"0 failed", b"1 failed"),
                                  stdout_fixture().replace(b"test result:", b"fake result:")])
def test_native_summary_and_exact_names_are_required(raw):
    with pytest.raises(ValueError, match="required_native_tests_not_executed"):
        gate._native_passes(raw)


@pytest.mark.parametrize("case", ["ten", "wrong_module", "wrong_total", "nonzero_failure"])
def test_historical_execution_parses_actual_counts_and_qualified_names(tmp_path, monkeypatch, case):
    names = [f"transaction::activation_tests::{name}" for name in gate.REQUIRED]
    names.extend(f"extra::internal_case_{number}" for number in range(7))
    if case == "wrong_module":
        names[0] = "other::" + gate.REQUIRED[0]
    if case != "ten":
        names.pop()
    raw = stdout_fixture(names)
    if case == "wrong_total":
        raw = raw.replace(b"9 passed", b"8 passed")
    if case == "nonzero_failure":
        raw = raw.replace(b"0 failed", b"1 failed")

    def inert_child(evidence, label, command, expected):
        (evidence / f"{label}.stdout.log").write_bytes(raw)
        return {"natural_exit_code": 0}

    evidence = tmp_path / "historical"
    monkeypatch.setattr(gate, "owned", lambda path, _: path)
    monkeypatch.setattr(gate, "run_step", inert_child)
    if case == "ten":
        gate.execute(evidence)
        assert source.read_json(evidence / "receipt.json")["status"] == "passed"
    else:
        with pytest.raises(ValueError, match="required_native_tests_not_executed"):
            gate.execute(evidence)
        assert source.read_json(evidence / "receipt.json")["status"] == "HOLD_failed_or_unknown_no_replay"


def test_new_split_requires_its_own_transaction_tests_without_invalidating_historical_receipts():
    historical = gate._required({"files": []})
    split = gate._required({"files": [{"path": gate.MODEL_LOCK}]})
    assert historical == gate.V2_REQUIRED
    assert gate._native_passes(stdout_fixture(historical), historical) == len(historical)
    for name in gate.SPLIT_MODEL_REQUIRED:
        with pytest.raises(ValueError, match="required_native_tests_not_executed"):
            gate._native_passes(stdout_fixture([row for row in split if row != name]), split)
    assert gate._native_passes(stdout_fixture(split), split) == len(split)


def test_manual_deletion_requires_actual_backup_cases_only_when_shipped():
    assert source.selected(gate.MANUAL_BACKUP)
    required = gate._required({"files": [{"path": gate.MANUAL_BACKUP}]})
    assert required == gate.V2_REQUIRED + gate.MANUAL_REQUIRED
    assert len(gate.MANUAL_REQUIRED) >= 6
    assert gate._native_passes(stdout_fixture(required), required) == len(required)
    for name in gate.MANUAL_REQUIRED:
        with pytest.raises(ValueError, match="required_native_tests_not_executed"):
            gate._native_passes(stdout_fixture([row for row in required if row != name]), required)
    assert gate._required({"files": [{"path": gate.MANUAL_BACKUP, "deleted": True}]}) == gate.V2_REQUIRED


def test_rolling_gate_requires_each_native_case_and_seals_the_wire_tools():
    required = gate._required({"files": [{"path": gate.ROLLING_GATE}]})
    assert gate.ROLLING_GATE in source.ROLLING_INPUTS
    assert {"tools/release/collect-online-rehearsal.py", "tools/release/release_online_handoff.py",
            "tools/release/release_online_upgrade.py"} <= set(source.ROLLING_INPUTS)
    assert all(source.selected(path) for path in source.ROLLING_INPUTS)
    assert required == gate.V2_REQUIRED + gate.ROLLING_REQUIRED
    assert "updates::network::tests::torn_preference_does_not_block_a_new_save_or_damage_the_other_installation" in required
    assert "updates::network::tests::system_proxy_never_silently_bypasses_automatic_configuration" in required
    assert any("::system_proxy_uses_https_mapping_and_no_proxy" in name for name in required)
    assert any("::release_client_uses_the_stored_proxy" in name for name in required)
    assert any("::signed_older_latest_is_no_signed_successor" in name for name in required)
    assert any("::release_request_distinguishes_timeout_before_headers" in name for name in required)
    assert sum("::installer_setup_recovery_" in name for name in required) >= 6
    assert any("::internal_rolling_delta_setup_026_to_027_to_028" in name for name in required)
    assert any(name.endswith("::internal_rolling_setup_q1_direct_to_026_without_a25") for name in required)
    assert any(name.endswith("::internal_rolling_setup_a07_root_retires_022_then_q1_direct_to_026") for name in required)
    assert any(name.endswith("::internal_rolling_setup_a25_direct_to_026") for name in required)
    assert sum("::cold_privacy_" in name for name in required) >= 4
    assert any("::local_setup_026_requires_both_separate_reviews" in name for name in required)
    assert any("::setup_026_retained_public_listing" in name for name in required)
    assert any("::setup_026_repair_has_no_remote_lookup" in name for name in required)
    assert any("retries_a_torn_data_volume_stage" in name for name in required)
    assert any("rotates_two_full_slots_after_committed_retention_warning" in name for name in required)
    assert gate._native_passes(stdout_fixture(required), required) == len(required)
    for name in gate.ROLLING_REQUIRED:
        with pytest.raises(ValueError, match="required_native_tests_not_executed"):
            gate._native_passes(stdout_fixture([row for row in required if row != name]), required)
    assert gate._required({"files": [{"path": gate.ROLLING_GATE, "deleted": True}]}) == gate.V2_REQUIRED


@pytest.mark.parametrize("mutation,code", [("old", "v2_pass_required"), ("missing", "receipt_required"),
    ("changed_source", "source_inputs_mismatch"), ("edited_log", "stdout_changed"),
    ("edited_exit", "child_exit_unproved"), ("wrong_manifest_seal", "source_inputs_not_sealed")])
def test_packager_rejects_stale_missing_or_detached_evidence(tmp_path, mutation, code):
    root = tmp_path / "candidate"
    root.mkdir()
    frozen = frozen_inputs()
    manifest = {"schema_version": 2, "package_profile": "internal", "temporary_auth_bypass_capable": False,
                "build_id": "a" * 64, "activation": {"startup_protocol": 2}, "program_files": []}
    add_sealed_inputs(root, manifest, frozen_inputs(b"different") if mutation == "changed_source" else frozen)
    manifest_path = root / "yichen-release-manifest.json"
    source.write_new_json(manifest_path, manifest)
    receipt = write_inert_receipt(tmp_path, frozen)
    if mutation == "old":
        value = source.read_json(receipt)
        receipt.write_text(json.dumps({**value, "schema_version": 1, "required_tests": gate.REQUIRED}))
    elif mutation == "missing":
        receipt = None
    elif mutation == "edited_log":
        (receipt.parent / f"{gate.LABEL}.stdout.log").write_bytes(stdout_fixture() + b"edited\n")
    elif mutation == "edited_exit":
        path = receipt.parent / f"{gate.LABEL}.exit.json"
        path.write_text(json.dumps({**source.read_json(path), "natural_exit_code": 42}))
    elif mutation == "wrong_manifest_seal":
        path = root / "release-source-inputs.json"
        path.write_text(json.dumps(frozen_inputs(b"post-seal edit")))
    with pytest.raises(ValueError, match=code):
        gate.verify_candidate_receipt(receipt, root, root=tmp_path)


@pytest.mark.skipif(sys.platform != "win32" or not shutil.which("pwsh"), reason="requires Windows PowerShell 7")
def test_direct_installer_refuses_missing_receipt_before_writing_or_invoking_a_compiler(tmp_path):
    root = tmp_path / "checkout"
    release = root / "tools/release"
    release.mkdir(parents=True)
    script = release / "build-windows-test-installer.ps1"
    shutil.copyfile(TOOLS / script.name, script)
    build = root / "build"
    candidate = build / "inert-candidate"
    candidate.mkdir(parents=True)
    compiler = build / "inert-compiler.exe"
    compiler.write_bytes(b"not executable")
    output = build / "Never-compiled.exe"
    result = subprocess.run(["pwsh", "-NoProfile", "-NonInteractive", "-File", str(script), "-PackageProfile", "internal",
                             "-CandidateRoot", str(candidate), "-CompilerPath", str(compiler), "-OutputExe", str(output)],
                            cwd=root, capture_output=True, check=False)
    assert result.returncode != 0
    assert b"require -MaintenanceGateReceipt" in result.stderr
    assert {path.name for path in build.iterdir()} == {compiler.name, candidate.name}
