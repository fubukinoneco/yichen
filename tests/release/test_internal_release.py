"""Focused source/provenance/publication refusals without installation or user state."""
from copy import deepcopy
import gzip
import importlib
import json
import os
from pathlib import Path
import re
import sys

import pytest


ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools/release"))
source = importlib.import_module("release_source_inputs")
publisher = importlib.import_module("publish_internal_release")


def test_source_scope_contains_build_inputs_but_not_private_state_vendor_or_validation():
    for name in ("Cargo.lock", "package-lock.json", "apps/yichen-desktop/src-tauri/src/lib.rs",
                 "core/beichen_hub/sidecar.py", "tools/sidecar/beichen-sidecar.spec",
                 "tools/release/stage-windows-ocr-runtime.ps1", "architecture/release_schema_matrix.json",
                 "tools/architecture/read-ts-persistence-version.mjs", "tools/release/check-release-purity.ps1",
                 "tools/powershell/native-cpu-dependency-policy.ps1", "tools/frontend/stable-build-output.mjs"):
        assert source.selected(name), name
    for name in (".validation/anything.json", "var/config.json", "vendor/weights.bin",
                 "apps/yichen-maintenance/yichen-full-rollback-123/program/partial.exe",
                 "crates/yichen-file-native/.yichen-copied-dacl-test-123/private.json",
                 "core/beichen_hub/runtime_state/person.json", "core/beichen_hub/.env",
                 "core/llm_core/local_deploy/models/private.bin", "tools/verify/native-session.mjs",
                 "tools/release/verify-internal-release-update.mjs", "tools/verify/internal-release-owner-readback.mjs",
                 "tools/architecture/unrelated-private-experiment.mjs"):
        assert not source.selected(name), name


def test_resource_data_name_matches_shared_save_contract_without_a_maintenance_dependency():
    pattern = r'const RESOURCE_DATA_DIRECTORY:\s*&str\s*=\s*"([^"]+)";'
    contract = re.search(pattern, (ROOT / "crates/yichen-contracts/src/system_file_picker.rs").read_text(encoding="utf-8"))
    maintenance = re.search(pattern, (ROOT / "apps/yichen-maintenance/src/tree.rs").read_text(encoding="utf-8"))
    assert contract and maintenance
    assert contract[1] == maintenance[1] == "resource-data"
    for name in ("resource-data/user.xlsx", "core/resource-data/ordinary.json",
                 "apps/yichen-desktop/RESOURCE-DATA/ordinary.txt", "tools/runtime/resource-data/build.py",
                 "core/resource-data./ordinary.json", "core/resource-data /ordinary.json"):
        assert not source.selected(name), name
    assert source.selected("apps/yichen-desktop/src-tauri/src/system_file_picker.rs")


def test_resource_data_guarded_powershell_entries_parse_without_execution():
    import shutil
    import subprocess
    paths = [ROOT / "tools/release" / name for name in (
        "build-windows-test-candidate.ps1", "build-windows-test-installer.ps1",
        "check-release-purity.ps1", "release-target-safety.ps1", "clean-source-worktree.ps1")]
    literals = ",".join("'" + str(path).replace("'", "''") + "'" for path in paths)
    command = (f"$paths=@({literals}); foreach($path in $paths) {{ $tokens=$null; $issues=$null; "
               "[void][System.Management.Automation.Language.Parser]::ParseFile($path,[ref]$tokens,[ref]$issues); "
               "if($issues.Count) { $issues | ForEach-Object { [Console]::Error.WriteLine($_.Message) }; exit 1 } }")
    result = subprocess.run([shutil.which("pwsh") or "pwsh", "-NoProfile", "-Command", command],
        capture_output=True, text=True, encoding="utf-8", errors="replace", check=False)
    assert result.returncode == 0, result.stderr


def test_all_first_party_product_versions_match_the_internal_release():
    current = source.read_json(ROOT / "package.json")["version"]
    source.check_version(ROOT, current)
    with pytest.raises(ValueError, match="version_mismatch"):
        source.check_version(ROOT, source.bump_release_version(current, "internal"))


def test_snapshot_captures_untracked_edits_deletions_and_never_private_files(tmp_path, monkeypatch):
    (tmp_path / "core").mkdir()
    file = tmp_path / "core/untracked.py"
    file.write_text("value = 1\n", encoding="utf-8")
    def git(arguments, **_):
        class Result:
            stdout = (str(tmp_path).encode("utf-8") if arguments[-1] == "--show-toplevel" else
                      b"a" * 40 if arguments[-1] == "HEAD" else b"core/untracked.py\0core/deleted.py\0var/secret.json\0")
        return Result()
    monkeypatch.setattr(source.subprocess, "run", git)
    before = source.snapshot(tmp_path)
    assert {row["path"] for row in before["files"]} == {"core/untracked.py", "core/deleted.py"}
    assert next(row for row in before["files"] if row["path"] == "core/deleted.py")["deleted"] is True
    file.write_text("value = 2\n", encoding="utf-8")
    assert source.snapshot(tmp_path)["inputs_sha256"] != before["inputs_sha256"]


def reports():
    build, probe = "a" * 64, "c" * 64
    manifest = {"package_profile": "internal", "release_channel": "internal", "release_role": "baseline",
        "distribution": "portable-release", "temporary_auth_bypass_capable": False, "build_id": build,
        "version": "0.2.0", "activation": {"validated_from_build_ids": []}}
    compiled = {"status": "compiled_not_runtime_accepted", "build_id": build, "package_profile": "internal",
        "fresh_only": True, "publisher_signature_claimed": False, "sha256": "b" * 64}
    fresh = {"kind": "internal_release_fresh_acceptance", "status": "passed", "build_id": build,
        "installer_sha256": compiled["sha256"], "manifest_sha256": "d" * 64, "application_starts": 0, "old_data_inherited": False,
        "steps": [{"name": name, "natural_exit_code": code} for name, code in
                  (("fresh-install", 0), ("existing-target-refusal", 2), ("installed-inventory", 0))]}
    update = {"kind": "internal_release_same_schema_update", "status": "passed", "input_installer": "probe.exe",
        "seals": {"baseline_build": build, "baseline_manifest_sha256": fresh["manifest_sha256"], "candidate_build": probe},
        "commit": {"current_build_id": build, "candidate_build_id": probe, "active_build_id": probe},
        "transaction_proof": {"phase": "activated_without_data_migration", "data_snapshot_unchanged": True},
        "counters": {"original_update_attempts": 1}, "baseline_natural_exit": {"code": 0, "signal": None},
        "probe_natural_exit": {"status": "exited", "natural_exit_code": 0},
        "processes": [{"executable": "probe.exe", "exit": {"code": 0, "signal": None}}],
        "backup_readback": {"old-data": {"files": 3}, "old-program": {"files": 7}},
        "baseline_application_version": "0.2.0", "probe_application_version": "0.2.0", "code_payload_changed": False,
        "application_version_transition_validated": False,
        "owner_readback": {stage: {"status": "passed", "kind": "internal_release_owner_readback", "version": 1,
            "phase": f"{stage}_upgrade", "owner_response_artifact": f"owner-{stage}.json"} for stage in ("before", "after")}}
    recovery = {"kind": "internal_maintenance_synthetic_gate", "status": "passed", "required_tests": publisher.REQUIRED,
        "process": {"natural_exit_code": 0}}
    return manifest, compiled, fresh, update, recovery


def test_publisher_accepts_only_the_explicit_limited_evidence_shape():
    publisher.validate_reports(*reports())
    assert publisher.LIMITS["future_application_version_upgrade_validated"] is False
    assert publisher.LIMITS["code_payload_changed"] is False


@pytest.mark.parametrize("mutation", ["test", "old_source", "probe", "no_fresh", "no_update", "wrong_build",
    "unknown_exit", "boolean_exit", "empty_data", "missing_owner", "no_recovery", "fake_new_version", "fake_code_change"])
def test_publication_refuses_missing_or_overstated_evidence(mutation):
    manifest, compiled, fresh, update, recovery = deepcopy(reports())
    if mutation == "test": manifest["package_profile"] = "test"
    elif mutation == "old_source": manifest["activation"]["validated_from_build_ids"] = ["f" * 64]
    elif mutation == "probe": manifest["release_role"] = "upgrade_probe"
    elif mutation == "no_fresh": fresh["steps"] = []
    elif mutation == "no_update": update["status"] = "HOLD"
    elif mutation == "wrong_build": update["commit"]["active_build_id"] = "f" * 64
    elif mutation == "unknown_exit": update["probe_natural_exit"] = {}
    elif mutation == "boolean_exit": update["probe_natural_exit"]["natural_exit_code"] = False
    elif mutation == "empty_data": update["backup_readback"]["old-data"]["files"] = 0
    elif mutation == "missing_owner": update["owner_readback"].pop("after")
    elif mutation == "no_recovery": recovery["status"] = "failed"
    elif mutation == "fake_new_version": update["probe_application_version"] = "0.2.1"
    elif mutation == "fake_code_change": update["code_payload_changed"] = True
    with pytest.raises(ValueError):
        publisher.validate_reports(manifest, compiled, fresh, update, recovery)


def deferred_a07_publication():
    old = source.read_json(ROOT / "apps/yichen-maintenance/tests/fixtures/a07/yichen-release-manifest.json")
    archived = ROOT / "apps/yichen-maintenance/tests/fixtures/a08-20261104/yichen-release-manifest.json.gz"
    with gzip.open(archived, "rt", encoding="utf-8") as stream:
        target = json.load(stream)
    scope = "a07_empty_meme_catalog_schema_0_to_1"
    sha = "c" * 64
    journal = {"program_only_validation": {"scope": "whole_release_program_only_deferred_empty_meme_initialization",
        "data_snapshot_unchanged": True, "owner_contracts_unchanged": False, "authenticated_owner_readback_performed": False},
        "read_only_inspection": {"schema_version": 1, "read_only": True, "supported": True, "block_reasons": [],
            "deferred_empty_meme_initialization": {"schema_version": 1, "scope": scope, "source_build_id": old["build_id"],
                "source_schema_version": 0, "target_schema_version": 1, "supported": True, "block_reasons": [],
                "identity_catalog": {"path": "identities/catalog.json", "size_bytes": 64, "sha256": sha},
                "libraries": [{"status": "empty_unversioned", "person_id": "test_person",
                    "path": "sidecars/beichen/test_person/meme_library/catalog.sqlite3", "schema_version": 0,
                    "item_count": 0, "item_tag_count": 0, "size_bytes": 4096, "sha256": sha}]}}}
    update = {"persistent_catalog": {"transition_scope": scope, "source_target_equal": False}}
    return old, target, journal, update, "12fba956c40534cbd0499a8e787952cb6f9b3e7cff74d9062e721b656fe86737"


def test_publisher_does_not_reopen_archived_a07_and_accepts_current_same_contract():
    values = deferred_a07_publication()
    with pytest.raises(ValueError, match="release.exact_source_owner_transition_required"):
        publisher.validate_owner_transition(*values)
    _, old, _, _, _ = values
    old["maintenance"]["persistent_owner_catalog"] = source.read_json(ROOT / "architecture/persistent_owner_catalog.json")
    target = deepcopy(old)
    target["version"] = "0.1.2"
    journal = {"program_only_validation": {"scope": "whole_release_program_only_no_data_migration",
        "data_snapshot_unchanged": True, "owner_contracts_unchanged": True, "authenticated_owner_readback_performed": False}}
    update = {"persistent_catalog": {"transition_scope": "same_contract", "source_target_equal": True}}
    assert publisher.validate_owner_transition(old, target, journal, update, "d" * 64) == "same_contract"


@pytest.mark.parametrize("mutation", ["build", "manifest", "other-contract", "nonempty", "unbound-target", "unbound-approval-target", "report-scope"])
def test_publisher_cannot_turn_the_a07_exception_into_a_general_metadata_or_nonempty_bypass(mutation):
    old, target, journal, update, manifest_sha = deferred_a07_publication()
    if mutation == "build": old["build_id"] = "d" * 64
    elif mutation == "manifest": manifest_sha = "d" * 64
    elif mutation == "other-contract": target["maintenance"]["design_layout_version"] += 1
    elif mutation == "nonempty": journal["read_only_inspection"]["deferred_empty_meme_initialization"]["libraries"][0]["item_count"] = 1
    elif mutation == "unbound-target":
        next(binding for binding in target["maintenance"]["persistent_owner_catalog"]["source_bindings"]
             if binding["source_id"] == "s0005")["sha256"] = "d" * 64
    elif mutation == "unbound-approval-target":
        next(binding for binding in target["maintenance"]["persistent_owner_catalog"]["source_bindings"]
             if binding["source_id"] == "s0252")["sha256"] = "d" * 64
    else: update["persistent_catalog"]["transition_scope"] = "same_contract"
    with pytest.raises(ValueError, match=r"release\."):
        publisher.validate_owner_transition(old, target, journal, update, manifest_sha)


def test_internal_builder_freezes_before_build_and_rechecks_before_seal():
    builder = (ROOT / "tools/release/build-windows-test-candidate.ps1").read_text(encoding="utf-8")
    assert builder.index("--output $sourceSnapshot") < builder.index("& npm.cmd run frontend:build")
    assert builder.index("--check $sourceSnapshot") < builder.index("& $maintenanceExecutable seal")
    assert "Internal release candidates are create-only" in builder
    assert "if ($PackageProfile -eq 'internal')" in builder
    assert "An internal release must build every first-party program" in builder


def test_nsis_baseline_refuses_update_before_payload_extraction():
    script = (ROOT / "tools/release/windows-test-installer.nsi").read_text(encoding="utf-8")
    initialization = script.split("Function .onInit", 1)[1].split("FunctionEnd", 1)[0]
    assert '!if ${PAYLOAD_FRESH_ONLY} == 1\n  StrCmp $InstallMode "update" invalid_options' in initialization
    assert "PAYLOAD_VERSION" in script and "未声明发布者签名" in script


def test_promoted_native_lifecycle_has_no_private_historical_source_dependency():
    text = (ROOT / "tools/verify/native-session.mjs").read_text(encoding="utf-8")
    assert text.startswith("import assert")
    assert ".validation/r14" not in text
    assert 'new URL("./observe-owned-exit.ps1"' in text
    assert 'systemPowerShell = "pwsh.exe"' in text


@pytest.mark.skipif(os.name != "nt", reason="Windows native journal path spelling")
def test_publisher_accepts_the_same_owned_native_namespace_without_expanding_scope():
    path = ROOT / ".validation" / "synthetic-uncreated-journal.json"
    assert publisher.scoped(Path("\\\\?\\" + str(path)), ".validation") == path
    with pytest.raises(ValueError, match="outside_owned_root"):
        publisher.scoped(Path("\\\\?\\" + str(ROOT / "tools" / "anything.json")), ".validation")
