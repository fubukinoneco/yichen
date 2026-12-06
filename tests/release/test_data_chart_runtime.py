"""Finite release fixtures only: synthetic executables are copied, never run."""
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
STAGER = ROOT / "tools/release/stage-windows-data-chart-runtime.ps1"
BUILDER = ROOT / "tools/release/build-windows-test-candidate.ps1"
NODE_PIN = ROOT / "third_party/node/windows-x86_64.json"
SELECTION = ROOT / "third_party/webview2/runtime-selection.json"
SPEC = importlib.util.spec_from_file_location("chart_dependency_catalog", ROOT / "tools/release/generate-dependency-catalog.py")
GEN = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(GEN)
PWSH = shutil.which("pwsh")
WINDOWS_PWSH = pytest.mark.skipif(os.name != "nt" or not PWSH, reason="Windows PowerShell 7 is required")
NODE_FILES = {"node.exe": b"synthetic Node.js executable - never run", "LICENSE": b"synthetic complete fixture notices\n"}
HELPER = b"synthetic first-party helper - never run"


def stage_webview2_notice(root):
    notice = root / GEN.WEBVIEW2_NOTICE
    notice.parent.mkdir(parents=True)
    notice.write_bytes(GEN.WEBVIEW2_NOTICE_REPOSITORY.read_bytes())


def fixture_pin():
    pin = json.loads(NODE_PIN.read_text(encoding="utf-8"))
    pin["test_fixture_only"] = True
    pin["source_page"] = pin["checksums_url"] = "https://example.invalid/synthetic-node-source"
    for row in pin["files"]:
        raw = NODE_FILES[row["path"]]
        row.update(size_bytes=len(raw), sha256=hashlib.sha256(raw).hexdigest(), source_url="https://example.invalid/synthetic-node-source")
    return pin


@pytest.fixture
def owned_root():
    with tempfile.TemporaryDirectory(prefix="data-chart-release-", dir=ROOT / ".validation") as directory:
        root = Path(directory).resolve()
        stage_webview2_notice(root)
        yield root


@pytest.fixture
def staging_workspace(owned_root):
    # Copy the unchanged script to an isolated workspace, not a production pin/policy override.
    workspace = owned_root / "workspace"
    script = workspace / "tools/release" / STAGER.name
    script.parent.mkdir(parents=True)
    shutil.copy2(STAGER, script)
    pin = fixture_pin()
    for relative, raw in {
        "third_party/node/windows-x86_64.json": json.dumps(pin).encode(),
        "third_party/webview2/runtime-selection.json": SELECTION.read_bytes(),
        **{f"{pin['source_directory']}/{name}": raw for name, raw in NODE_FILES.items()},
        f"{pin['source_directory']}/npm.cmd": b"unneeded source file - do not copy",
        "target/release/yichen-data-chart-renderer.exe": HELPER,
        ".validation/candidate/runtime/webview2-selection.json": SELECTION.read_bytes(),
    }.items():
        path = workspace / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(raw)
    stage_webview2_notice(workspace / ".validation/candidate")
    return workspace


def stage(workspace, candidate=None):
    return subprocess.run(
        [PWSH, "-NoProfile", "-NonInteractive", "-File", str(workspace / "tools/release" / STAGER.name),
            "-CandidateRoot", str(candidate if candidate is not None else workspace / ".validation/candidate")],
        capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=30, check=False,
    )


def chart_row(catalog):
    return next(row for row in catalog["artifacts"] if row["id"] == "data-chart-runtime")


def synthetic_receipt(root, monkeypatch):
    authority = root / "fixture-node-source.json"
    authority.write_text(json.dumps(fixture_pin()), encoding="utf-8")
    monkeypatch.setattr(GEN, "DATA_CHART_NODE_SOURCE_REPOSITORY", authority)
    rows = []
    for name, raw in {
        **{f"node/{name}": raw for name, raw in NODE_FILES.items()},
        "yichen-data-chart-renderer.exe": HELPER,
        "runtime-selection.json": SELECTION.read_bytes(),
    }.items():
        target = root / GEN.DATA_CHART / name
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(raw)
        rows.append({"path": name, "length": len(raw), "sha256": hashlib.sha256(raw).hexdigest()})
    receipt = {
        "schema_version": 1, "runtime_id": "data-chart", "platform": "windows-x86_64",
        "node_version": fixture_pin()["version"], "source_pin": GEN.DATA_CHART_NODE_SOURCE,
        "shared_webview2_selection": GEN.WEBVIEW2_SELECTION, "runtime_acceptance": "not_yet_verified",
        "file_count": len(rows), "total_bytes": sum(row["length"] for row in rows), "files": rows,
    }
    write_receipt(root, receipt)
    return receipt


def write_receipt(root, receipt):
    (root / GEN.DATA_CHART_MANIFEST).write_text(json.dumps(receipt), encoding="utf-8")


def test_real_node_pin_projects_official_identity_without_claiming_an_installed_runtime(owned_root):
    pin = json.loads(NODE_PIN.read_text(encoding="utf-8"))
    assert pin["source_directory"] == "var/build-tools/node-v24.22.1-win-x64"
    expected = {row["path"]: row for row in pin["files"]}
    assert set(expected) == {"node.exe", "LICENSE"}
    assert expected["node.exe"]["size_bytes"] == 93915464
    assert expected["node.exe"]["sha256"] == "d702daa815eabbff763c7d3808e235cf031cf2ca70211b56847bc72f51e240e5"
    assert expected["LICENSE"]["normalized_lf_sha256"] == "5888dbb9a1d2b18f2c3e6c5f6af1b39de658372b402a0577b002777f14c62ace"
    catalog = GEN.generate(owned_root)
    row = chart_row(catalog)
    assert row["kind"] == "core_runtime" and row["profiles"] == GEN.ALL
    assert row["depends_on"] == ["webview2-runtime"]
    assert row["probe"]["files"] == [GEN.file_lock(f"{GEN.DATA_CHART}/node/{item['path']}", item["size_bytes"], item["sha256"]) for item in pin["files"]]
    assert row["installed_size_bytes"] is row["compressed_size_bytes"] is row["archive_sha256"] is None
    assert GEN.DATA_CHART_MANIFEST in row["probe"]["required_paths"]
    assert (owned_root / GEN.DATA_CHART_NODE_SOURCE).read_bytes() == NODE_PIN.read_bytes()
    assert not (owned_root / GEN.DATA_CHART).exists()
    assert GEN.generate(owned_root, check=True) == catalog


def test_chart_receipt_locks_exact_payload_and_receipt_with_the_same_shared_selection(owned_root, monkeypatch):
    receipt = synthetic_receipt(owned_root, monkeypatch)
    catalog = GEN.generate(owned_root)
    row = chart_row(catalog)
    locks = {entry["path"]: entry for entry in row["probe"]["files"]}
    assert set(locks) == {f"{GEN.DATA_CHART}/{entry['path']}" for entry in receipt["files"]} | {GEN.DATA_CHART_MANIFEST}
    for entry in receipt["files"]:
        assert locks[f"{GEN.DATA_CHART}/{entry['path']}"] == GEN.file_lock(f"{GEN.DATA_CHART}/{entry['path']}", entry["length"], entry["sha256"])
    assert row["installed_size_bytes"] == receipt["total_bytes"]
    assert row["license"] is None and row["redistribution"] == "unknown"
    assert (owned_root / GEN.DATA_CHART_SELECTION).read_bytes() == (owned_root / GEN.WEBVIEW2_SELECTION).read_bytes() == SELECTION.read_bytes()
    assert any(entry["path"] == GEN.DATA_CHART_MANIFEST for entry in catalog["sources"])
    assert GEN.generate(owned_root, check=True) == catalog


@pytest.mark.parametrize("mutation", ["accepted", "wrong_node", "wrong_pin", "wrong_selection", "bad_count", "node_hash", "extra_browser", "escape"])
def test_chart_catalog_refuses_forged_or_incomplete_receipts_before_writing(owned_root, monkeypatch, mutation):
    receipt = synthetic_receipt(owned_root, monkeypatch)
    if mutation == "accepted":
        receipt["runtime_acceptance"] = "accepted"
    elif mutation == "wrong_node":
        receipt["node_version"] = "0.0.0"
    elif mutation == "wrong_pin":
        receipt["source_pin"] = "dependency-sources/another-node.json"
    elif mutation == "wrong_selection":
        receipt["shared_webview2_selection"] = "runtime/another-selection.json"
    elif mutation == "bad_count":
        receipt["file_count"] = 0
    elif mutation == "node_hash":
        receipt["files"][0]["sha256"] = "0" * 64
    elif mutation == "extra_browser":
        receipt["files"].append({"path": "chromium/browser.exe", "length": 1, "sha256": "0" * 64})
        receipt["file_count"] += 1
        receipt["total_bytes"] += 1
    else:
        receipt["files"][0]["path"] = "../outside"
    write_receipt(owned_root, receipt)
    with pytest.raises(ValueError):
        GEN.generate(owned_root)
    assert not (owned_root / GEN.CATALOG).exists()
    assert not (owned_root / "dependency-sources").exists()


def test_chart_policy_projection_is_byte_identical_not_a_second_policy(owned_root, monkeypatch):
    receipt = synthetic_receipt(owned_root, monkeypatch)
    policy = SELECTION.read_bytes() + b" "
    (owned_root / GEN.DATA_CHART_SELECTION).write_bytes(policy)
    entry = next(entry for entry in receipt["files"] if entry["path"] == "runtime-selection.json")
    entry.update(length=len(policy), sha256=hashlib.sha256(policy).hexdigest())
    receipt["total_bytes"] += 1
    write_receipt(owned_root, receipt)
    with pytest.raises(ValueError, match="data_chart_selection_source_mismatch"):
        GEN.generate(owned_root)
    assert not (owned_root / GEN.CATALOG).exists()


def test_chart_partial_payload_without_its_receipt_cannot_be_cataloged(owned_root, monkeypatch):
    synthetic_receipt(owned_root, monkeypatch)
    (owned_root / GEN.DATA_CHART_MANIFEST).unlink()
    with pytest.raises(ValueError, match="data_chart_manifest_missing"):
        GEN.generate(owned_root)


def test_candidate_cannot_substitute_another_node_source_pin(owned_root):
    substitute = owned_root / GEN.DATA_CHART_NODE_SOURCE
    substitute.parent.mkdir()
    substitute.write_text(json.dumps(fixture_pin()), encoding="utf-8")
    with pytest.raises(ValueError, match="data_chart_node_source_mismatch"):
        GEN.generate(owned_root)
    assert not (owned_root / GEN.CATALOG).exists()


@WINDOWS_PWSH
def test_release_scripts_parse_and_the_chart_build_is_targeted_before_staging():
    paths = ",".join("'" + str(path).replace("'", "''") + "'" for path in (
        STAGER, BUILDER, ROOT / "tools/release/stage-windows-webview2-runtime.ps1",
        ROOT / "tools/release/verify-windows-test-candidate.ps1"))
    command = f"foreach ($path in @({paths})) {{$tokens=$null; $errors=$null; [void][Management.Automation.Language.Parser]::ParseFile($path,[ref]$tokens,[ref]$errors); if ($errors.Count) {{$errors | Out-String | Write-Error; exit 1}}}}"
    result = subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-Command", command], capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=30, check=False)
    assert result.returncode == 0, result.stderr
    source = BUILDER.read_text(encoding="utf-8")
    build = source.index("cargo build -p yichen-data-chart-renderer --bin yichen-data-chart-renderer --release --locked --offline")
    stage_call = source.index("'stage-windows-data-chart-runtime.ps1'")
    assert build < stage_call < source.index('"generate-dependency-catalog.py"') < source.index("& $maintenanceExecutable seal")
    internal_guard = source[source.index("if ($PackageProfile -eq 'internal')"):source.index("$resolvedNodeHome =")]
    assert "$SkipDataChartBuild" in internal_guard.split("throw 'An internal release must build every first-party program", 1)[0]
    assert '-CandidateRoot $candidateRoot' in source[stage_call:stage_call + 130]
    assert '"runtime/data-chart"' in source


@WINDOWS_PWSH
def test_stager_copies_only_the_four_required_files_and_never_executes_them(staging_workspace, monkeypatch):
    result = stage(staging_workspace)
    assert result.returncode == 0, result.stderr
    candidate = staging_workspace / ".validation/candidate"
    payload = candidate / GEN.DATA_CHART
    assert {path.relative_to(payload).as_posix() for path in payload.rglob("*") if path.is_file()} == {
        "node/node.exe", "node/LICENSE", "yichen-data-chart-renderer.exe", "runtime-selection.json",
    }
    for name, raw in NODE_FILES.items():
        assert (payload / "node" / name).read_bytes() == raw
    assert (payload / "yichen-data-chart-renderer.exe").read_bytes() == HELPER
    assert (payload / "runtime-selection.json").read_bytes() == SELECTION.read_bytes() == (candidate / GEN.WEBVIEW2_SELECTION).read_bytes()
    receipt = json.loads((candidate / GEN.DATA_CHART_MANIFEST).read_text(encoding="utf-8"))
    assert receipt["runtime_acceptance"] == "not_yet_verified" and receipt["file_count"] == 4
    for row in receipt["files"]:
        raw = (payload / row["path"]).read_bytes()
        assert row["length"] == len(raw) and row["sha256"] == hashlib.sha256(raw).hexdigest()
    assert (candidate / GEN.DATA_CHART_NODE_SOURCE).read_bytes() == (staging_workspace / "third_party/node/windows-x86_64.json").read_bytes()
    assert not list((candidate / "runtime").glob(".data-chart-staging-*"))
    monkeypatch.setattr(GEN, "DATA_CHART_NODE_SOURCE_REPOSITORY", staging_workspace / "third_party/node/windows-x86_64.json")
    catalog = GEN.generate(candidate)
    assert len(chart_row(catalog)["probe"]["files"]) == 5
    assert chart_row(catalog)["installed_size_bytes"] == receipt["total_bytes"]
    assert GEN.generate(candidate, check=True) == catalog


@WINDOWS_PWSH
@pytest.mark.parametrize("relative", [GEN.DATA_CHART, GEN.DATA_CHART_MANIFEST, GEN.DATA_CHART_NODE_SOURCE])
def test_stager_never_merges_or_overwrites_an_existing_output(staging_workspace, relative):
    candidate = staging_workspace / ".validation/candidate"
    target = candidate / relative
    target.parent.mkdir(parents=True, exist_ok=True)
    if relative == GEN.DATA_CHART:
        target.mkdir()
        target = target / "sentinel.txt"
    target.write_bytes(b"keep existing output")
    result = stage(staging_workspace)
    assert result.returncode != 0 and "refusing merge or overwrite" in result.stderr
    assert target.read_bytes() == b"keep existing output"
    assert not list((candidate / "runtime").glob(".data-chart-staging-*"))


@WINDOWS_PWSH
@pytest.mark.parametrize("kind", ["relative", "unowned", "traversal", "windows_alias"])
def test_stager_refuses_relative_unowned_and_aliased_destinations(staging_workspace, kind):
    candidate = {
        "relative": ".validation/candidate",
        "unowned": staging_workspace / "tools/candidate",
        "traversal": staging_workspace / ".validation/nested/../new-candidate",
        "windows_alias": staging_workspace / ".validation/alias./candidate",
    }[kind]
    result = stage(staging_workspace, candidate)
    assert result.returncode != 0
    assert "ordinary absolute" in result.stderr or "owned build/dist/validation" in result.stderr or "traversal or Windows aliases" in result.stderr
    assert not (staging_workspace / ".validation/candidate" / GEN.DATA_CHART).exists()


@WINDOWS_PWSH
@pytest.mark.parametrize("relative", ["var/build-tools/node-v24.22.1-win-x64/LICENSE", "target/release/yichen-data-chart-renderer.exe"])
def test_stager_requires_the_license_and_first_party_helper_before_creating_output(staging_workspace, relative):
    (staging_workspace / relative).unlink()
    result = stage(staging_workspace)
    assert result.returncode != 0 and "Required chart staging path is missing" in result.stderr
    candidate = staging_workspace / ".validation/candidate"
    assert not (candidate / GEN.DATA_CHART).exists()
    assert not (candidate / "dependency-sources").exists()
    assert not list((candidate / "runtime").glob(".data-chart-staging-*"))


@WINDOWS_PWSH
def test_stager_refuses_node_hash_drift_without_publishing_the_payload(staging_workspace):
    node = staging_workspace / "var/build-tools/node-v24.22.1-win-x64/node.exe"
    node.write_bytes(node.read_bytes()[::-1])
    result = stage(staging_workspace)
    assert result.returncode != 0 and "pinned size/SHA-256" in result.stderr
    candidate = staging_workspace / ".validation/candidate"
    assert not (candidate / GEN.DATA_CHART).exists()
    assert not (candidate / GEN.DATA_CHART_MANIFEST).exists()
    assert not (candidate / "dependency-sources").exists()


@WINDOWS_PWSH
def test_stager_requires_exact_existing_shared_selection(staging_workspace):
    selection = staging_workspace / ".validation/candidate" / GEN.WEBVIEW2_SELECTION
    selection.write_bytes(selection.read_bytes() + b" ")
    result = stage(staging_workspace)
    assert result.returncode != 0 and "exactly match the shared WebView2 selection" in result.stderr
    assert not (staging_workspace / ".validation/candidate" / GEN.DATA_CHART).exists()


@WINDOWS_PWSH
@pytest.mark.parametrize("relative", ["var/build-tools/node-v24.22.1-win-x64", ".validation/candidate/runtime"])
def test_plain_path_guard_rejects_synthetic_reparse_attributes_at_source_and_target_ancestors(staging_workspace, relative):
    # Exercise the unchanged guard even when the restricted account cannot create a junction.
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
""" + f"& {literal(staging_workspace / 'tools/release' / STAGER.name)} -CandidateRoot {literal(staging_workspace / '.validation/candidate')}"
    result = subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-Command", command],
        capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=30, check=False)
    assert result.returncode != 0 and "does not permit links/reparse points" in result.stderr
    assert not (staging_workspace / ".validation/candidate" / GEN.DATA_CHART).exists()


@WINDOWS_PWSH
@pytest.mark.parametrize("relative", ["var/build-tools/node-v24.22.1-win-x64", ".validation/candidate/runtime"])
def test_stager_refuses_reparse_points_in_sources_and_destinations(staging_workspace, relative):
    redirected = staging_workspace / relative
    actual = redirected.with_name(redirected.name + "-actual")
    redirected.rename(actual)
    literal = lambda value: "'" + str(value).replace("'", "''") + "'"
    command = f"$ErrorActionPreference='Stop'; New-Item -ItemType Junction -Path {literal(redirected)} -Value {literal(actual)} | Out-Null"
    link = subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-Command", command], capture_output=True, timeout=30, check=False)
    # The restricted provider can emit the Windows-localized diagnostic outside the PS catch boundary.
    diagnostic = "\n".join(link.stderr.decode(encoding, errors="replace") for encoding in ("utf-8", "gbk"))
    if link.returncode != 0 and ("access is denied" in diagnostic.lower() or "\u62d2\u7edd\u8bbf\u95ee" in diagnostic):
        pytest.skip("The restricted Windows account cannot create a temporary NTFS junction; the synthetic reparse guard test still runs.")
    assert link.returncode == 0, diagnostic
    result = stage(staging_workspace)
    assert result.returncode != 0 and "does not permit links/reparse points" in result.stderr
    assert not (staging_workspace / ".validation/candidate" / GEN.DATA_CHART).exists()
