"""Test the real staging and purity guards with a small frozen source fixture."""
from __future__ import annotations

import hashlib
import json
from pathlib import Path
import shutil
import subprocess
from types import SimpleNamespace

import pytest


ROOT = Path(__file__).resolve().parents[2]
NATIVE = "runtime/beichen-sidecar/_internal/runtime/gpt-sovits-minimal"
LEGACY = "sovits-runtime-manifest.json"
PROVENANCE = "sovits-source.json"
RUNNER_PIN = "8e914bad2db9844a51e1a27acfbfff3c15698aa6d67a2c70b7946e6416fd2f14"
MANIFEST_PIN = "548221441677e64d1967a9e1d1a430e754d5d7a0708412b125528f76d63a9d5f"
COMMIT = "6916eb2e9c227aeb28468ce6fa86ad5b17ead532"
PYTHON_FILES = (
    "python-runtime/python.exe", "python-runtime/python310.dll", "python-runtime/LICENSE.txt",
    *(f"python-runtime/Lib/site-packages/{item}.dist-info/METADATA" for item in
      ("torch-2.10.0+cpu", "torchaudio-2.10.0+cpu", "numpy-1.26.4", "sympy-1.13.3")),
    "python-runtime/Lib/site-packages/example/data/static.db",
)
PROGRAM_FILES = (
    "runtime.json", "minimal/run_inference.py", "minimal/LICENSE",
    "minimal/GPT_SoVITS/AR/models/t2s_lightning_module.py", "licenses/NOTICE.txt",
    "nltk_data/corpora/cmudict.zip",
    *(f"nltk_data/taggers/averaged_perceptron_tagger_eng/averaged_perceptron_tagger_eng.{kind}.json"
      for kind in ("classes", "tagdict", "weights")),
)


def sha(data):
    return hashlib.sha256(data).hexdigest()


@pytest.fixture
def fixture(tmp_path):
    workspace = tmp_path / "work"
    release = workspace / "tools/release"
    powershell = workspace / "tools/powershell"
    source = workspace / "source"
    release.mkdir(parents=True)
    powershell.mkdir(parents=True)
    payloads = {name: f"isolated {name}\n".encode() for name in PROGRAM_FILES + PYTHON_FILES}
    runner_sha = sha(payloads["minimal/run_inference.py"])
    runtime = {"schema_version": 2, "backend": "minimal_native", "profile": "torch-2.10.0-cpu-native",
               "python_version": "3.10.16", "torch_version": "2.10.0+cpu", "torchaudio_version": "2.10.0+cpu",
               "source_commit": COMMIT, "runner_sha256": runner_sha}
    payloads["runtime.json"] = json.dumps(runtime).encode()
    files = []
    for name, data in payloads.items():
        target = source / name
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
        files.append({"path": name, "length": len(data), "sha256": sha(data)})
    manifest = {"schema_version": 2, "kind": "runtime", "runtime_id": "gpt-sovits-minimal",
                "backend": "minimal_native", "platform": "windows-x86_64", "profile": "torch-2.10.0-cpu-native",
                "upstream_commit": COMMIT, "runner_sha256": runner_sha, "files": files,
                "bytes": sum(row["length"] for row in files),
                "redistribution_review": {"status": "blocked", "evidence": []}}
    manifest_bytes = json.dumps(manifest).encode()
    (source / LEGACY).write_bytes(manifest_bytes)
    shutil.copy2(ROOT / "tools/powershell/file-hash.ps1", powershell / "file-hash.ps1")
    policy = ROOT / "tools/powershell/native-cpu-dependency-policy.ps1"
    stager = ROOT / "tools/release/stage-windows-sovits-native-files.ps1"
    # Replace only the fixture authority pins, not staging or rejection logic.
    (powershell / policy.name).write_text(policy.read_text(encoding="utf-8")
        .replace(MANIFEST_PIN, sha(manifest_bytes)).replace(RUNNER_PIN, runner_sha), encoding="utf-8")
    (release / stager.name).write_text(stager.read_text(encoding="utf-8")
        .replace(RUNNER_PIN, runner_sha), encoding="utf-8")
    shutil.copy2(stager.with_name("windows-release-policy.ps1"), release)
    candidate = workspace / "build/candidate"
    return SimpleNamespace(source=source, candidate=candidate, resource=candidate / "runtime/beichen-sidecar/_internal",
        native=candidate / NATIVE, policy=powershell / policy.name, stager=release / stager.name,
        manifest=manifest_bytes, files=files, payloads=payloads)


def run(*args):
    pwsh = shutil.which("pwsh")
    assert pwsh is not None
    return subprocess.run([pwsh, "-NoProfile", "-NonInteractive", *map(str, args)],
        capture_output=True, text=True, encoding="utf-8", errors="replace", check=False, timeout=40)


def stage(fixture, *args):
    return run("-File", fixture.stager, "-Kind", "runtime", "-SourceRoot", fixture.source, *args)


def verify_inventory(fixture):
    script = """
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
. '%s'
$root = '%s'
$entries = @(Get-ChildItem -LiteralPath $root -Recurse -Force)
$exemptions = Get-ApprovedNativeCpuDependencyInventory -CandidateRoot $root -Entries $entries
if ($null -eq $exemptions) { 'NO_EXEMPTIONS' } else { 'LEGACY_EXEMPTIONS' }
""" % tuple(str(path).replace("'", "''") for path in (fixture.policy, fixture.candidate))
    return run("-Command", script)


def bind_sidecar(fixture, program_only):
    source_name = PROVENANCE if program_only else LEGACY
    records = [row for row in fixture.files if not program_only or row["path"] in PROGRAM_FILES]
    records = [*records, {"path": source_name, "length": len(fixture.manifest), "sha256": sha(fixture.manifest)}]
    sidecar = fixture.candidate / "runtime/beichen-sidecar-manifest.json"
    sidecar.write_text(json.dumps({"schema_version": 1, "runtime_id": "beichen-sidecar", "files": [
        {**row, "path": "_internal/runtime/gpt-sovits-minimal/" + row["path"]} for row in records
    ]}), encoding="utf-8")
    return sidecar


@pytest.mark.parametrize("program_only", [True, False])
def test_stager_keeps_only_the_selected_frozen_files_without_rewriting_the_origin(fixture, program_only):
    if program_only:
        # This excluded member is neither read nor needed by the new projection.
        (fixture.source / PYTHON_FILES[0]).unlink()
    result = stage(fixture, "-LocalOnly", "-ResourceRoot", fixture.resource,
                   *(('-ProgramOnly',) if program_only else ()))
    assert result.returncode == 0, result.stderr
    assert "LOCAL ONLY; no public redistribution approval" in result.stdout
    receipt = PROVENANCE if program_only else LEGACY
    expected = set(PROGRAM_FILES) | {receipt}
    if not program_only:
        expected.update(PYTHON_FILES)
    observed = {path.relative_to(fixture.native).as_posix(): path.read_bytes()
                for path in fixture.native.rglob("*") if path.is_file()}
    assert set(observed) == expected
    assert observed.pop(receipt) == fixture.manifest == (fixture.source / LEGACY).read_bytes()
    assert all(payload == fixture.payloads[name] for name, payload in observed.items())
    assert (fixture.native / "python-runtime").exists() == (not program_only)
    bind_sidecar(fixture, program_only)
    checked = verify_inventory(fixture)
    assert checked.returncode == 0, checked.stderr
    assert checked.stdout.strip() == ("NO_EXEMPTIONS" if program_only else "LEGACY_EXEMPTIONS")


def test_program_only_preflight_keeps_original_source_and_redistribution_gates(fixture):
    result = stage(fixture, "-ProgramOnly", "-ManifestOnly")
    assert result.returncode != 0 and "Redistribution review is incomplete" in result.stderr
    path = fixture.source / LEGACY
    path.write_bytes(fixture.manifest + b"\n")
    result = stage(fixture, "-ProgramOnly", "-ManifestOnly", "-LocalOnly")
    assert result.returncode != 0 and "not the approved verified source" in result.stderr
    assert not fixture.candidate.exists()


@pytest.mark.parametrize("version", ["0.2.1", "0.2.2"])
def test_bundled_release_admits_only_exact_native_program_not_the_legacy_full_environment(fixture, version):
    blocked = stage(fixture, "-ManifestOnly", "-ReleaseVersion", version)
    assert blocked.returncode != 0 and "Redistribution review is incomplete" in blocked.stderr
    (fixture.source / PYTHON_FILES[0]).unlink()
    staged = stage(fixture, "-ProgramOnly", "-ReleaseVersion", version, "-ResourceRoot", fixture.resource)
    assert staged.returncode == 0, staged.stderr
    assert not (fixture.native / "python-runtime").exists()
    assert (fixture.native / PROVENANCE).read_bytes() == fixture.manifest
    assert (fixture.native / "minimal/LICENSE").read_bytes() == fixture.payloads["minimal/LICENSE"]
    assert (fixture.native / "licenses/NOTICE.txt").read_bytes() == fixture.payloads["licenses/NOTICE.txt"]
    notice = fixture.source / "licenses/NOTICE.txt"
    notice.write_bytes(notice.read_bytes()[::-1])
    verified = stage(fixture, "-ProgramOnly", "-ReleaseVersion", version, "-VerifyOnly")
    assert verified.returncode != 0 and "Manifest file digest mismatch" in verified.stderr


def test_program_only_copy_uses_the_pinned_hash_not_only_size(fixture):
    path = fixture.source / "minimal/run_inference.py"
    path.write_bytes(b"X" * path.stat().st_size)
    result = stage(fixture, "-ProgramOnly", "-LocalOnly", "-ResourceRoot", fixture.resource)
    assert result.returncode != 0 and "Manifest file digest mismatch" in result.stderr
    assert not (fixture.native / PROVENANCE).exists()


@pytest.mark.parametrize("mutation,error", [
    ("empty-python", "contains an unlisted directory"),
    ("extra-exe", "contains an unlisted or changed file"),
    ("missing-data", "files are missing"),
    ("sidecar-pin", "sidecar binding differs"),
    ("source-pin", "not the approved verified source"),
    ("both-manifests", "cannot coexist"),
])
def test_projected_inventory_cannot_claim_legacy_paths_or_altered_provenance(fixture, mutation, error):
    for name in PROGRAM_FILES:
        target = fixture.native / name
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(fixture.payloads[name])
    (fixture.native / PROVENANCE).write_bytes(fixture.manifest)
    sidecar = bind_sidecar(fixture, program_only=True)
    if mutation == "empty-python":
        (fixture.native / "python-runtime").mkdir()
    elif mutation == "extra-exe":
        (fixture.native / "minimal/rogue.exe").write_bytes(b"unknown")
    elif mutation == "missing-data":
        (fixture.native / PROGRAM_FILES[-1]).unlink()
    elif mutation == "sidecar-pin":
        doc = json.loads(sidecar.read_bytes())
        doc["files"][0]["sha256"] = "0" * 64
        sidecar.write_text(json.dumps(doc), encoding="utf-8")
    elif mutation == "source-pin":
        (fixture.native / PROVENANCE).write_bytes(fixture.manifest + b"\n")
    else:
        (fixture.native / LEGACY).write_bytes(fixture.manifest)
    result = verify_inventory(fixture)
    assert result.returncode != 0 and error in result.stderr


def test_candidate_selects_program_projection_only_under_explicit_v2():
    builder = (ROOT / "tools/release/build-windows-test-candidate.ps1").read_text(encoding="utf-8")
    assert "$externalSoVitsEnvironment = $DependencyCatalogSchemaVersion -eq '2'" in builder
    assert "program_only = $externalSoVitsEnvironment" in builder
    assert builder.count("-ProgramOnly:$nativeStage.program_only") == 2
    assert "if ($nativeStage.program_only -and -not (Test-NativeSovitsProgramPath ([string]$entry.path)))" in builder
    verifier = (ROOT / "tools/release/verify-windows-test-candidate.ps1").read_text(encoding="utf-8")
    assert "requires the native SoVITS program-only projection and bundled model manifest" in verifier
