from __future__ import annotations

import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

import pytest


ROOT = Path(__file__).resolve().parents[2]
STAGER = ROOT / "tools/release/stage-windows-webview2-runtime.ps1"
SPEC = importlib.util.spec_from_file_location("webview2_dependency_catalog_generator", ROOT / "tools/release/generate-dependency-catalog.py")
GEN = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(GEN)
PWSH = shutil.which("pwsh")


@pytest.fixture
def owned_root():
    with tempfile.TemporaryDirectory(prefix="bundled-webview2-", dir=ROOT / ".validation") as directory:
        yield Path(directory).resolve()


def source_pin(mode="fixed_version"):
    pin = {
        "schema_version": 1, "product": "Microsoft Edge WebView2 Runtime", "version": "120.0.0.1",
        "platform": "windows-x86_64", "distribution_provider": "Microsoft", "distribution_mode": "fixed_version",
        "archive_file": "Microsoft.WebView2.FixedVersionRuntime.120.0.0.1.x64.cab",
        "archive_size_bytes": 999, "archive_sha256": "1" * 64,
        "archive_root": "Microsoft.WebView2.FixedVersionRuntime.120.0.0.1.x64/",
        "required_files": ["msedgewebview2.exe", "msedge.dll", "icudtl.dat", "resources.pak", "v8_context_snapshot.bin",
            "Locales/en-US.pak", "Locales/zh-CN.pak", "show_third_party_software_licenses.bat"],
        "release_directory": "runtime/webview2", "source_page": "https://example.invalid/synthetic-test-only",
        "distribution_documentation": "https://example.invalid/synthetic-test-only", "test_fixture_only": True,
    }
    if mode == "bundled_preview":
        pin.update(product="Microsoft Edge Beta", version="157.0.4341.24", distribution_mode=mode,
            channel="beta", acceptance="internal_testing", archive_format="msi",
            archive_file="MicrosoftEdgeBetaEnterpriseX64.msi", source_kind="installed_version_directory",
            source_directory="var/vendor/synthetic-preview-test-only/windows-x86_64",
            archive_source="var/vendor/synthetic-preview-test-only/MicrosoftEdgeBetaEnterpriseX64.msi")
        del pin["archive_root"]
    return pin


@pytest.fixture(autouse=True)
def fixed_source(owned_root, monkeypatch):
    authority = owned_root / "fixture-fixed-source.json"
    authority.write_text(json.dumps(source_pin()), encoding="utf-8")
    monkeypatch.setattr(GEN, "WEBVIEW2_SOURCE_REPOSITORY", authority)
    return authority


@pytest.fixture
def fixed_policy(owned_root, monkeypatch):
    # The test has its own policy authority, not a production CLI/environment override.
    policy = json.loads(GEN.WEBVIEW2_SELECTION_REPOSITORY.read_text(encoding="utf-8"))
    policy["distribution_mode"] = "fixed_version"
    policy["required_version"] = source_pin()["version"]
    authority = owned_root / "fixture-webview2-selection-source.json"
    authority.write_text(json.dumps(policy), encoding="utf-8")
    monkeypatch.setattr(GEN, "WEBVIEW2_SELECTION_REPOSITORY", authority)
    return authority


@pytest.fixture
def preview_policy(owned_root, fixed_source, monkeypatch):
    pin = source_pin("bundled_preview")
    fixed_source.write_text(json.dumps(pin), encoding="utf-8")
    authority = owned_root / "fixture-preview-policy.json"
    authority.write_text(json.dumps({"schema_version": 1, "platform": "windows-x86_64",
        "distribution_mode": "bundled_preview", "required_version": pin["version"],
        "channel": "beta", "acceptance": "internal_testing"}), encoding="utf-8")
    monkeypatch.setattr(GEN, "WEBVIEW2_SELECTION_REPOSITORY", authority)
    return authority


def synthetic_receipt(root, pin=None):
    pin = source_pin() if pin is None else pin
    rows = []
    for relative in [*pin["required_files"], "Locales/fr.pak", "Installer/setup.exe"]:
        raw = ("synthetic WebView2 fixture, never executed: " + relative).encode("ascii")
        target = root / GEN.WEBVIEW2 / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(raw)
        rows.append({"path": relative, "length": len(raw), "sha256": hashlib.sha256(raw).hexdigest()})
    receipt = {
        "schema_version": 1,
        "runtime_id": "webview2",
        "runtime_version": pin["version"],
        "platform": "windows-x86_64",
        "distribution_mode": pin["distribution_mode"],
        "source_pin": GEN.WEBVIEW2_SOURCE,
        "archive_file": pin["archive_file"],
        "archive_size_bytes": pin["archive_size_bytes"],
        "archive_sha256": pin["archive_sha256"],
        "file_count": len(rows),
        "total_bytes": sum(row["length"] for row in rows),
        "runtime_acceptance": "not_yet_verified",
        "files": rows,
    }
    if pin["distribution_mode"] == "bundled_preview":
        receipt.update({key: pin[key] for key in ("archive_format", "channel", "source_kind")})
    write_receipt(root, receipt)
    return receipt


def write_receipt(root, receipt):
    path = root / GEN.WEBVIEW2_MANIFEST
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(receipt), encoding="utf-8")


def webview2_row(catalog):
    return next(row for row in catalog["artifacts"] if row["id"] == "webview2-runtime")


def test_missing_fixed_runtime_is_a_locked_package_dependency_not_a_registry_probe(owned_root, fixed_policy):
    catalog = GEN.generate(owned_root)
    row = webview2_row(catalog)
    pin = source_pin()
    assert row["probe"]["kind"] == "locked_files"
    assert row["probe"]["files"] == []
    assert GEN.WEBVIEW2_MANIFEST in row["probe"]["required_paths"]
    assert all(f"{GEN.WEBVIEW2}/{path}" in row["probe"]["required_paths"] for path in pin["required_files"])
    assert row["version"] == pin["version"]
    assert row["compressed_size_bytes"] == pin["archive_size_bytes"]
    assert row["archive_sha256"] == pin["archive_sha256"]
    assert row["installed_size_bytes"] is None
    assert row["packaging_preference"] == "must_bundle"
    assert (owned_root / GEN.WEBVIEW2_SOURCE).read_bytes() == GEN.WEBVIEW2_SOURCE_REPOSITORY.read_bytes()
    assert (owned_root / "dependency-sources/windows-x86_64.json").exists()
    assert {path.name for path in (owned_root / "runtime").iterdir()} == {"webview2-selection.json"}
    assert (owned_root / GEN.WEBVIEW2_SELECTION).read_bytes() == fixed_policy.read_bytes()
    assert GEN.generate(owned_root, check=True) == catalog


def test_fixed_receipt_locks_every_vendor_file_and_the_sealed_receipt_without_claiming_acceptance(owned_root, fixed_policy):
    receipt = synthetic_receipt(owned_root)
    catalog = GEN.generate(owned_root)
    row = webview2_row(catalog)
    locks = {entry["path"]: entry for entry in row["probe"]["files"]}
    assert set(locks) == {f"{GEN.WEBVIEW2}/{entry['path']}" for entry in receipt["files"]} | {GEN.WEBVIEW2_MANIFEST}
    for entry in receipt["files"]:
        assert locks[f"{GEN.WEBVIEW2}/{entry['path']}"] == GEN.file_lock(
            f"{GEN.WEBVIEW2}/{entry['path']}", entry["length"], entry["sha256"]
        )
    raw = (owned_root / GEN.WEBVIEW2_MANIFEST).read_bytes()
    assert locks[GEN.WEBVIEW2_MANIFEST] == GEN.file_lock(GEN.WEBVIEW2_MANIFEST, len(raw), hashlib.sha256(raw).hexdigest())
    assert row["installed_size_bytes"] == receipt["total_bytes"]
    assert row["license"] == "Microsoft Fixed Version WebView2 Runtime license terms"
    assert row["redistribution"] == "unknown"
    assert any(entry["path"] == GEN.WEBVIEW2_MANIFEST for entry in catalog["sources"])
    assert any("not runtime initialization or clean-Windows acceptance" in line for line in row["guidance"])
    assert GEN.generate(owned_root, check=True) == catalog


@pytest.mark.parametrize(("field", "invalid"), [
    ("schema_version", 999),
    ("runtime_id", "another-runtime"),
    ("runtime_version", "0.0.0.0"),
    ("platform", "windows-arm64"),
    ("distribution_mode", "evergreen"),
    ("source_pin", "dependency-sources/unrelated.json"),
    ("archive_size_bytes", 1),
    ("archive_sha256", "0" * 64),
    ("runtime_acceptance", "accepted"),
    ("file_count", 0),
    ("total_bytes", 0),
])
def test_mismatched_receipt_fails_before_catalog_or_pin_projection_write(owned_root, fixed_policy, field, invalid):
    receipt = synthetic_receipt(owned_root)
    receipt[field] = invalid
    write_receipt(owned_root, receipt)
    with pytest.raises(ValueError, match="webview2_manifest_invalid"):
        GEN.generate(owned_root)
    assert not (owned_root / GEN.CATALOG).exists()
    assert not (owned_root / "dependency-sources").exists()


@pytest.mark.parametrize("mutation", ["missing_required", "duplicate", "escape"])
def test_incomplete_or_aliased_receipt_inventory_is_not_promoted_to_a_complete_bundle(owned_root, fixed_policy, mutation):
    receipt = synthetic_receipt(owned_root)
    if mutation == "missing_required":
        receipt["files"].pop(0)
    elif mutation == "duplicate":
        receipt["files"].append(dict(receipt["files"][0]))
    else:
        receipt["files"][0]["path"] = "../outside.dll"
    receipt["file_count"] = len(receipt["files"])
    receipt["total_bytes"] = sum(row["length"] for row in receipt["files"])
    write_receipt(owned_root, receipt)
    with pytest.raises(ValueError):
        GEN.generate(owned_root)
    assert not (owned_root / GEN.CATALOG).exists()


def test_future_fixed_target_cannot_substitute_the_old_unmatched_archive_pin(owned_root, fixed_policy):
    policy = json.loads(fixed_policy.read_text(encoding="utf-8"))
    policy["required_version"] = "157.0.4341.16"
    fixed_policy.write_text(json.dumps(policy), encoding="utf-8")
    with pytest.raises(ValueError, match="webview2_fixed_target_unavailable"):
        GEN.generate(owned_root)
    assert not (owned_root / GEN.CATALOG).exists()
    assert not (owned_root / GEN.WEBVIEW2_SOURCE).exists()


def test_preview_is_a_separate_locked_bundle_with_real_msi_provenance_not_a_fixed_cab(owned_root, preview_policy):
    pin = source_pin("bundled_preview")
    receipt = synthetic_receipt(owned_root, pin)
    catalog = GEN.generate(owned_root)
    row = webview2_row(catalog)
    assert row["packaging_preference"] == "must_bundle"
    assert row["probe"]["kind"] == "locked_files"
    assert row["version"] == "157.0.4341.24"
    assert row["compressed_size_bytes"] == pin["archive_size_bytes"]
    assert row["archive_sha256"] == pin["archive_sha256"]
    assert row["installed_size_bytes"] == receipt["total_bytes"]
    assert row["license"] is None and row["redistribution"] == "unknown"
    assert {entry["path"] for entry in row["probe"]["files"]} == {
        f"{GEN.WEBVIEW2}/{entry['path']}" for entry in receipt["files"]
    } | {GEN.WEBVIEW2_MANIFEST}
    assert any("not a Microsoft Fixed Version Runtime CAB" in line for line in row["guidance"])
    assert receipt["runtime_acceptance"] == "not_yet_verified"
    assert GEN.generate(owned_root, check=True) == catalog


def test_missing_preview_files_are_declared_required_not_replaced_by_system_registration(owned_root, preview_policy):
    row = webview2_row(GEN.generate(owned_root))
    assert row["probe"]["kind"] == "locked_files"
    assert row["probe"]["files"] == []
    assert GEN.WEBVIEW2_MANIFEST in row["probe"]["required_paths"]
    assert row["installed_size_bytes"] is None


@pytest.mark.parametrize(("field", "invalid"), [
    ("product", "Microsoft Edge WebView2 Runtime"), ("archive_format", "cab"),
    ("archive_root", "Microsoft.WebView2.FixedVersionRuntime.157.0.4341.24.x64/"),
    ("channel", "stable"), ("acceptance", "production"), ("source_kind", "fixed_cab"),
    ("source_directory", "../outside"), ("archive_source", "C:/outside.msi"),
])
def test_preview_pin_cannot_masquerade_as_fixed_or_public_distribution(owned_root, preview_policy, fixed_source, field, invalid):
    pin = source_pin("bundled_preview")
    pin[field] = invalid
    fixed_source.write_text(json.dumps(pin), encoding="utf-8")
    with pytest.raises(ValueError, match="webview2_source_invalid|path_invalid"):
        GEN.generate(owned_root)
    assert not (owned_root / GEN.CATALOG).exists()
    assert not (owned_root / GEN.WEBVIEW2_SOURCE).exists()


@pytest.mark.parametrize(("field", "invalid"), [
    ("distribution_mode", "fixed_version"), ("channel", "stable"), ("archive_format", "cab"),
    ("source_kind", "fixed_cab"), ("runtime_acceptance", "internal_testing"),
    ("archive_root", "Microsoft.WebView2.FixedVersionRuntime.157.0.4341.24.x64/"),
])
def test_preview_receipt_must_bind_its_real_mode_channel_and_unverified_status(owned_root, preview_policy, field, invalid):
    receipt = synthetic_receipt(owned_root, source_pin("bundled_preview"))
    receipt[field] = invalid
    write_receipt(owned_root, receipt)
    with pytest.raises(ValueError, match="webview2_manifest_invalid"):
        GEN.generate(owned_root)
    assert not (owned_root / GEN.CATALOG).exists()


def test_preview_source_projection_cannot_substitute_another_pin(owned_root, preview_policy):
    projected = owned_root / GEN.WEBVIEW2_SOURCE
    projected.parent.mkdir()
    projected.write_text(json.dumps(source_pin()), encoding="utf-8")
    with pytest.raises(ValueError, match="webview2_source_mismatch"):
        GEN.generate(owned_root)


def test_partial_preview_directory_without_inventory_is_rejected_before_catalog_write(owned_root, preview_policy):
    synthetic_receipt(owned_root, source_pin("bundled_preview"))
    (owned_root / GEN.WEBVIEW2_MANIFEST).unlink()
    with pytest.raises(ValueError, match="webview2_manifest_missing"):
        GEN.generate(owned_root)
    assert not (owned_root / GEN.CATALOG).exists()


def test_real_fixed_pin_binds_exact_official_x64_cab_and_release_notice():
    pin = json.loads((ROOT / "third_party/webview2/windows-x86_64.json").read_text(encoding="utf-8"))
    name = "Microsoft.WebView2.FixedVersionRuntime.157.0.4341.60.x64"
    assert pin["product"] == "Microsoft Edge WebView2 Runtime"
    assert pin["distribution_mode"] == "fixed_version" and pin["archive_format"] == "cab"
    assert pin["version"] == "157.0.4341.60"
    assert pin["archive_size_bytes"] == 310954844
    assert pin["archive_sha256"] == "1bad3df802a4c21f6b271cf3cd640912056291e3915b86fa7577a18899f761b9"
    assert pin["source_url"].endswith(f"/9d6605ff-c172-41a1-8116-e1bb02b93a01/{name}.cab")
    assert pin["archive_root"] == f"{name}/" and pin["archive_source"] == f"var/build-tools/webview2/{name}.cab"
    assert "source_directory" not in pin
    assert pin["release_notice"] == GEN.WEBVIEW2_NOTICE
    assert pin["license_terms"] in GEN.WEBVIEW2_NOTICE_REPOSITORY.read_text(encoding="utf-8")


def stage(archive, candidate):
    return subprocess.run(
        [PWSH, "-NoProfile", "-NonInteractive", "-File", str(STAGER), "-ArchivePath", str(archive), "-CandidateRoot", str(candidate),
            "-SourcePinPath", str(archive.parent / "fixture-fixed-source.json")],
        capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=30, check=False,
    )


requires_windows_pwsh = pytest.mark.skipif(os.name != "nt" or not PWSH, reason="Windows PowerShell 7 is required for the native CAB stager")


@requires_windows_pwsh
@pytest.mark.parametrize(("relative", "success"), [
    ("EBWebView/x64/EmbeddedBrowserWebView.dll", True),
    ("Installer/setup.exe", True), ("User Data/Default/Preferences", False),
    ("EBWebView/Default/Cookies", False), ("Local State", False),
])
def test_software_inventory_distinguishes_runtime_ebwebview_from_user_profiles_without_staging(owned_root, relative, success):
    source = owned_root / "synthetic-source"
    path = source / relative
    path.parent.mkdir(parents=True)
    path.write_bytes(b"synthetic software/profile-marker fixture - never copied or executed")
    script = STAGER.read_text(encoding="utf-8")
    definitions = script[script.index("function Assert-AbsolutePath"):script.index("function Copy-InventoriedFile")]
    literal = str(source).replace("'", "''")
    command = "$ErrorActionPreference='Stop'; Set-StrictMode -Version Latest;\n" + definitions
    command += f"\n$inventory=Get-RuntimeInventory '{literal}'; if ($inventory.Files.Count -ne 1) {{throw 'fixture inventory incomplete'}}"
    result = subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-Command", command],
        capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=30, check=False)
    assert (result.returncode == 0) is success, result.stderr
    if not success:
        assert "must not include a user profile or personal data" in result.stderr
    assert not (owned_root / "candidate").exists()


@requires_windows_pwsh
def test_stager_parses_and_rejects_an_unpinned_cab_before_creating_output(owned_root):
    script = str(STAGER).replace("'", "''")
    parsed = subprocess.run(
        [PWSH, "-NoProfile", "-NonInteractive", "-Command",
            f"$tokens=$null; $errors=$null; [void][Management.Automation.Language.Parser]::ParseFile('{script}', [ref]$tokens, [ref]$errors); if ($errors.Count) {{ $errors | Out-String | Write-Error; exit 1 }}"],
        capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=30, check=False,
    )
    assert parsed.returncode == 0, parsed.stderr
    archive = owned_root / "untrusted.cab"
    archive.write_bytes(b"not the pinned Microsoft CAB")
    candidate = owned_root / "candidate"
    result = stage(archive, candidate)
    assert result.returncode != 0
    assert "does not match its pinned size/SHA-256" in result.stderr
    assert not candidate.exists()


@requires_windows_pwsh
def test_fixed_stager_rejects_an_unsigned_cab_even_if_fixture_digest_matches(owned_root, fixed_source):
    pin = source_pin()
    raw = b"Unsigned synthetic bytes, never expanded or executed."
    archive = owned_root / pin["archive_file"]
    archive.write_bytes(raw)
    pin.update(archive_size_bytes=len(raw), archive_sha256=hashlib.sha256(raw).hexdigest())
    fixed_source.write_text(json.dumps(pin), encoding="utf-8")
    candidate = owned_root / "candidate"
    result = stage(archive, candidate)
    assert result.returncode != 0
    assert "Microsoft signature validation failed" in result.stderr
    assert not candidate.exists()


@requires_windows_pwsh
@pytest.mark.parametrize("relative", ["runtime/webview2", "runtime/webview2-runtime-manifest.json", "dependency-sources/webview2-windows-x86_64.json"])
def test_stager_never_merges_or_overwrites_an_existing_output(owned_root, relative):
    archive = owned_root / "untrusted.cab"
    archive.write_bytes(b"not executed or expanded")
    candidate = owned_root / "candidate"
    target = candidate / relative
    target.parent.mkdir(parents=True, exist_ok=True)
    if relative == "runtime/webview2":
        target.mkdir()
        target = target / "sentinel.txt"
    target.write_bytes(b"keep existing output")
    result = stage(archive, candidate)
    assert result.returncode != 0
    assert "refusing merge or overwrite" in result.stderr
    assert target.read_bytes() == b"keep existing output"
    assert not list(candidate.glob("runtime/.webview2-staging-*"))


@requires_windows_pwsh
@pytest.mark.parametrize("candidate_kind", ["unowned", "traversal"])
def test_stager_rejects_unowned_or_traversing_candidate_roots(owned_root, candidate_kind):
    archive = owned_root / "untrusted.cab"
    archive.write_bytes(b"not executed or expanded")
    candidate = ROOT / "tools" if candidate_kind == "unowned" else owned_root / "nested/../candidate"
    result = stage(archive, candidate)
    assert result.returncode != 0
    expected = "must stay inside an owned" if candidate_kind == "unowned" else "must not contain traversal"
    assert expected in result.stderr


@requires_windows_pwsh
def test_stager_rejects_linked_archive_paths(owned_root):
    archive = owned_root / "untrusted.cab"
    archive.write_bytes(b"not executed or expanded")
    link = owned_root / "linked.cab"
    try:
        link.symlink_to(archive)
    except OSError as error:
        pytest.skip(f"This Windows account cannot create a temporary file symlink: {error}")
    candidate = owned_root / "candidate"
    result = stage(link, candidate)
    assert result.returncode != 0
    assert "does not permit links/reparse points" in result.stderr
    assert not candidate.exists()
