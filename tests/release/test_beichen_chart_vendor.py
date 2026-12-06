from hashlib import sha256
import json
from pathlib import Path
from runpy import run_path
import shutil
import subprocess
import sys

import pytest

from tools.release import release_source_inputs
from tools.sidecar import pyinstaller_data_chart as vendor


ROOT = Path(__file__).resolve().parents[2]
VEGA = vendor.VENDOR / "charts/vega.min.js"


def test_exact_pins_cover_each_engine_and_notices_without_admitting_vendor_trees():
    required = {
        "charts/vega.min.js", "charts/vega-lite.min.js", "charts/vega-embed.min.js",
        "charts/vega-LICENSE", "charts/vega-lite-LICENSE", "charts/vega-embed-LICENSE",
        "archify/renderers/shared/validator.mjs", "archify/renderers/workflow/render-workflow.mjs",
        "archify/LICENSE", "mece-decompose/template.html", "mece-decompose/LICENSE",
    }
    pins = vendor.chart_vendor_pins()
    assert {vendor.VENDOR / name for name in required} <= set(pins)
    assert {path.as_posix(): digest for path, digest in pins.items()} == release_source_inputs.CHART_VENDOR_INPUTS
    assert all(release_source_inputs.selected(path.as_posix()) for path in pins)
    assert not release_source_inputs.selected(str(vendor.VENDOR / "charts/unreviewed.js"))
    assert not release_source_inputs.selected("core/another_tool/vendor/charts/vega.min.js")


def test_chart_vendor_collection_is_explicit_and_fails_closed(tmp_path, monkeypatch):
    source = tmp_path / VEGA
    source.parent.mkdir(parents=True)
    trusted = b"Fixed local test fixture"
    monkeypatch.setattr(vendor, "chart_vendor_pins", lambda: {VEGA: sha256(trusted).hexdigest()})
    with pytest.raises(FileNotFoundError):
        vendor.collect_chart_vendor(tmp_path)

    source.write_bytes(b"Different file contents")
    with pytest.raises(ValueError, match="digest mismatch"):
        vendor.collect_chart_vendor(tmp_path)

    source.write_bytes(trusted)
    (source.parent / "unreviewed.js").write_text("excluded", encoding="ascii")
    assert vendor.collect_chart_vendor(tmp_path) == [(str(source), VEGA.parent.as_posix())]
    assert release_source_inputs._exported_program_names(tmp_path) == {VEGA.as_posix()}


def test_private_export_does_not_automatically_approve_vendored_files():
    classify = run_path(str(ROOT / "tools/release/prepare-private-source-snapshot.py"))["classify"]
    assert classify(VEGA.as_posix()) == ("manual", "fixed_chart_vendor_requires_reviewed_digest")
    assert classify((VEGA.parent / "unreviewed.js").as_posix())[0] == "excluded"


def test_internal_candidate_checks_the_final_sidecar_before_sealing():
    source = (ROOT / "tools/release/build-windows-test-candidate.ps1").read_text(encoding="utf-8")
    final_staging = source.index("'stage-furnace-openmp.py') --candidate $candidateRoot")
    gate = source.index("Write-BuildPhase 'beichen-sidecar-chart-verification'")
    seal = source.index("& $maintenanceExecutable seal $candidateRoot")
    assert final_staging < gate < seal
    assert source[:gate].rstrip().endswith("if ($PackageProfile -eq 'internal') {")
    assert "tools/sidecar/verify-beichen-sidecar-manifest.ps1" in source[gate:seal]
    assert "-Bundle (Join-Path $runtimeRoot 'beichen-sidecar')" in source[gate:seal]
    assert "-ManifestPath (Join-Path $runtimeRoot 'beichen-sidecar-manifest.json')" in source[gate:seal]
    assert "-FixedChartVendorLock (Join-Path $projectRoot 'tools/sidecar/beichen-data-chart-vendor.lock.json')" in source[gate:seal]
    assert "if ($LASTEXITCODE -ne 0) { throw" in source[gate:seal]


@pytest.mark.skipif(sys.platform != "win32" or not shutil.which("pwsh"), reason="Windows PowerShell bundle verifier")
@pytest.mark.parametrize("changed", ["none", "omitted", "extra", "digest", "staged_bytes"])
def test_final_bundle_verification_requires_locked_chart_content(tmp_path, changed):
    bundle = tmp_path / "bundle"
    manifest = tmp_path / "sidecar-manifest.json"
    lock = tmp_path / "chart-vendor.lock.json"
    prefix = "_internal/" + vendor.VENDOR.as_posix() + "/"
    expected = "charts/vega.min.js"
    content = b"Fixed chart resource fixture"
    files = {"beichen-sidecar.exe": b"Test sidecar name"}
    if changed != "omitted":
        files[prefix + expected] = b"Wrong but declared" if changed == "digest" else content
    if changed == "extra":
        files[prefix + "charts/unreviewed.js"] = b"Not admitted"
    rows = []
    for name, data in files.items():
        path = bundle / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        rows.append({"path": name, "sha256": sha256(data).hexdigest(), "length": len(data)})
    manifest.write_text(json.dumps({"schema_version": 1, "files": rows}), encoding="ascii")
    lock.write_text(json.dumps({"schema_version": 1, "files": {expected: sha256(content).hexdigest()}}), encoding="ascii")
    if changed == "staged_bytes":
        (bundle / (prefix + expected)).write_bytes(b"x" * len(content))
    result = subprocess.run([
        shutil.which("pwsh"), "-NoProfile", "-File", str(ROOT / "tools/sidecar/verify-beichen-sidecar-manifest.ps1"),
        "-Bundle", str(bundle), "-ManifestPath", str(manifest), "-FixedChartVendorLock", str(lock),
    ], capture_output=True, encoding="utf-8", errors="replace", timeout=30)
    if changed == "none":
        assert result.returncode == 0, result.stderr
    elif changed == "staged_bytes":
        assert result.returncode != 0 and "manifest hash mismatch" in result.stderr
    else:
        assert result.returncode != 0 and "do not match the lock" in result.stderr.replace("does not", "do not")
