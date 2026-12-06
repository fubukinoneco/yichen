"""Focused source/provenance/publication refusals without installation or user state."""
from copy import deepcopy
import gzip
import importlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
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
                 "tools/release/stage-managed-maintenance.ps1", "tools/release/stage_sovits_bundled_wheels.py",
                 "tools/release/prepare_sovits_managed_lock.py", "tools/release/prepare_sovits_dependency_candidate.py",
                 "tools/release/prepare_sovits_source_wheels.py",
                 "tools/architecture/read-ts-persistence-version.mjs", "tools/release/check-release-purity.ps1",
                 "tools/powershell/native-cpu-dependency-policy.ps1", "tools/frontend/stable-build-output.mjs"):
        assert source.selected(name), name
    for name in (".validation/anything.json", "var/config.json", "vendor/weights.bin",
                 "var/build-tools/sovits-publisher-a04/wheelhouse/jieba-0.42.1-py3-none-any.whl",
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


def test_windows_release_builds_and_stages_from_one_cargo_target():
    builder = (ROOT / "tools/release/build-windows-test-candidate.ps1").read_text(encoding="utf-8")
    assert "$cargoTargetRoot = Join-Path $projectRoot 'target'" in builder
    assert "$releaseBinRoot = Join-Path $cargoTargetRoot 'release'" in builder
    for package, variable, executable in (
        ("yichen-desktop", "desktopExecutable", "yichen-desktop.exe"),
        ("yichen-maintenance", "maintenanceExecutable", "yichen-updater.exe"),
        ("yichen-data-chart-renderer", "dataChartExecutable", "yichen-data-chart-renderer.exe"),
    ):
        commands = [line.split() for line in builder.splitlines()
                    if f"& cargo build -p {package} " in line]
        assert len(commands) == 1
        args = commands[0]
        assert args.count("--target-dir") == 1 and args[args.index("--target-dir") + 1] == "$cargoTargetRoot"
        assert "--message-format=json-render-diagnostics" in args
        assert f'${variable} = Join-Path $releaseBinRoot "{executable}"' in builder
        assert f"Assert-CargoReleaseExecutable $artifacts ${variable}" in builder


@pytest.mark.skipif(os.name != "nt" or not shutil.which("pwsh"), reason="Windows release builder")
def test_windows_release_rejects_a_stale_staging_path_even_when_cargo_succeeded():
    # Evaluate only the validator, not the builder. Cargo may report a cached (fresh) executable.
    command = r"""
    $ErrorActionPreference = 'Stop'
    Set-StrictMode -Version Latest
    $errors = $null
    $ast = [Management.Automation.Language.Parser]::ParseFile(
        (Resolve-Path 'tools/release/build-windows-test-candidate.ps1'), [ref]$null, [ref]$errors)
    if ($errors.Count) { throw $errors[0] }
    $func = $ast.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and
        $n.Name -eq 'Assert-CargoReleaseExecutable' }, $true)
    . ([scriptblock]::Create($func.Extent.Text))
    $expected = 'I:\q\target\release\yichen-updater.exe'
    $artifact = @{ reason='compiler-artifact'; target=@{name='yichen-updater';kind=@('bin')};
                   executable=$expected; fresh=$true }
    $other = '{"reason":"build-finished","success":true}'
    $noise = @('native tool status', '{not a cargo message}', '{"status":"ready"}', '')
    $good = $artifact | ConvertTo-Json -Compress
    Assert-CargoReleaseExecutable ($noise + @($good, $other)) $expected
    $artifact.executable = '\\?\' + $expected
    Assert-CargoReleaseExecutable @(($artifact | ConvertTo-Json -Compress)) $expected
    $checks = 0
    $artifact.executable = 'I:\q\target\x86_64-pc-windows-msvc\release\yichen-updater.exe'
    foreach ($case in @(@{lines=($noise + @($other))}, @{lines=@($good, $good)},
                        @{lines=@(($artifact | ConvertTo-Json -Compress))})) {
        try { Assert-CargoReleaseExecutable $case.lines $expected }
        catch { if ($_.Exception.Message -notmatch '^(Cargo reported|Expected one Cargo)') { throw }; $checks++ }
    }
    if ($checks -ne 3) { throw "accepted an unbound executable" }
    """
    result = subprocess.run(["pwsh", "-NoProfile", "-NonInteractive", "-Command", command],
                            cwd=ROOT, capture_output=True, text=True, timeout=30)
    assert result.returncode == 0, result.stderr


def test_a13_preview_explains_contract_refusal_without_changing_the_outcome():
    release = ROOT / "tools/release"
    wrapper = (release / "windows-test-installer.nsi").read_text(encoding="utf-8")
    contract = (release / "windows-test-installer-contract.nsh").read_text(encoding="utf-8")
    preview = wrapper.split("Function PreparePreview\n", 1)[1].split("FunctionEnd", 1)[0]
    assert ('!insertmacro DiagnosticHelper "update_preview_helper" "$R8"\n'
            '  StrCmp $HelperExit "0" 0 preview_helper_failed') in preview
    special = preview.split("\npreview_helper_failed:\n", 1)[1].split("\npreview_command_invalid:", 1)[0]
    assert 'StrCmpS $DiagnosticCodeSource "helper" 0 preview_failed' in special
    assert 'StrCmpS $DiagnosticCode "maintenance.local_021_to_022_contract_not_reviewed" 0 preview_failed' in special
    assert 'StrCpy $ResultDetailText $R8 640' in special and "保留原安装和数据" in special
    assert special.rstrip().endswith("Return")
    assert not re.search(r"(?m)^\s*(?:Call|Goto|SetErrorLevel|StrCpy \$(?:UpdateConfirmed|PreviewReady|ResultExit))\b", special)
    recording = contract.split("Function RecordHelperDiagnostic\n", 1)[1].split("FunctionEnd", 1)[0]
    assert ('StrCmpS $DiagnosticStage "update_preview_helper" diagnostic_helper_classify\n'
            '  StrCmp $DiagnosticHandle "0" diagnostic_helper_done') in recording
    assert 'diagnostic_helper_record:\n  StrCmp $DiagnosticHandle "0" diagnostic_helper_done' in recording


def test_nsis_checks_apply_transport_before_exposing_interactive_approval():
    release = ROOT / "tools/release"
    wrapper = (release / "windows-test-installer.nsi").read_text(encoding="utf-8")
    preview = wrapper.split("Function PreparePreview\n", 1)[1].split("FunctionEnd", 1)[0]
    page = wrapper.split("Function UpdateConfirmationPage\n", 1)[1].split("FunctionEnd", 1)[0]
    consent = wrapper.split("Function UpdateConfirmationPageLeave\n", 1)[1].split("FunctionEnd", 1)[0]
    preflight = wrapper.split("Function IsPreviewedUpdateCommandBounded\n", 1)[1].split("FunctionEnd", 1)[0]
    silent, apply = wrapper.split("\nupdate_existing:\n", 1)[1].split("\nupdate_confirm_check:\n", 1)
    apply = apply.split("\n  Call RunHelper\n", 1)[0]

    assert ('Call ReadRetentionOffer\n  Pop $0\n  StrCmpS $0 "true" 0 preview_invalid\n'
            '  IfSilent preview_transport_ready\n  Call IsPreviewedUpdateCommandBounded\n'
            '  Pop $0\n  StrCmpS $0 "true" 0 preview_update_command_invalid\n'
            'preview_transport_ready:\n  StrCpy $PreviewReady "1"') in preview
    assert 'preview_update_command_invalid:\n  Call SetUpdateTransportFailure\n  Return' in preview
    assert 'StrCmp $PreviewReady "1" +2\n  Abort' in page.split("nsDialogs::Create", 1)[0]
    assert 'Call BuildUpdateCommand' in preflight
    assert not re.search(r"Confirmed|MessageBox|RunHelper", preflight)
    assert 'IDYES retention_confirmed' in consent and 'IDYES retention_p17_confirmed' in consent
    assert ('IfSilent 0 update_confirm_check\n  Call PreparePreview\n'
            '  StrCmp $PreviewReady "1" 0 operation_done\n'
            '  StrCmpS $PreviewRetentionRequired "0" 0 update_retention_unconfirmed\n'
            '  StrCmp $SilentConfirmed "1" 0 operation_done') in silent
    assert ('StrCmp $UpdateConfirmed "1" 0 operation_done\n  Call BuildUpdateCommand') in apply
    assert ('StrCmpS $ConfirmedRetentionDigest $PreviewRetentionDigest 0 update_retention_unconfirmed\n'
            '  StrCpy $HelperCommand \'$HelperCommand${INSTALLER_REPLACE_RETAINED_BACKUP_ARG}$ConfirmedRetentionDigest\'') in apply
    assert ('StrCmpS $ConfirmedP17WaiverDigest $ConfirmedRetentionDigest 0 update_retention_unconfirmed\n'
            '  StrCpy $HelperCommand \'$HelperCommand${INSTALLER_WAIVE_P17_RECOVERY_ARG}$ConfirmedP17WaiverDigest\'') in apply
    assert ('Call IsBoundedCommand\n  Pop $0\n  StrCmpS $0 "true" 0 update_transport_failed') in apply
    assert 'update_transport_failed:\n  Call SetUpdateTransportFailure\n  Goto operation_done' in wrapper
    failure = wrapper.split("Function SetUpdateTransportFailure\n", 1)[1].split("FunctionEnd", 1)[0]
    assert 'StrCpy $ResultError "installer.maintenance_command_invalid"' in failure
    assert "不要移动原安装" in failure


def test_nsis_apply_transport_counts_actual_archive_paths_and_both_digest_arguments():
    release = ROOT / "tools/release"
    wrapper = (release / "windows-test-installer.nsi").read_text(encoding="utf-8")
    contract = (release / "windows-test-installer-contract.nsh").read_text(encoding="utf-8")
    builder = wrapper.split("Function BuildUpdateCommand\n", 1)[1].split("FunctionEnd", 1)[0]
    preflight = wrapper.split("Function IsPreviewedUpdateCommandBounded\n", 1)[1].split("FunctionEnd", 1)[0]
    assert 'StrCmp $BackupRoot "" 0 update_full_tree_source' in builder
    archive, full_tree = re.findall(r"StrCpy \$HelperCommand '([^']+ installer-update [^']+)'", builder)
    preview = re.search(r"StrCpy \$HelperCommand '([^']+ installer-preview [^']+)'", wrapper)[1]
    archive_suffix = re.search(r"StrCpy \$HelperCommand '\$HelperCommand( --archive-staging-root [^']+)'", wrapper)[1]
    backup_suffix = re.search(r"StrCpy \$HelperCommand '\$HelperCommand( --backup-root [^']+)'", builder)[1]
    progress = re.search(r'StrCpy \$HelperProgressPath "([^"]+)"', builder)[1]

    replace, waive = re.findall(r'^!define INSTALLER_(?:REPLACE_RETAINED_BACKUP|WAIVE_P17_RECOVERY)_ARG "([^"]+)"',
                               contract, re.M)
    assert (replace, waive) == (" --replace-retained-backup ", " --waive-p17-recovery ")
    assert ('StrCpy $0 "0"\n  StrCmpS $PreviewRetentionRequired "1" 0 preview_suffix_ready\n'
            '  StrLen $0 "${INSTALLER_REPLACE_RETAINED_BACKUP_ARG}"\n  StrLen $1 $PreviewRetentionDigest\n'
            '  IntOp $0 $0 + $1\n  StrCmpS $PreviewP17RecoveryRisk "1" 0 preview_suffix_ready\n'
            '  StrLen $2 "${INSTALLER_WAIVE_P17_RECOVERY_ARG}"\n  IntOp $0 $0 + $2\n'
            '  IntOp $0 $0 + $1\npreview_suffix_ready:\n  Push $0\n  Call IsBoundedCommandWithSuffix') in preflight
    assert ('StrLen $R1 $HelperCommand\n  IntOp $R0 $R0 + $R1\n  IntOp $R1 ${NSIS_MAX_STRLEN} - 1\n'
            '  IntCmp $R0 $R1 command_invalid command_valid command_invalid') in contract
    offer = contract.split("Function ReadRetentionOffer\n", 1)[1].split("FunctionEnd", 1)[0]
    assert ('Push $PreviewRetentionDigest\n  Call IsDigest\n  Pop $0\n'
            '  StrCmpS $0 "true" 0 retention_offer_invalid') in offer
    digest_width = int(re.search(r'StrCmp \$R1 "(\d+)" 0 digest_invalid', contract)[1])

    plugin = r"I:\short tmp" + "\\" + "t" * 44
    paths = {
        "PLUGINSDIR": plugin,
        "PreviewNumber": "1",
        "QuotedUpdateRoot": r"I:\owned",
        "QuotedReceiptPath": plugin + r"\installer-preview-12345-12345678-1.json",
        "QuotedResultPath": plugin + r"\installer-result-12345-12345678-11.json",
        "PreviewUI": plugin + r"\preview-1.ini",
        "ResultUI": plugin + r"\result-1.ini",
        "QuotedBackupRoot": r"I:\external backup",
        "PAYLOAD_PROGRAM_DESCRIPTOR_SHA256": "f" * 64,
    }

    def expand(template):
        return re.sub(r"\$\{?(\w+)\}?", lambda var: paths[var[1]], template)

    paths["HelperProgressPath"] = expand(progress)

    def width(template, media_tail=0, *, retention=False, p17=False):
        paths["QuotedArchiveAssetRoot"] = r"I:\media" + ("\\" + "m" * media_tail if media_tail else "")
        return (len(expand(template)) + (len(replace) + digest_width if retention else 0)
                + (len(waive) + digest_width if p17 else 0))

    archive += archive_suffix
    limit = 1022
    assert width(preview + archive_suffix, 180) == 827 < limit
    assert width(archive, 180) == 1006 < limit < 1097 == width(archive, 180, retention=True)
    assert width(archive, 19, retention=True, p17=True) == limit
    assert width(archive, 20, retention=True) < limit
    assert width(archive, 20, retention=True, p17=True) == limit + 1
    assert width(full_tree) < width(full_tree + backup_suffix) < limit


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
