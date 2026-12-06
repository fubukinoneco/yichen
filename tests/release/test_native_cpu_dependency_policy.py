"""Small, pinned CPU declaration fixtures; no real CPU runtime scan or payload copy."""
from __future__ import annotations

import hashlib
import importlib.util
import json
from pathlib import Path
import shutil
import subprocess

import pytest


ROOT = Path(__file__).resolve().parents[2]
HELPER = ROOT / "tools/powershell/native-cpu-dependency-policy.ps1"
APPROVED_PIN = "548221441677e64d1967a9e1d1a430e754d5d7a0708412b125528f76d63a9d5f"
NATIVE = "runtime/beichen-sidecar/_internal/runtime/gpt-sovits-minimal"
DATA = "python-runtime/Lib/site-packages/proces/data/province_city.py"
JOBLIB = "python-runtime/Lib/site-packages/joblib/test/data/sample.pkl"
DATABASE = "python-runtime/Lib/site-packages/example/static.db"
CODE = "python-runtime/Lib/site-packages/numpy/__config__.py"
SPEC = importlib.util.spec_from_file_location("cpu_policy_ocr_fixture", ROOT / "tests/architecture/test_release_purity_ocr_runtime.py")
assert SPEC is not None and SPEC.loader is not None
OCR = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(OCR)


def _run(script: Path, candidate: Path, *, remove: bool = False, allow: bool = True):
    pwsh = shutil.which("pwsh")
    assert pwsh is not None
    arguments = [pwsh, "-NoProfile", "-File", str(script)]
    if script.name == "release-target-safety.ps1":
        arguments += ["-TargetRoot", str(candidate)]
        if allow:
            arguments.append("-AllowEmbeddedDependencyData")
        if remove:
            arguments.append("-Remove")
    else:
        arguments += ["-CandidateRoot", str(candidate), "-VerifiedOcrRuntime"]
    return subprocess.run(arguments, capture_output=True, text=True, encoding="utf-8", check=False, timeout=60)


def _fixture(tmp_path: Path, *, trust_fixture: bool = True):
    workspace = tmp_path / "workspace"
    release = workspace / "tools/release"
    powershell = workspace / "tools/powershell"
    release.mkdir(parents=True)
    powershell.mkdir(parents=True)
    for name in ("release-target-safety.ps1", "check-release-purity.ps1", "assert-resource-tool-package-compatibility.ps1"):
        shutil.copy2(ROOT / "tools/release" / name, release / name)
    shutil.copy2(ROOT / "tools/powershell/file-hash.ps1", powershell / "file-hash.ps1")
    candidate = workspace / "build/candidate"
    OCR._write_candidate(candidate)
    files = {
        DATA: b"static dependency fixture\n",
        JOBLIB: b"static joblib fixture\n",
        DATABASE: b"static database fixture\n",
        CODE: b'path = r"C:\\Users\\wheelbuilder\\numpy"\n',
        "runtime.json": b"{}",
    }
    records = []
    native = candidate / NATIVE
    for relative, payload in files.items():
        target = native / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(payload)
        records.append({"path": relative, "length": len(payload), "sha256": hashlib.sha256(payload).hexdigest()})
    manifest = {"schema_version": 2, "kind": "runtime", "runtime_id": "gpt-sovits-minimal", "backend": "minimal_native",
        "profile": "torch-2.10.0-cpu-native", "platform": "windows-x86_64",
        "upstream_commit": "6916eb2e9c227aeb28468ce6fa86ad5b17ead532",
        "runner_sha256": "8e914bad2db9844a51e1a27acfbfff3c15698aa6d67a2c70b7946e6416fd2f14",
        "files": records, "bytes": sum(record["length"] for record in records)}
    manifest_path = native / "sovits-runtime-manifest.json"
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    pin = hashlib.sha256(manifest_path.read_bytes()).hexdigest()
    sidecar_records = [{**record, "path": "_internal/runtime/gpt-sovits-minimal/" + record["path"]} for record in records]
    sidecar_records.append({"path": "_internal/runtime/gpt-sovits-minimal/sovits-runtime-manifest.json",
        "length": manifest_path.stat().st_size, "sha256": pin})
    (candidate / "runtime/beichen-sidecar-manifest.json").write_text(json.dumps(
        {"schema_version": 1, "runtime_id": "beichen-sidecar", "files": sidecar_records}), encoding="utf-8")
    helper = HELPER.read_text(encoding="utf-8")
    assert helper.count(APPROVED_PIN) == 1
    # Only this isolated fixture's authority pin changes; the production policy/guards run unchanged.
    (powershell / HELPER.name).write_text(helper.replace(APPROVED_PIN, pin) if trust_fixture else helper, encoding="utf-8")
    return candidate, release, powershell


def test_release_target_create_only_does_not_replace_a_late_arriving_directory(tmp_path):
    candidate, release, _ = _fixture(tmp_path)
    target = candidate.with_name("new-candidate")
    command = [shutil.which("pwsh"), "-NoProfile", "-File", str(release / "release-target-safety.ps1"),
               "-TargetRoot", str(target), "-CreateOnly"]
    first = subprocess.run(command, capture_output=True, timeout=60)
    assert first.returncode == 0 and target.is_dir(), first.stderr
    marker = target / "existing.txt"
    marker.write_bytes(b"preserve")
    for args in (command, [*command, "-Remove"]):
        collision = subprocess.run(args, capture_output=True, timeout=60)
        assert collision.returncode != 0 and marker.read_bytes() == b"preserve"


@pytest.mark.parametrize("guard", ["release-target-safety.ps1", "check-release-purity.ps1"])
def test_exact_cpu_dependency_data_and_static_database_pass_both_guards(tmp_path: Path, guard: str):
    candidate, release, _ = _fixture(tmp_path)
    ocr_data = candidate / "runtime/ocr-runtime/python-runtime/numpy/tests/data/model.xml"
    ocr_data.parent.mkdir(parents=True)
    ocr_data.write_bytes(b"existing OCR dependency")
    result = _run(release / guard, candidate, remove=guard == "release-target-safety.ps1")
    assert result.returncode == 0, result.stderr
    if guard == "release-target-safety.ps1":
        assert not candidate.exists()


@pytest.mark.parametrize("guard", ["release-target-safety.ps1", "check-release-purity.ps1"])
@pytest.mark.parametrize("mutation", ["same-length-data", "same-length-db", "unlisted-file", "unlisted-empty-data", "sidecar-binding", "self-declared-manifest"])
def test_cpu_exceptions_never_authorize_changed_unknown_or_self_declared_material(tmp_path: Path, guard: str, mutation: str):
    candidate, release, _ = _fixture(tmp_path)
    native = candidate / NATIVE
    retained = native / DATA
    if mutation in {"same-length-data", "same-length-db"}:
        retained = native / (DATA if mutation == "same-length-data" else DATABASE)
        retained.write_bytes(b"U" * retained.stat().st_size)
    elif mutation == "unlisted-file":
        retained = native / "python-runtime/Lib/site-packages/unknown.py"
        retained.write_bytes(b"unlisted private material")
    elif mutation == "unlisted-empty-data":
        (native / "python-runtime/Lib/site-packages/unknown/data").mkdir(parents=True)
    elif mutation == "sidecar-binding":
        path = candidate / "runtime/beichen-sidecar-manifest.json"
        manifest = json.loads(path.read_text(encoding="utf-8"))
        manifest["files"][0]["sha256"] = "a" * 64
        path.write_text(json.dumps(manifest), encoding="utf-8")
    else:
        path = native / "sovits-runtime-manifest.json"
        manifest = json.loads(path.read_text(encoding="utf-8"))
        manifest["files"].append({"path": "python-runtime/Lib/site-packages/unknown/data/private.bin", "length": 0, "sha256": "a" * 64})
        path.write_text(json.dumps(manifest), encoding="utf-8")
    before = retained.read_bytes()
    result = _run(release / guard, candidate, remove=guard == "release-target-safety.ps1")
    assert result.returncode != 0
    assert "Native CPU" in result.stderr
    assert candidate.exists() and retained.read_bytes() == before


def test_a_candidate_and_matching_sidecar_cannot_approve_their_own_cpu_manifest(tmp_path: Path):
    candidate, release, _ = _fixture(tmp_path, trust_fixture=False)
    result = _run(release / "release-target-safety.ps1", candidate, remove=True)
    assert result.returncode != 0 and "not the approved verified source" in result.stderr
    assert (candidate / NATIVE / DATA).exists()


def test_cpu_data_needs_the_existing_explicit_dependency_flag_for_removal(tmp_path: Path):
    candidate, release, _ = _fixture(tmp_path)
    result = _run(release / "release-target-safety.ps1", candidate, remove=True, allow=False)
    assert result.returncode != 0 and "contains persistent data" in result.stderr
    assert (candidate / NATIVE / DATA).exists()


def test_shared_record_policy_rejects_reserved_state_and_escapes_even_under_site_packages(tmp_path: Path):
    pwsh = shutil.which("pwsh")
    assert pwsh is not None
    records = ["python-runtime/Lib/site-packages/proces/data/province_city.py",
        "python-runtime/Lib/site-packages/example/static.log", "minimal/run_inference.py"]
    forbidden = ["python-runtime/Lib/site-packages/x/resource-data/private.bin",
        "python-runtime/Lib/site-packages/x/runtime_state/private.bin",
        "python-runtime/Lib/site-packages/x/postmaster.pid", "python-runtime/Lib/site-packages/x/pg_internal.init",
        "minimal/data/private.bin", "licenses/private.sqlite3", "../outside/data/private.bin",
        "python-runtime/Lib/site-packages/x/../../outside.bin", "python-runtime/Lib/site-packages/x:stream/data.bin",
        "python-runtime/Lib/site-packages/data./private.bin"]
    command = ". '" + str(HELPER).replace("'", "''") + "'\n" + """
$results = foreach ($relative in ([Console]::In.ReadToEnd() | ConvertFrom-Json)) {
    $accepted = $true
    try { Assert-NativeCpuRuntimePersistencePath -RelativePath $relative } catch { $accepted = $false }
    [pscustomobject]@{path = $relative; accepted = $accepted}
}
ConvertTo-Json -InputObject @($results) -Compress
"""
    result = subprocess.run([pwsh, "-NoProfile", "-Command", command], input=json.dumps(records + forbidden),
        capture_output=True, text=True, encoding="utf-8", check=False, timeout=30)
    assert result.returncode == 0, result.stderr
    rows = json.loads(result.stdout)
    assert [row["accepted"] for row in rows] == [True] * len(records) + [False] * len(forbidden)


@pytest.mark.parametrize("guard", ["release-target-safety.ps1", "check-release-purity.ps1"])
def test_cpu_dependency_junctions_are_rejected_without_touching_their_target(tmp_path: Path, guard: str):
    candidate, release, _ = _fixture(tmp_path)
    outside = tmp_path / "outside"
    outside.mkdir()
    sentinel = outside / "preserved.bin"
    sentinel.write_bytes(b"preserve")
    link = candidate / NATIVE / "python-runtime/Lib/site-packages/linked"
    pwsh = shutil.which("pwsh")
    command = "New-Item -ItemType Junction -Path '" + str(link).replace("'", "''") + "' -Target '" + str(outside).replace("'", "''") + "' | Out-Null"
    created = subprocess.run([pwsh, "-NoProfile", "-Command", command], capture_output=True, text=True, check=False)
    assert created.returncode == 0, created.stderr
    try:
        result = _run(release / guard, candidate, remove=guard == "release-target-safety.ps1")
        assert result.returncode != 0 and "reparse point" in result.stderr
        assert sentinel.read_bytes() == b"preserve"
    finally:
        link.rmdir()
