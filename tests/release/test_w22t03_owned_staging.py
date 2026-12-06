"""Exercise W22T06 staging rules with tiny isolated fixtures, never a real build."""
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys

import pytest

ROOT = Path(__file__).resolve().parents[2]
DRIVER = Path("tools/dev/build_windows_022_reviewed.ps1")
RECIPE = Path("tools/dev/windows_022_internal_recipe.ps1")
pytestmark = pytest.mark.skipif(sys.platform != "win32" or not shutil.which("pwsh"), reason="Windows release driver")


def install_script(root, path):
    script = root / path
    script.parent.mkdir(parents=True, exist_ok=True)
    return Path(shutil.copyfile(ROOT / path, script))


@pytest.mark.parametrize("case", ["closed", "open_job", "different_source", "missing_volume"])
def test_only_owned_reproducible_stage_is_retired(tmp_path, case):
    def put(path, raw=b"keep"):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(raw if isinstance(raw, bytes) else json.dumps(raw).encode())
        return path

    script = install_script(tmp_path, DRIVER)
    stage = tmp_path / ".validation/w22t06"
    tree = stage / "e/tree"
    source = hashlib.sha256(put(stage / "e/receipt.json").read_bytes()).hexdigest()
    build = "a" * 64
    setup = tree / "build/setup"
    exe = put(setup / "YiChen-0.2.2-Internal-Test-Setup.exe")
    put(exe.with_suffix(".exe.json"), {"build_id": build, "status": "compiled_not_runtime_accepted"})
    descriptor = put(setup / "installer-program.json", {"build_id": build, "program": {
        "parts": [{"name": "program.zip.001", "size_bytes": 4}]}})
    put(setup / "installer-program-verification.json", {"kind": "whole_program_archive_matches_seal",
        "descriptor_sha256": hashlib.sha256(descriptor.read_bytes()).hexdigest()})
    if case != "missing_volume":
        put(setup / "program.zip.001")
    for i, phase in enumerate(("Build", "Package")):
        run = str(i) * 32
        job_source = "0" * 64 if case == "different_source" and i == 1 else source
        put(stage / f"{phase}-job.json", {"run": run, "source": job_source, "build_id": build})
        job = tmp_path / ".tmp/managed-runs" / run
        put(job / "result.json", {"exit": 0, "run": run, "job_closed": case != "open_job" or i == 0})
    zip_copy = put(job / "scratch/installer-preview-only/assembled-program.zip")
    keep = [exe, descriptor, put(tree / "build/p/yichen-release-manifest.json"), put(tree / ".validation/native/receipt.json"),
            put(tmp_path / "target/debug/other"), put(tree / "Data/example"), put(job / "evidence/receipt"),
            put(tmp_path / ".validation/w22t03/e/tree/target/retained")]
    scratch = [zip_copy, put(tree / "target/debug/generated"), put(tree / ".validation/nsis-3.13/bin/compiler")]
    args = ["pwsh", "-NoProfile", "-NonInteractive", "-File", str(script), "-Phase", "Reclaim"]
    if case != "closed":
        args += ["-Stage", "w22t06"]
    result = subprocess.run(args, capture_output=True, timeout=30)
    assert (result.returncode == 0) == (case == "closed"), result.stderr
    assert all(path.is_file() for path in keep)
    assert all(path.exists() == (case != "closed") for path in scratch)


@pytest.mark.parametrize("stage", ["w22t03", "w22t04", "w22t05", "W22T06"])
def test_reviewed_wrapper_only_accepts_exact_active_stage(tmp_path, stage):
    script = install_script(tmp_path, DRIVER)
    result = subprocess.run(["pwsh", "-NoProfile", "-NonInteractive", "-File", str(script),
                             "-Phase", "Reclaim", "-Stage", stage], capture_output=True, timeout=30)
    assert result.returncode != 0 and b"w22t06" in result.stderr, result.stderr
    assert not (tmp_path / ".validation").exists()


@pytest.mark.parametrize("route,stage,error", [
    ("ReviewedA13", "w22t03", b"not a rebuild slot"),
    ("ReviewedA13", "w22t04", b"not a rebuild slot"),
    ("ReviewedA13", "w22t05", b"not a rebuild slot"),
    ("BusinessTest", "w22t05", b"not a rebuild slot"),
    ("ReviewedA13", "next", b"scoped to W22T06"),
    ("ReviewedA13", "W22T06", b"scoped to W22T06"),
    ("BusinessTest", "w22t06", b"requires the Reviewed A13 recipe"),
])
def test_internal_recipe_rejects_wrong_stage_route_before_metadata(tmp_path, route, stage, error):
    script = install_script(tmp_path, RECIPE)
    result = subprocess.run(["pwsh", "-NoProfile", "-NonInteractive", "-File", str(script),
                             "-Route", route, "-Stage", stage, "-Phase", "Validate",
                             "-SourceExportSha256", "0" * 64], capture_output=True, timeout=30)
    assert result.returncode != 0 and error in result.stderr, result.stderr
    assert not (tmp_path / ".validation").exists()
