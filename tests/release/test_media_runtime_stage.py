"""Bounded media assembly fixtures. Synthetic executables are never executed."""
from __future__ import annotations

import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

import pytest

from tests.release.fixtures.furnace_reviewer import stage_reviewer


ROOT = Path(__file__).resolve().parents[2]
STAGER = ROOT / "tools/release/stage-windows-media-runtime.ps1"
BUILDER = ROOT / "tools/release/build-windows-test-candidate.ps1"
VERIFIER = ROOT / "tools/release/verify-windows-test-candidate.ps1"
SPEC = importlib.util.spec_from_file_location("media_stage_dependency_catalog", ROOT / "tools/release/generate-dependency-catalog.py")
GEN = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(GEN)
PWSH = shutil.which("pwsh")
WINDOWS_PWSH = pytest.mark.skipif(os.name != "nt" or not PWSH, reason="Windows PowerShell 7 is required")
PAYLOAD = {name: (f"Synthetic media fixture only; never execute {name}\n").encode() for name in GEN.MEDIA_FILES}


def digest(raw):
    return hashlib.sha256(raw).hexdigest()


def fixture_manifest():
    return {
        "schema_version": 1, "test_fixture_only": True,
        "tools": {key: {"path": path, "sha256": digest(PAYLOAD[path]), "version": "synthetic fixture - never run"}
            for key, path in (("ffmpeg", "ffmpeg.exe"), ("ffprobe", "ffprobe.exe"), ("yt_dlp", "yt-dlp.exe"))},
        "files": {path: digest(raw) for path, raw in PAYLOAD.items()},
        "sources": [{"Name": name, "Hash": "1" * 64, "Url": f"https://github.com/example/media-fixture/{name}"}
            for name in ("ffmpeg.zip", "yt-dlp.exe")],
        "redistribution_review": GEN.MEDIA_REVIEW,
    }


def put(root, relative, raw):
    path = root / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(raw)
    return path


def json_bytes(value):
    return (json.dumps(value, sort_keys=True, indent=2) + "\n").encode()


@pytest.fixture
def owned_root():
    with tempfile.TemporaryDirectory(prefix="media-runtime-release-", dir=ROOT / ".validation") as directory:
        root = Path(directory).resolve()
        add_webview_notice(root)
        yield root


def add_webview_notice(root):
    put(root, GEN.WEBVIEW2_NOTICE, GEN.WEBVIEW2_NOTICE_REPOSITORY.read_bytes())


def stage_reviewer_fixture(root, monkeypatch):
    authority = root / "fixture-reviewer-authority"
    stage_reviewer(authority, root)
    read_reviewer = GEN.canonical_reviewer
    monkeypatch.setattr(GEN, "canonical_reviewer",
                        lambda _root, *, llvm_openmp: read_reviewer(authority, llvm_openmp=llvm_openmp))


@pytest.fixture
def staging_workspace(owned_root):
    workspace = owned_root / "workspace"
    script = workspace / "tools/release" / STAGER.name
    script.parent.mkdir(parents=True)
    shutil.copy2(STAGER, script)
    shutil.copy2(STAGER.with_name("windows-release-policy.ps1"), script.parent)
    for name, raw in PAYLOAD.items():
        put(workspace, f"runtime/media/{name}", raw)
    put(workspace, GEN.MEDIA_MANIFEST, json_bytes(fixture_manifest()))
    put(workspace, "runtime/media/unlisted.exe", b"Not pinned; must not enter candidate")
    candidate = workspace / ".validation/candidate"
    (candidate / "runtime").mkdir(parents=True)
    add_webview_notice(candidate)
    return workspace


def stage(workspace, candidate=None, profile="test", version=None):
    return subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-File", str(workspace / "tools/release" / STAGER.name),
        "-CandidateRoot", str(candidate if candidate is not None else workspace / ".validation/candidate"),
        "-PackageProfile", profile, *(["-ReleaseVersion", version] if version is not None else [])],
        capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=30, check=False)


def install_synthetic_payload(root, monkeypatch):
    manifest_raw = json_bytes(fixture_manifest())
    authority = put(root, "fixture-source-manifest.json", manifest_raw)
    monkeypatch.setattr(GEN, "MEDIA_MANIFEST_REPOSITORY", authority)
    for path, raw in PAYLOAD.items():
        put(root, f"{GEN.MEDIA}/{path}", raw)
    put(root, GEN.MEDIA_MANIFEST, manifest_raw)
    records = [{"path": name, "length": len(raw), "sha256": digest(raw)}
        for name, raw in {**PAYLOAD, "manifest.json": manifest_raw}.items()]
    receipt = {"schema_version": 1, "runtime_id": "media", "platform": "windows-x86_64", "package_profile": "test",
        "distribution_scope": "internal_testing_only", "source_manifest": GEN.MEDIA_MANIFEST,
        "redistribution_review": GEN.MEDIA_REVIEW, "runtime_acceptance": "not_yet_verified", "file_count": len(records),
        "total_bytes": sum(row["length"] for row in records), "files": records}
    put(root, GEN.MEDIA_RECEIPT, json_bytes(receipt))
    return receipt


def desktop(catalog):
    return next(row for row in catalog["artifacts"] if row["id"] == "desktop-runtime")


def test_absent_media_is_a_required_sealed_desktop_dependency_not_a_source_projection(owned_root):
    catalog = GEN.generate(owned_root)
    assert set(f"{GEN.MEDIA}/{name}" for name in GEN.MEDIA_FILES) | {GEN.MEDIA_MANIFEST, GEN.MEDIA_RECEIPT} <= set(desktop(catalog)["probe"]["paths"])
    assert desktop(catalog)["probe"]["kind"] == "release_files"
    assert not (owned_root / GEN.MEDIA).exists() and not (owned_root / GEN.MEDIA_RECEIPT).exists()
    assert not any(row["id"] == "media-runtime" for row in catalog["artifacts"])


def test_catalog_preserves_existing_artifact_contract_and_records_media_provenance_without_approval(owned_root, monkeypatch):
    receipt = install_synthetic_payload(owned_root, monkeypatch)
    catalog = GEN.generate(owned_root)
    row = desktop(catalog)
    assert row["license"] is None and row["redistribution"] == "unknown"
    assert row["profiles"] == GEN.ALL and row["packaging_preference"] == "must_bundle"
    assert len(row["probe"]["paths"]) == 18
    assert row["source_urls"] == [asset["Url"] for asset in fixture_manifest()["sources"]]
    assert any("not public redistribution approval or runtime acceptance" in line for line in row["guidance"])
    locks = {entry["path"]: entry for entry in catalog["sources"]}
    for name in (GEN.MEDIA_MANIFEST, GEN.MEDIA_RECEIPT):
        raw = (owned_root / name).read_bytes()
        assert locks[name] == GEN.file_lock(name, len(raw), digest(raw))
    assert receipt["file_count"] == 14 and GEN.generate(owned_root, check=True) == catalog


@WINDOWS_PWSH
@pytest.mark.parametrize("version", ["0.2.1", "0.2.2"])
def test_bundled_media_stages_offline_and_catalog_requires_source_notice(staging_workspace, monkeypatch, version):
    workspace = staging_workspace
    media = fixture_manifest()
    del media["sources"], media["redistribution_review"]
    source = put(workspace, GEN.MEDIA_MANIFEST, json_bytes(media))
    monkeypatch.setattr(GEN, "MEDIA_MANIFEST_REPOSITORY", source)
    result = stage(workspace, profile="internal", version=version)
    assert result.returncode == 0, result.stderr
    candidate = workspace / ".validation/candidate"
    stage_reviewer_fixture(candidate, monkeypatch)
    manifest = {"version": version, "package_profile": "internal", "model_assets": "embedded"}
    put(candidate, "yichen-release-manifest.json", json_bytes(manifest))
    raw_receipt = (candidate / GEN.MEDIA_RECEIPT).read_bytes()
    receipt = json.loads(raw_receipt)
    assert receipt["distribution_scope"] == "bundled_package"
    assert receipt["redistribution_review"] is None and receipt["runtime_acceptance"] == "not_yet_verified"
    with pytest.raises(ValueError, match="media_notice_mismatch"):
        GEN.generate(candidate, schema_version=2)
    notice = put(candidate, GEN.MEDIA_NOTICE, GEN.MEDIA_NOTICE_REPOSITORY.read_bytes())
    row = desktop(GEN.generate(candidate, schema_version=2))
    assert row["redistribution"] == "unknown" and row["packaging_preference"] == "must_bundle"
    assert row["source_urls"] == [] and GEN.MEDIA_NOTICE in row["probe"]["paths"]
    receipt["redistribution_review"] = "approved"
    put(candidate, GEN.MEDIA_RECEIPT, json_bytes(receipt))
    with pytest.raises(ValueError, match="media_receipt_invalid"):
        GEN.generate(candidate, schema_version=2)
    put(candidate, GEN.MEDIA_RECEIPT, raw_receipt)
    notice.write_bytes(notice.read_bytes()[::-1])
    with pytest.raises(ValueError, match="media_notice_mismatch"):
        GEN.generate(candidate, schema_version=2)


@pytest.mark.parametrize("mutation", ["accepted", "public", "profile", "review", "count", "bytes", "missing_dll", "missing_notice", "hash", "escape", "extra_record"])
def test_catalog_rejects_forged_or_incomplete_staging_receipts_before_writes(owned_root, monkeypatch, mutation):
    receipt = install_synthetic_payload(owned_root, monkeypatch)
    if mutation == "accepted":
        receipt["runtime_acceptance"] = "accepted"
    elif mutation == "public":
        receipt["distribution_scope"] = "public"
    elif mutation == "profile":
        receipt["package_profile"] = "official"
    elif mutation == "review":
        receipt["redistribution_review"] = "approved"
    elif mutation == "count":
        receipt["file_count"] -= 1
    elif mutation == "bytes":
        receipt["total_bytes"] += 1
    elif mutation in {"missing_dll", "missing_notice"}:
        name = "avcodec-63.dll" if mutation == "missing_dll" else "notices/LICENSE.txt"
        receipt["files"] = [row for row in receipt["files"] if row["path"] != name]
        receipt["file_count"] = len(receipt["files"])
        receipt["total_bytes"] = sum(row["length"] for row in receipt["files"])
    elif mutation == "hash":
        receipt["files"][0]["sha256"] = "0" * 64
    elif mutation == "escape":
        receipt["files"][0]["path"] = "../outside.exe"
    else:
        receipt["files"].append({"path": "unlisted.exe", "length": 1, "sha256": "0" * 64})
        receipt["file_count"] += 1
        receipt["total_bytes"] += 1
    put(owned_root, GEN.MEDIA_RECEIPT, json_bytes(receipt))
    expected = r"dependencies\.path_invalid" if mutation == "escape" else r"dependencies\.media_"
    with pytest.raises(ValueError, match=expected):
        GEN.generate(owned_root)
    assert not (owned_root / GEN.CATALOG).exists() and not (owned_root / "dependency-sources").exists()


@pytest.mark.parametrize("mutation", ["missing_manifest", "missing_receipt", "source_drift", "missing_dll", "short_notice", "unlisted_executable", "extra_directory", "official_profile"])
def test_catalog_refuses_partial_substituted_or_impure_candidate_media(owned_root, monkeypatch, mutation):
    install_synthetic_payload(owned_root, monkeypatch)
    if mutation in {"missing_manifest", "missing_receipt"}:
        (owned_root / (GEN.MEDIA_MANIFEST if mutation == "missing_manifest" else GEN.MEDIA_RECEIPT)).unlink()
    elif mutation == "source_drift":
        put(owned_root, GEN.MEDIA_MANIFEST, (owned_root / GEN.MEDIA_MANIFEST).read_bytes() + b" ")
    elif mutation == "missing_dll":
        (owned_root / GEN.MEDIA / "avcodec-63.dll").unlink()
    elif mutation == "short_notice":
        put(owned_root, f"{GEN.MEDIA}/notices/LICENSE.txt", b"truncated")
    elif mutation == "unlisted_executable":
        put(owned_root, f"{GEN.MEDIA}/unlisted.exe", b"not pinned")
    elif mutation == "extra_directory":
        (owned_root / GEN.MEDIA / "extra").mkdir()
    else:
        stage_reviewer_fixture(owned_root, monkeypatch)
        put(owned_root, "yichen-release-manifest.json", json_bytes({"package_profile": "official"}))
    with pytest.raises(ValueError, match=r"dependencies\.media_"):
        GEN.generate(owned_root)
    assert not (owned_root / GEN.CATALOG).exists()


def test_builder_verifier_and_catalog_require_the_same_media_payload_and_no_new_dependency_id():
    builder, verifier = (path.read_text(encoding="utf-8") for path in (BUILDER, VERIFIER))
    for name in (*GEN.MEDIA_FILES, "manifest.json"):
        assert f"(Join-Path $runtimeRoot 'media/{name}')" in builder
        assert f"(Join-Path $candidateRoot 'runtime/media/{name}')" in verifier
    assert "(Join-Path $runtimeRoot 'media-runtime-manifest.json')" in builder
    assert "(Join-Path $candidateRoot 'runtime/media-runtime-manifest.json')" in verifier
    stage_call = builder.index("'stage-windows-media-runtime.ps1'")
    assert "-PackageProfile $PackageProfile -ReleaseVersion $ReleaseVersion" in builder[stage_call:stage_call + 180]
    assert stage_call < builder.index('"generate-dependency-catalog.py"') < builder.index("& $maintenanceExecutable seal")
    for source in (builder, verifier):
        assert source.index("legacy official profile is not the sealed v2 recipe") < source.index("$projectRoot =")
    spec = importlib.util.spec_from_file_location("media_stage_source_inputs", ROOT / "tools/release/release_source_inputs.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    assert module.selected(STAGER.relative_to(ROOT).as_posix())
    assert module.selected(GEN.MEDIA_NOTICE_REPOSITORY.relative_to(ROOT).as_posix())
    maintenance = (ROOT / "apps/yichen-maintenance/src/dependencies.rs").read_text(encoding="utf-8")
    assert '"media-runtime"' not in maintenance


@WINDOWS_PWSH
def test_stager_parses_and_copies_only_the_pinned_payload_without_execution(staging_workspace, monkeypatch):
    result = stage(staging_workspace)
    assert result.returncode == 0, result.stderr
    candidate = staging_workspace / ".validation/candidate"
    payload = candidate / GEN.MEDIA
    assert {path.relative_to(payload).as_posix() for path in payload.rglob("*") if path.is_file()} == set(GEN.MEDIA_FILES) | {"manifest.json"}
    assert (candidate / GEN.MEDIA_MANIFEST).read_bytes() == (staging_workspace / GEN.MEDIA_MANIFEST).read_bytes()
    for name, raw in PAYLOAD.items():
        assert (payload / name).read_bytes() == raw
    receipt = json.loads((candidate / GEN.MEDIA_RECEIPT).read_text(encoding="utf-8"))
    assert receipt["file_count"] == 14 and receipt["runtime_acceptance"] == "not_yet_verified"
    assert receipt["package_profile"] == "test" and receipt["distribution_scope"] == "internal_testing_only"
    assert receipt["redistribution_review"] == GEN.MEDIA_REVIEW
    for row in receipt["files"]:
        raw = (payload / row["path"]).read_bytes()
        assert row["length"] == len(raw) and row["sha256"] == digest(raw)
    assert not list((candidate / "runtime").glob(".media-staging-*"))
    monkeypatch.setattr(GEN, "MEDIA_MANIFEST_REPOSITORY", staging_workspace / GEN.MEDIA_MANIFEST)
    catalog = GEN.generate(candidate)
    assert GEN.generate(candidate, check=True) == catalog


@WINDOWS_PWSH
def test_stager_accepts_explicit_internal_profile_but_never_official(staging_workspace):
    result = stage(staging_workspace, profile="official")
    assert result.returncode != 0
    assert not (staging_workspace / ".validation/candidate" / GEN.MEDIA).exists()
    result = stage(staging_workspace, profile="internal")
    assert result.returncode == 0, result.stderr
    receipt = json.loads((staging_workspace / ".validation/candidate" / GEN.MEDIA_RECEIPT).read_text(encoding="utf-8"))
    assert receipt["package_profile"] == "internal" and receipt["distribution_scope"] == "internal_testing_only"


@WINDOWS_PWSH
@pytest.mark.parametrize("relative", [GEN.MEDIA, GEN.MEDIA_RECEIPT])
def test_stager_never_merges_or_overwrites(staging_workspace, relative):
    target = staging_workspace / ".validation/candidate" / relative
    if relative == GEN.MEDIA:
        target.mkdir()
        target = target / "sentinel.txt"
    target.write_bytes(b"preserve existing output")
    result = stage(staging_workspace)
    assert result.returncode != 0 and "refusing merge or overwrite" in result.stderr
    assert target.read_bytes() == b"preserve existing output"
    assert not list((staging_workspace / ".validation/candidate/runtime").glob(".media-staging-*"))


@WINDOWS_PWSH
@pytest.mark.parametrize("kind", ["relative", "unowned", "traversal", "alias"])
def test_stager_requires_an_ordinary_owned_absolute_destination(staging_workspace, kind):
    target = {"relative": ".validation/candidate", "unowned": staging_workspace / "tools/candidate",
        "traversal": staging_workspace / ".validation/child/../candidate", "alias": staging_workspace / ".validation/alias./candidate"}[kind]
    result = stage(staging_workspace, target)
    assert result.returncode != 0
    assert re.search("ordinary absolute|owned build/dist/validation|traversal or Windows aliases", result.stderr)


@WINDOWS_PWSH
@pytest.mark.parametrize("name", ["avcodec-63.dll", "notices/LICENSE.txt", "notices/yt-dlp-THIRD_PARTY_LICENSES.txt"])
def test_stager_requires_every_dll_and_notice_before_creating_staging(staging_workspace, name):
    (staging_workspace / GEN.MEDIA / name).unlink()
    result = stage(staging_workspace)
    assert result.returncode != 0 and "Required media staging path is missing" in result.stderr
    assert not (staging_workspace / ".validation/candidate" / GEN.MEDIA).exists()
    assert not list((staging_workspace / ".validation/candidate/runtime").glob(".media-staging-*"))


@WINDOWS_PWSH
@pytest.mark.parametrize("name", ["ffmpeg.exe", "avcodec-63.dll", "notices/LICENSE.txt"])
def test_stager_rejects_same_length_corruption_without_publishing(staging_workspace, name):
    path = staging_workspace / GEN.MEDIA / name
    path.write_bytes(path.read_bytes()[::-1])
    result = stage(staging_workspace)
    assert result.returncode != 0 and "pinned size/SHA-256" in result.stderr
    candidate = staging_workspace / ".validation/candidate"
    assert not (candidate / GEN.MEDIA).exists() and not (candidate / GEN.MEDIA_RECEIPT).exists()


@WINDOWS_PWSH
@pytest.mark.parametrize("relative", ["runtime/media/notices", ".validation/candidate/runtime"])
def test_stager_plain_path_guard_rejects_redirected_ancestors(staging_workspace, relative):
    literal = lambda value: "'" + str(value).replace("'", "''") + "'"
    command = f"$global:fixtureReparsePath={literal(staging_workspace / relative)};\n" + r"""
function Get-Item {
    [CmdletBinding()]
    param([string]$LiteralPath, [switch]$Force)
    if ($LiteralPath -eq $global:fixtureReparsePath) {
        return [pscustomobject]@{ Attributes = [IO.FileAttributes]::ReparsePoint; PSIsContainer = $true }
    }
    Microsoft.PowerShell.Management\Get-Item -LiteralPath $LiteralPath -Force:$Force -ErrorAction Stop
}
""" + f"& {literal(staging_workspace / 'tools/release' / STAGER.name)} -CandidateRoot {literal(staging_workspace / '.validation/candidate')} -PackageProfile test"
    result = subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-Command", command],
        capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=30, check=False)
    assert result.returncode != 0 and "does not permit links/reparse points" in result.stderr
    assert not (staging_workspace / ".validation/candidate" / GEN.MEDIA).exists()


@WINDOWS_PWSH
@pytest.mark.parametrize("mutation", ["", "missing_dll", "same_length_tool", "same_length_notice", "manifest", "receipt_accepted", "unlisted_executable"])
def test_unsealed_verifier_enforces_media_hashes_and_internal_receipt(staging_workspace, mutation):
    result = stage(staging_workspace)
    assert result.returncode == 0, result.stderr
    candidate = staging_workspace / ".validation/candidate"
    if mutation == "missing_dll":
        (candidate / GEN.MEDIA / "avcodec-63.dll").unlink()
    elif mutation in {"same_length_tool", "same_length_notice"}:
        path = candidate / GEN.MEDIA / ("ffmpeg.exe" if mutation == "same_length_tool" else "notices/LICENSE.txt")
        path.write_bytes(path.read_bytes()[::-1])
    elif mutation == "manifest":
        path = candidate / GEN.MEDIA_MANIFEST
        path.write_bytes(path.read_bytes() + b" ")
    elif mutation == "receipt_accepted":
        receipt = json.loads((candidate / GEN.MEDIA_RECEIPT).read_text(encoding="utf-8"))
        receipt["runtime_acceptance"] = "accepted"
        put(candidate, GEN.MEDIA_RECEIPT, json_bytes(receipt))
    elif mutation == "unlisted_executable":
        put(candidate, f"{GEN.MEDIA}/unlisted.exe", b"not pinned")
    source = VERIFIER.read_text(encoding="utf-8")
    start = source.index("    $mediaManifestPath =")
    end = source.index("\n}\n& (Join-Path $projectRoot", start)
    literal = lambda value: "'" + str(value).replace("'", "''") + "'"
    command = "$ErrorActionPreference='Stop'; Set-StrictMode -Version Latest; $PackageProfile='test'; $ReleaseVersion='0.2.0';\n"
    command += f"$projectRoot={literal(staging_workspace)}; $candidateRoot={literal(candidate)};\n"
    command += f". {literal(VERIFIER.with_name('windows-release-policy.ps1'))};\n" + source[start:end]
    verified = subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-Command", command],
        capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=30, check=False)
    assert (verified.returncode == 0) is (not mutation), verified.stderr


@WINDOWS_PWSH
def test_verifier_runtime_set_rejects_a_missing_media_directory():
    builder, verifier = (path.read_text(encoding="utf-8") for path in (BUILDER, VERIFIER))
    start = builder.index("$productName =")
    creation = builder[start:builder.index("if ($PackageProfile -eq 'internal')", start)]
    start = verifier.index("$expectedRuntimeDirectories =")
    validation = verifier[start:verifier.index("\nif (\n    $manifest.schema_version", start)]
    command = "$ErrorActionPreference='Stop'; Set-StrictMode -Version Latest; $ReleaseVersion='0.1.0'; $PackageProfile='test'; $IncludeModelAssets=$false; $TemporaryAuthBypassCapable=$false; $webview2Bundled=$false; $bundleCommandSandbox=$false;\n"
    command += creation + "\n$manifest=[pscustomobject]$releaseManifest; $manifest.runtime_directories=@($manifest.runtime_directories | Where-Object {$_ -ne 'runtime/media'});\n" + validation
    result = subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-Command", command],
        capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=30, check=False)
    assert result.returncode != 0 and "runtime directories" in result.stderr
