from __future__ import annotations

import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

import pytest


ROOT = Path(__file__).resolve().parents[2]
POLICY = ROOT / "third_party/webview2/runtime-selection.json"
BUILDER = ROOT / "tools/release/build-windows-test-candidate.ps1"
VERIFIER = ROOT / "tools/release/verify-windows-test-candidate.ps1"
SPEC = importlib.util.spec_from_file_location("selected_webview2_catalog", ROOT / "tools/release/generate-dependency-catalog.py")
GEN = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(GEN)
PWSH = shutil.which("pwsh")


@pytest.fixture
def owned_root():
    with tempfile.TemporaryDirectory(prefix="selected-webview2-", dir=ROOT / ".validation") as directory:
        yield Path(directory).resolve()


@pytest.fixture(autouse=True)
def system_policy(owned_root, monkeypatch):
    authority = owned_root / "system-policy-workspace/third_party/webview2/runtime-selection.json"
    authority.parent.mkdir(parents=True)
    authority.write_text(json.dumps({"schema_version": 1, "platform": "windows-x86_64",
        "distribution_mode": "system_registered", "required_version": "157.0.4341.24", "channel": "beta",
        "acceptance": "local_validation_only", "fixed_distribution_status": "matching_official_archive_not_verified"}), encoding="utf-8")
    monkeypatch.setattr(GEN, "WEBVIEW2_SELECTION_REPOSITORY", authority)
    return authority


def test_system_target_stays_explicit_and_never_claims_a_verified_fixed_distribution(owned_root, system_policy):
    policy = json.loads(system_policy.read_text(encoding="utf-8"))
    assert policy["distribution_mode"] == "system_registered"
    assert policy["required_version"] == "157.0.4341.24"
    assert policy["acceptance"] == "local_validation_only"
    assert policy["fixed_distribution_status"] == "matching_official_archive_not_verified"
    catalog = GEN.generate(owned_root)
    row = next(row for row in catalog["artifacts"] if row["id"] == "webview2-runtime")
    assert row["probe"] == {"kind": "webview2_system_registered", "required_version": policy["required_version"]}
    assert row["version"] == policy["required_version"]
    assert row["packaging_preference"] == "system_registered_local_validation_only"
    assert row["compressed_size_bytes"] is row["archive_sha256"] is row["installed_size_bytes"] is None
    assert (owned_root / GEN.WEBVIEW2_SELECTION).read_bytes() == system_policy.read_bytes()
    assert not (owned_root / GEN.WEBVIEW2_SOURCE).exists()
    assert not (owned_root / GEN.WEBVIEW2).exists()
    assert not (owned_root / GEN.WEBVIEW2_MANIFEST).exists()
    assert any("not a complete bundled Fixed Runtime" in line for line in row["guidance"])
    assert GEN.generate(owned_root, check=True) == catalog


def test_selection_projection_must_match_the_current_build_source_policy(owned_root):
    policy = json.loads(GEN.WEBVIEW2_SELECTION_REPOSITORY.read_text(encoding="utf-8"))
    policy["required_version"] = "158.0.0.1"
    target = owned_root / GEN.WEBVIEW2_SELECTION
    target.parent.mkdir()
    target.write_text(json.dumps(policy), encoding="utf-8")
    with pytest.raises(ValueError, match="webview2_selection_source_mismatch"):
        GEN.generate(owned_root)
    assert not (owned_root / GEN.CATALOG).exists()


@pytest.mark.parametrize("relative", ["runtime/webview2/msedgewebview2.exe", "runtime/webview2-runtime-manifest.json"])
def test_system_mode_rejects_a_stale_fixed_runtime_payload_instead_of_sealing_it_as_selected(owned_root, relative):
    stale = owned_root / relative
    stale.parent.mkdir(parents=True)
    stale.write_bytes(b"synthetic unselected Fixed Runtime, never executed")
    with pytest.raises(ValueError, match="webview2_selection_payload_conflict"):
        GEN.generate(owned_root)
    assert not (owned_root / GEN.CATALOG).exists()


@pytest.mark.skipif(os.name != "nt" or not PWSH, reason="Windows PowerShell 7 is required")
@pytest.mark.parametrize(("profile", "archive", "success", "reason"), [
    ("test", "", True, ""),
    ("official", "", False, "local-validation-only"),
    ("internal", "", False, "local-validation-only"),
    ("test", "not-selected.cab", False, "must not import a Fixed Runtime CAB"),
])
def test_builder_webview2_preflight_requires_no_fixed_cab_for_system_tests_but_blocks_formal_substitution(system_policy, profile, archive, success, reason):
    # Execute only the policy preflight, never the builder/build/stager itself.
    source = BUILDER.read_text(encoding="utf-8")
    fragment = source[source.index("$webview2SelectionPath ="):source.index('$env:PATH = "$resolvedNodeHome;"')]
    project = str(system_policy.parents[2]).replace("'", "''")
    command = f"$ErrorActionPreference='Stop'; Set-StrictMode -Version Latest; $projectRoot='{project}'; $PackageProfile='{profile}'; $WebView2Archive='{archive}'; $WebView2SourceDirectory='';\n" + fragment
    result = subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-Command", command],
        capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=30, check=False)
    assert (result.returncode == 0) is success, result.stderr
    if not success:
        assert reason in result.stderr


def test_builder_preserves_the_complete_stager_only_inside_explicit_bundled_modes():
    source = BUILDER.read_text(encoding="utf-8")
    assert "$webview2Pin.version -ne $webview2Selection.required_version" in source
    start = source.index("[System.IO.File]::Copy($webview2SelectionPath")
    gate = source.index("if ($webview2Bundled)", start)
    stage = source.index("'stage-windows-webview2-runtime.ps1'", gate)
    next_owner = source.index('$candidateExecutable =', stage)
    assert start < gate < stage < next_owner
    assert source[stage:next_owner].rstrip().endswith("}")


def test_current_selection_is_the_exact_microsoft_fixed_candidate_not_system_or_preview():
    policy = json.loads(POLICY.read_text(encoding="utf-8"))
    assert policy["distribution_mode"] == "fixed_version"
    assert policy["required_version"] == "157.0.4341.60" and policy["channel"] == "stable"
    assert policy["acceptance"] == "release_candidate"
    assert policy["fixed_distribution_status"] == "microsoft_fixed_version_runtime_cab"


@pytest.mark.skipif(os.name != "nt" or not PWSH, reason="Windows PowerShell 7 is required")
@pytest.mark.parametrize(("mutation", "reason"), [
    ("", ""),
    ("preview_directory", "must not import a preview browser directory"),
    ("missing_cache", "must be prepared before building"),
    ("missing_notice", "pinned x64 CAB, project cache and packaged notice"),
])
def test_fixed_preflight_uses_the_pinned_cab_cache_not_a_preview_directory(owned_root, mutation, reason):
    workspace = owned_root / "fixed-preflight"
    pin = json.loads(POLICY.with_name("windows-x86_64.json").read_bytes())
    policy = workspace / "third_party/webview2/runtime-selection.json"
    policy.parent.mkdir(parents=True)
    policy.write_bytes(POLICY.read_bytes())
    if mutation == "missing_notice":
        pin["release_notice"] = ""
    policy.with_name("windows-x86_64.json").write_text(json.dumps(pin), encoding="utf-8")
    if mutation != "missing_cache":
        archive = workspace / pin["archive_source"]
        archive.parent.mkdir(parents=True)
        archive.write_bytes(b"synthetic preflight-only bytes, never staged or expanded")
    source = BUILDER.read_text(encoding="utf-8")
    fragment = source[source.index("$webview2SelectionPath ="):source.index('$env:PATH = "$resolvedNodeHome;"')]
    project = str(workspace).replace("'", "''")
    preview = "var/vendor/preview" if mutation == "preview_directory" else ""
    command = (f"$ErrorActionPreference='Stop'; Set-StrictMode -Version Latest; $projectRoot='{project}';"
               f" $PackageProfile='official'; $WebView2Archive=''; $WebView2SourceDirectory='{preview}';\n"
               + fragment + "\n$WebView2Archive")
    result = subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-Command", command],
        capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=30, check=False)
    assert (result.returncode == 0) is (not reason), result.stderr
    if reason:
        assert reason in result.stderr
    else:
        assert Path(result.stdout.strip()) == archive


@pytest.mark.skipif(os.name != "nt" or not PWSH, reason="Windows PowerShell 7 is required")
@pytest.mark.parametrize(("profile", "mutation", "success", "reason"), [
    ("test", "", True, ""), ("internal", "", True, ""),
    ("official", "", False, "not public production distribution"),
    ("internal", "wrong_version", False, "exact internal-testing package"),
    ("internal", "wrong_channel", False, "exact internal-testing package"),
    ("internal", "wrong_acceptance", False, "exact internal-testing package"),
    ("internal", "wrong_source_mode", False, "matching pinned bundled WebView2 source"),
    ("internal", "missing_directory", False, "exact pinned project-owned"),
])
def test_preview_builder_preflight_is_exact_internal_only_and_never_runs_source_programs(owned_root, profile, mutation, success, reason):
    workspace = owned_root / "preview-preflight"
    policy = {"schema_version": 1, "platform": "windows-x86_64", "distribution_mode": "bundled_preview",
        "required_version": "157.0.4341.24", "channel": "beta", "acceptance": "internal_testing"}
    pin = {"version": "157.0.4341.24", "distribution_mode": "bundled_preview", "product": "Microsoft Edge Beta",
        "channel": "beta", "acceptance": "internal_testing", "archive_format": "msi", "source_kind": "installed_version_directory",
        "source_directory": "var/vendor/synthetic-preview", "archive_source": "var/vendor/synthetic-source.msi"}
    if mutation == "wrong_version":
        policy["required_version"] = "158.0.0.1"
    elif mutation == "wrong_channel":
        policy["channel"] = "stable"
    elif mutation == "wrong_acceptance":
        policy["acceptance"] = "production"
    elif mutation == "wrong_source_mode":
        pin["distribution_mode"] = "fixed_version"
    for relative, value in (("runtime-selection.json", policy), ("windows-x86_64.json", pin)):
        target = workspace / "third_party/webview2" / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(json.dumps(value), encoding="utf-8")
    if mutation != "missing_directory":
        (workspace / pin["source_directory"]).mkdir(parents=True)
    source_msi = workspace / pin["archive_source"]
    source_msi.parent.mkdir(parents=True, exist_ok=True)
    source_msi.write_bytes(b"synthetic MSI, never executed or staged")
    source = BUILDER.read_text(encoding="utf-8")
    fragment = source[source.index("$webview2SelectionPath ="):source.index('$env:PATH = "$resolvedNodeHome;"')]
    project = str(workspace).replace("'", "''")
    command = f"$ErrorActionPreference='Stop'; Set-StrictMode -Version Latest; $projectRoot='{project}'; $PackageProfile='{profile}'; $WebView2Archive=''; $WebView2SourceDirectory='';\n" + fragment
    result = subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-Command", command],
        capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=30, check=False)
    assert (result.returncode == 0) is success, result.stderr
    if not success:
        assert reason in result.stderr
    assert not (workspace / "build").exists()


@pytest.mark.skipif(os.name != "nt" or not PWSH, reason="Windows PowerShell 7 is required")
@pytest.mark.parametrize(("schema", "bundled", "mutation"), [
    (1, False, ""), (2, False, ""), (1, True, ""), (2, True, ""),
    (2, True, "missing_chart"), (2, True, "missing_bundle"), (2, True, "extra"),
    (2, True, "duplicate"), (2, True, "case_alias"),
])
def test_verifier_runtime_set_matches_the_actual_builder_layout_and_seal_addition(schema, bundled, mutation):
    builder = BUILDER.read_text(encoding="utf-8")
    start = builder.index("$productName =")
    end = builder.index("if ($PackageProfile -eq 'internal')", start)
    creation = builder[start:end]
    verifier = VERIFIER.read_text(encoding="utf-8")
    start = verifier.index("$expectedRuntimeDirectories =")
    end = verifier.index("\nif (\n    $manifest.schema_version", start)
    validation = verifier[start:end]
    sealing = (ROOT / "apps/yichen-maintenance/src/manifest.rs").read_text(encoding="utf-8")
    assert 'release.runtime_directories.push("runtime/maintenance".into());' in sealing
    command = ("$ErrorActionPreference='Stop'; Set-StrictMode -Version Latest; $ReleaseVersion='0.1.0'; "
               "$PackageProfile='test'; $IncludeModelAssets=$false; $TemporaryAuthBypassCapable=$false; "
               "$bundleCommandSandbox=$false; $DependencyCatalogSchemaVersion='1';\n")
    command += f"$webview2Bundled=${str(bundled).lower()};\n" + creation
    command += f"\n$manifest=[pscustomobject]$releaseManifest; $manifest.schema_version={schema};\n"
    if schema == 2:
        command += "$manifest.runtime_directories += 'runtime/maintenance';\n"
    if mutation == "missing_chart":
        command += "$manifest.runtime_directories=@($manifest.runtime_directories | Where-Object {$_ -ne 'runtime/data-chart'});\n"
    elif mutation == "missing_bundle":
        command += "$manifest.runtime_directories=@($manifest.runtime_directories | Where-Object {$_ -ne 'runtime/webview2'});\n"
    elif mutation == "extra":
        command += "$manifest.runtime_directories += 'runtime/unselected';\n"
    elif mutation == "duplicate":
        command += "$manifest.runtime_directories += 'runtime/file-worker';\n"
    elif mutation == "case_alias":
        command += "$manifest.runtime_directories[0]='Runtime/file-worker';\n"
    command += validation
    result = subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-Command", command],
        capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=30, check=False)
    assert (result.returncode == 0) is (not mutation), result.stderr
    if mutation:
        assert "runtime directories" in result.stderr
