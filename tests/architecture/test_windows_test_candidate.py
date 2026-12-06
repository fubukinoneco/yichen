from __future__ import annotations

import hashlib
import json
import runpy
import shutil
import subprocess
from pathlib import Path

import pytest


ROOT = Path(__file__).resolve().parents[2]


def test_windows_test_candidate_is_portable_and_stages_only_runtime_dependencies() -> (
    None
):
    source = (ROOT / "tools/release/build-windows-test-candidate.ps1").read_text(
        encoding="utf-8"
    )
    package = json.loads((ROOT / "package.json").read_text(encoding="utf-8"))

    assert (
        package["scripts"]["release:windows:test-candidate"]
        == "pwsh -NoProfile -ExecutionPolicy Bypass -File "
        "tools/release/build-windows-test-candidate.ps1"
    )
    assert (
        package["scripts"]["release:windows:verify-candidate"]
        == "pwsh -NoProfile -ExecutionPolicy Bypass -File "
        "tools/release/verify-windows-test-candidate.ps1"
    )
    assert '"build\\yichen-v0.1.0-windows-x64"' in source
    assert "Test-IsChildPath" in source
    assert "Windows test candidate must be staged inside build/ or dist/" in source
    assert "release-target-safety.ps1" in source
    assert '$desktopFeatures = if ($TemporaryAuthBypassCapable)' in source
    assert '"custom-protocol,temporary-auth-bypass"' in source
    assert (
        "cargo build -p yichen-desktop --release --features $desktopFeatures "
        "--locked --offline"
    ) in source
    assert "assert-frontend-dev-server-stopped.ps1" in source
    assert "check-windows-executable.ps1" in source
    assert '"yichen.exe"' in source
    assert '"runtime/beichen-sidecar"' in source
    assert '"runtime/llm-workbench-sidecar"' in source
    assert '"runtime/postgresql"' in source
    assert "stage-postgresql.ps1" in source
    assert "must not contain pre-created personal data" in source
    assert 'version = $ReleaseVersion' in source
    assert "Join-Path $projectRoot 'package.json'" in source
    assert '-PackageVersion $ReleaseVersion' in source
    assert "New-Object System.Text.UTF8Encoding($false)" in source
    assert "[System.IO.File]::WriteAllText" in source
    assert 'if ($TemporaryAuthBypassCapable)' in source
    assert '"LOCAL-TEST.txt"' in source
    assert '[string]$PackageProfile = "test"' in source
    assert '[switch]$IncludeModelAssets' in source
    assert '[string]$ModelAssetRoot = "build\\model-assets"' in source
    assert 'if ($PackageProfile -eq "official" -or $IncludeModelAssets)' in source
    assert '"stage-windows-model-assets.ps1"' in source
    assert '"stage-windows-ocr-runtime.ps1"' in source
    assert '"runtime/ocr-runtime"' in source
    assert '"not-staged"' in source
    assert 'model_assets = if ($PackageProfile -eq "official" -or $IncludeModelAssets) { "embedded" } else { "not-staged" }' in source


def test_windows_test_candidate_verifier_uses_only_the_staged_runtime() -> None:
    source = (
        ROOT / "tools/release/verify-windows-test-candidate.ps1"
    ).read_text(encoding="utf-8")

    assert '"yichen-release-manifest.json"' in source
    assert '"yichen.exe"' in source
    assert '"runtime\\beichen-sidecar"' in source
    assert '"runtime\\beichen-sidecar-manifest.json"' in source
    assert '"runtime\\llm-workbench-sidecar"' in source
    assert '"runtime\\llm-workbench-sidecar-manifest.json"' in source
    assert '"runtime\\ocr-runtime"' in source
    assert '"runtime\\ocr-runtime-manifest.json"' in source
    assert '"runtime\\postgresql"' in source
    assert "$manifest.product -ne $productName" in source
    assert "[System.IO.File]::ReadAllBytes($manifestPath)" in source
    assert "manifest must be UTF-8 without BOM" in source
    assert "New-Object System.Text.UTF8Encoding($false, $true)" in source
    assert "Temporary-auth Windows test candidate is missing LOCAL-TEST.txt" in source
    assert "Non-temporary-auth Windows test candidate must not contain LOCAL-TEST.txt" in source
    assert "[char]0x6613" in source and "[char]0x8fb0" in source
    assert 'manifest.version -ne $ReleaseVersion' in source
    assert "Join-Path $projectRoot 'package.json'" in source
    assert '-PackageVersion $ReleaseVersion' in source
    assert "check-release-purity.ps1" in source
    assert "smoke-desktop-launch.ps1" in source
    assert "check-windows-executable.ps1" in source
    assert "-ValidateFrontend" in source
    assert "assert-frontend-dev-server-stopped.ps1" in source
    assert "smoke-beichen-sidecar-integration.py" in source
    assert "--supervised-timeout-seconds 120" in source
    assert "verify-beichen-sidecar-manifest.ps1" in source
    assert "verify-llm-workbench-sidecar.ps1" in source
    assert "--example verify_resource_index_tool_packages" in source
    assert "$toolPackageRoot" in source
    assert "$env:YICHEN_POSTGRES_RUNTIME = $postgresRuntime" in source
    assert "--test real_cluster --test real_process --test real_database" in source
    assert '[switch]$IncludeModelAssets' in source
    assert '$expectModelAssets = $PackageProfile -eq "official" -or $IncludeModelAssets' in source
    assert '$manifest.package_profile -ne $PackageProfile' in source
    assert '$modelManifest.profile -cne $modelAssetProfile' in source
    assert 'Test candidate build must not stage or link model assets' in source
    assert 'Model-complete candidate model asset manifest is unavailable' in source
    assert 'Model-complete candidate model asset manifest does not match staged content' in source
    assert 'Candidate OCR runtime must not contain model payloads' in source
    assert 'NotoSansSC-VF.ttf' in source
    assert 'LICENSE-NOTO-CJK-OFL-1.1.txt' in source


def test_windows_candidate_verifier_runs_frozen_vision_from_an_isolated_desktop_cwd() -> None:
    source = (
        ROOT / "tools/release/verify-windows-test-candidate.ps1"
    ).read_text(encoding="utf-8")
    start = source.index("$visionProbeParent =")
    end = source.index("$localRuntimeLayout =", start)
    verifier = source.index('"tools\\sidecar\\verify-llm-workbench-sidecar.ps1"', end)
    assert "$DependencyCatalogSchemaVersion -eq '2'" in source[end:verifier]
    assert "-LocalRuntimeLayout $localRuntimeLayout" in source[verifier:]
    probe = source[start:end]

    assert '[System.IO.Path]::GetTempPath()' in probe
    assert "must be outside the repository" in probe
    assert "$env:PATH = \"\"" in probe
    assert "Remove-Item Env:PYTHONHOME" in probe
    assert "Remove-Item Env:PYTHONPATH" in probe
    assert "$visionStartInfo.FileName = $sidecarExecutable" in probe
    assert "--vision-control-utility quick-capture" in probe
    assert '--data-root `"$visionDataRoot`"' in probe
    assert '--resource-root `"$sidecarResourceRoot`"' in probe
    assert "--list-targets" in probe
    assert "$visionStartInfo.WorkingDirectory = $visionProbeRoot" in probe
    assert "$visionStartInfo.RedirectStandardOutput = $true" in probe
    assert "$visionStartInfo.RedirectStandardError = $true" in probe
    assert "WaitForExit(30000)" in probe
    assert "$visionProcess.ExitCode -ne 0" in probe
    assert "exceeded its output limit" in probe
    assert "ConvertFrom-Json -ErrorAction Stop" in probe
    assert "@($visionTargets.displays).Count -lt 1" in probe
    assert "python " not in probe.lower()


def test_model_staging_keeps_program_dependencies_out_of_model_assets() -> None:
    model_stage = (ROOT / "tools/release/stage-windows-model-assets.ps1").read_text(
        encoding="utf-8"
    )
    runtime_stage = (ROOT / "tools/release/stage-windows-ocr-runtime.ps1").read_text(
        encoding="utf-8"
    )

    assert 'Join-Path $source "models"' in model_stage
    assert 'Join-Path $candidateModels "models"' in model_stage
    assert '"python-runtime\\paddle"' not in model_stage
    assert '"build\\ocr-runtime-source"' in runtime_stage
    assert '"python-runtime"' in runtime_stage
    assert '"assets"' in runtime_stage
    assert '"NotoSansSC-VF.ttf"' in runtime_stage
    assert '"OFL-1.1"' in runtime_stage
    assert '".gguf", ".safetensors", ".pdiparams"' in runtime_stage


def test_official_model_tree_digest_uses_locale_independent_ordering() -> None:
    stage = (ROOT / "tools/release/stage-windows-model-assets.ps1").read_text(
        encoding="utf-8"
    )
    verifier = (ROOT / "tools/release/verify-windows-test-candidate.ps1").read_text(
        encoding="utf-8"
    )

    assert "$sourceRelativePaths.Sort([System.StringComparer]::Ordinal)" in stage
    assert "$modelRelativePaths.Sort([System.StringComparer]::Ordinal)" in verifier


def test_model_assets_are_opt_in_for_v1_test_candidates_and_required_for_v2() -> None:
    build = (ROOT / "tools/release/build-windows-test-candidate.ps1").read_text(
        encoding="utf-8"
    )
    verifier = (ROOT / "tools/release/verify-windows-test-candidate.ps1").read_text(
        encoding="utf-8"
    )
    stage = (ROOT / "tools/release/stage-windows-model-assets.ps1").read_text(
        encoding="utf-8"
    )

    assert '[ValidateSet("test", "official", "internal")]' in build
    assert '[ValidateSet("test", "official", "internal")]' in verifier
    assert '[ValidateSet("test", "official", "internal")]' in stage
    assert 'Test-Path -LiteralPath (Join-Path $source $entry.Value) -PathType Leaf' in stage
    assert 'if ($PackageProfile -eq "official" -or $IncludeModelAssets)' in build
    assert '$expectModelAssets = $PackageProfile -eq "official" -or $IncludeModelAssets' in verifier
    assert 'model_assets = if ($PackageProfile -eq "official" -or $IncludeModelAssets) { "embedded" } else { "not-staged" }' in build
    assert '$manifest.package_profile -ne $PackageProfile' in verifier
    assert "if ($externalSoVitsEnvironment) { $IncludeModelAssets = $true }" in build
    assert "-Profile $modelAssetProfile" in build
    assert '$modelManifest.profile -ne $modelAssetProfile' in verifier
    for required_entry in (
        'pp_ocr_detector_params',
        'pp_ocr_detector_graph',
        'pp_ocr_recognizer_params',
        'pp_ocr_recognizer_graph',
        'deepseek_ocr_index',
        'deepseek_ocr_weights',
        'deepseek_ocr_config',
    ):
        assert required_entry in stage
        assert required_entry in verifier
    for retired_entry in ("qwen_0_8b", "qwen_2b"):
        assert retired_entry not in stage
        assert retired_entry not in verifier


PP_OCR_MODEL_FILES = {
    "pp_ocr_detector_params": "ocr/pp-ocrv5/det/inference.pdiparams",
    "pp_ocr_detector_graph": "ocr/pp-ocrv5/det/inference.json",
    "pp_ocr_recognizer_params": "ocr/pp-ocrv5/rec/inference.pdiparams",
    "pp_ocr_recognizer_graph": "ocr/pp-ocrv5/rec/inference.json",
}
DEEPSEEK_OCR_MODEL_FILES = {
    "deepseek_ocr_index": "ocr/deepseek-ocr/model.safetensors.index.json",
    "deepseek_ocr_weights": "ocr/deepseek-ocr/model-00001-of-000001.safetensors",
    "deepseek_ocr_config": "ocr/deepseek-ocr/config.json",
}
QWEN_MODEL_ID = "qwen3_5_0_8b_q8_0"
QWEN_MODEL_PATH = "qwen3.5-0.8b-q8_0/Qwen3.5-0.8B-Q8_0.gguf"
QWEN_SHARED_CATALOG = "core/shared/local_llm/local_llm_assets.json"
QWEN_LEGACY_CATALOG = "core/yichen_llm_workbench/local_deploy/local_llm_assets.json"


def _candidate_model_inventory(models_root: Path) -> dict[str, int | str]:
    files = sorted(
        (path for path in models_root.rglob("*") if path.is_file()),
        key=lambda path: path.relative_to(models_root).as_posix(),
    )
    tree = hashlib.sha256()
    total_bytes = 0
    for path in files:
        payload = path.read_bytes()
        relative = path.relative_to(models_root).as_posix()
        tree.update(
            f"{relative}\0{len(payload)}\0{hashlib.sha256(payload).hexdigest()}\n".encode("utf-8")
        )
        total_bytes += len(payload)
    return {"file_count": len(files), "total_bytes": total_bytes, "tree_sha256": tree.hexdigest()}


def _write_candidate_models(candidate: Path, profile: str) -> tuple[Path, Path, dict]:
    models_root = candidate / "runtime/model-assets/models"
    assets = {**PP_OCR_MODEL_FILES, QWEN_MODEL_ID: QWEN_MODEL_PATH}
    if profile != "internal":
        assets.update(DEEPSEEK_OCR_MODEL_FILES)
    for relative in (*assets.values(), "ocr/pp-ocrv5/README.md", "ocr/pp-ocrv5/det/inference.yml"):
        path = models_root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(f"fixture:{relative}".encode("utf-8"))
    qwen_file = models_root / QWEN_MODEL_PATH
    qwen_payload = qwen_file.read_bytes()
    asset_catalog_path = candidate / QWEN_LEGACY_CATALOG
    asset_catalog_path.parent.mkdir(parents=True, exist_ok=True)
    asset_catalog_path.write_text(json.dumps({"models": [{
        "model_id": QWEN_MODEL_ID,
        "directory": f"models/{qwen_file.parent.name}",
        "file": {
            "path": qwen_file.name,
            "size": len(qwen_payload),
            "sha256": hashlib.sha256(qwen_payload).hexdigest(),
        },
    }]}), encoding="utf-8")
    manifest = {
        "schema_version": 1,
        "profile": profile,
        "source_kind": "embedded",
        "present": list(assets),
        "missing": [],
        **_candidate_model_inventory(models_root),
    }
    manifest_path = candidate / "yichen-model-assets-manifest.json"
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    return models_root, manifest_path, manifest


def _run_candidate_model_gate(candidate: Path, profile: str, schema_version: str = "1") -> subprocess.CompletedProcess[str]:
    pwsh = shutil.which("pwsh")
    assert pwsh is not None

    def literal(value: Path | str) -> str:
        return "'" + str(value).replace("'", "''") + "'"

    # Execute the verifier's actual model gate without unrelated app/runtime probes.
    command = "\n".join(
        (
            "$ErrorActionPreference = 'Stop'",
            "Set-StrictMode -Version Latest",
            f"$PackageProfile = {literal(profile)}",
            f"$DependencyCatalogSchemaVersion = {literal(schema_version)}",
            f"$projectRoot = {literal(candidate)}",
            "$expectModelAssets = $true",
            f"$modelAssetRoot = {literal(candidate / 'runtime/model-assets')}",
            f"$modelAssetManifest = {literal(candidate / 'yichen-model-assets-manifest.json')}",
            "$tokens = $null",
            "$parseErrors = $null",
            f"$ast = [System.Management.Automation.Language.Parser]::ParseFile({literal(ROOT / 'tools/release/verify-windows-test-candidate.ps1')}, [ref]$tokens, [ref]$parseErrors)",
            "if ($parseErrors.Count -ne 0) { throw 'Verifier AST has parse errors' }",
            "$profileAssignment = @($ast.EndBlock.Statements | Where-Object {",
            "  $_ -is [System.Management.Automation.Language.AssignmentStatementAst] -and",
            "  $_.Left.Extent.Text -ceq '$modelAssetProfile'",
            "})",
            "if ($profileAssignment.Count -ne 1) { throw 'Expected exactly one model profile selection' }",
            ". ([scriptblock]::Create($profileAssignment[0].Extent.Text))",
            "$modelGate = @($ast.EndBlock.Statements | Where-Object {",
            "  $_ -is [System.Management.Automation.Language.IfStatementAst] -and",
            "  $_.Clauses[0].Item1.Extent.Text -ceq '$expectModelAssets' -and",
            "  $_.Extent.Text.Contains('$expectedModelEntries')",
            "})",
            "if ($modelGate.Count -ne 1) { throw 'Expected exactly one model inventory gate' }",
            "& ([scriptblock]::Create($modelGate[0].Extent.Text))",
        )
    )
    return subprocess.run(
        [pwsh, "-NoProfile", "-Command", command],
        capture_output=True, text=True, encoding="utf-8", errors="replace", check=False,
    )


@pytest.mark.parametrize("profile,schema,asset_profile", [
    ("internal", "1", "internal"), ("official", "1", "official"), ("test", "1", "test"),
    ("internal", "2", "internal"), ("test", "2", "internal"),
])
def test_model_verifier_accepts_the_exact_profile_inventory(tmp_path: Path, profile: str, schema: str, asset_profile: str) -> None:
    _write_candidate_models(tmp_path, asset_profile)
    result = _run_candidate_model_gate(tmp_path, profile, schema)
    assert result.returncode == 0, result.stderr


@pytest.mark.parametrize(
    "relative, directory",
    [
        ("ocr/deepseek-ocr/model.safetensors", False),
        ("ocr/deepseek-ocr", True),
        ("other-model", True),
        ("ocr/pp-ocrv5-extra/model.bin", False),
        ("ocr/pp-ocrv5-extra", True),
        ("ocr/unselected.json", False),
        ("unselected.bin", False),
        ("qwen3.5-2b-q8_0/Qwen3.5-2B-Q8_0.gguf", False),
        ("ocr/pp-ocrv5/qwen3.5-2b-q8_0", True),
        ("ocr/pp-ocrv5/extra/other.gguf", False),
        ("ocr/pp-ocrv5/qwen3.5-0.8b-q8_0", True),
        ("qwen3.5-0.8b-q8_0/extra.bin", False),
    ],
)
def test_internal_model_verifier_rejects_unselected_files_and_empty_directories(
    tmp_path: Path, relative: str, directory: bool,
) -> None:
    models_root, manifest_path, manifest = _write_candidate_models(tmp_path, "internal")
    unselected = models_root / relative
    if directory:
        unselected.mkdir(parents=True)
    else:
        unselected.parent.mkdir(parents=True, exist_ok=True)
        unselected.write_bytes(b"unselected")
    manifest.update(_candidate_model_inventory(models_root))
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    result = _run_candidate_model_gate(tmp_path, "internal")
    assert result.returncode != 0
    assert "must contain only the selected OCR trees and the canonical bundled Qwen model" in result.stderr
    assert unselected.exists(), "verification rejects, never erases unselected data"


@pytest.mark.parametrize(
    "profile, present",
    [
        ("internal", [*PP_OCR_MODEL_FILES, QWEN_MODEL_ID, *DEEPSEEK_OCR_MODEL_FILES]),
        ("internal", [*PP_OCR_MODEL_FILES, "unknown_model"]),
        ("internal", [*PP_OCR_MODEL_FILES, "qwen3_5_2b_q8_0"]),
        ("internal", [*PP_OCR_MODEL_FILES, QWEN_MODEL_ID.upper()]),
        ("internal", [*PP_OCR_MODEL_FILES, QWEN_MODEL_ID, QWEN_MODEL_ID]),
        ("official", [*PP_OCR_MODEL_FILES, QWEN_MODEL_ID]),
        ("test", [*PP_OCR_MODEL_FILES, QWEN_MODEL_ID]),
    ],
)
def test_model_verifier_requires_exact_profile_keys(
    tmp_path: Path, profile: str, present: list[str],
) -> None:
    _, manifest_path, manifest = _write_candidate_models(tmp_path, profile)
    manifest["present"] = present
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    result = _run_candidate_model_gate(tmp_path, profile)
    assert result.returncode != 0
    assert "model asset manifest does not match staged content" in result.stderr


@pytest.mark.parametrize("relative", [QWEN_MODEL_PATH, PP_OCR_MODEL_FILES["pp_ocr_detector_graph"]])
def test_model_verifier_requires_each_canonical_file(tmp_path: Path, relative: str) -> None:
    models_root, manifest_path, manifest = _write_candidate_models(tmp_path, "internal")
    (models_root / relative).unlink()
    manifest.update(_candidate_model_inventory(models_root))
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    result = _run_candidate_model_gate(tmp_path, "internal", "2")
    assert result.returncode != 0
    assert f"missing a required model asset: {relative}" in result.stderr


def test_model_verifier_rejects_qwen_filename_with_wrong_case(tmp_path: Path) -> None:
    models_root, manifest_path, manifest = _write_candidate_models(tmp_path, "internal")
    qwen_file = models_root / QWEN_MODEL_PATH
    payload = qwen_file.read_bytes()
    qwen_file.unlink()
    qwen_file.with_name(qwen_file.name.lower()).write_bytes(payload)
    manifest.update(_candidate_model_inventory(models_root))
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    result = _run_candidate_model_gate(tmp_path, "internal", "2")
    assert result.returncode != 0
    assert "must contain only the selected OCR trees and the canonical bundled Qwen model" in result.stderr


def test_model_verifier_pins_qwen_bytes_independently_of_candidate_inventory(tmp_path: Path) -> None:
    models_root, manifest_path, manifest = _write_candidate_models(tmp_path, "internal")
    before = _run_candidate_model_gate(tmp_path, "internal", "2")
    assert before.returncode == 0, before.stderr
    qwen_file = models_root / QWEN_MODEL_PATH
    payload = qwen_file.read_bytes()
    qwen_file.write_bytes(bytes([payload[0] ^ 1]) + payload[1:])
    manifest.update(_candidate_model_inventory(models_root))
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    result = _run_candidate_model_gate(tmp_path, "internal", "2")
    assert result.returncode != 0
    assert "Bundled Qwen content integrity does not match its asset manifest" in result.stderr


@pytest.mark.parametrize("invalid", ["wrong_type", "retired_model"])
def test_model_verifier_does_not_fall_back_from_an_invalid_shared_qwen_pin(tmp_path: Path, invalid: str) -> None:
    _write_candidate_models(tmp_path, "internal")
    shared = tmp_path / QWEN_SHARED_CATALOG
    shared.parent.mkdir(parents=True)
    catalog = json.loads((tmp_path / QWEN_LEGACY_CATALOG).read_text(encoding="utf-8"))
    if invalid == "wrong_type":
        catalog["models"][0]["file"]["size"] = str(catalog["models"][0]["file"]["size"])
        expected_error = "noncanonical bundled Qwen metadata"
    else:
        catalog["models"].append({"model_id": "qwen3_5_2b_q8_0"})
        expected_error = "invalid or retired model inventory"
    shared.write_text(json.dumps(catalog), encoding="utf-8")
    result = _run_candidate_model_gate(tmp_path, "internal", "2")
    assert result.returncode != 0
    assert expected_error in result.stderr


@pytest.mark.parametrize(
    "field, value",
    [
        ("schema_version", 0),
        ("profile", "official"),
        ("source_kind", "external"),
        ("missing", ["pp_ocr_detector_params"]),
        ("file_count", 999),
        ("file_count", "7"),
        ("total_bytes", 999),
        ("tree_sha256", "0" * 64),
    ],
)
def test_internal_model_verifier_preserves_manifest_integrity_checks(
    tmp_path: Path, field: str, value: object,
) -> None:
    _, manifest_path, manifest = _write_candidate_models(tmp_path, "internal")
    manifest[field] = value
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    result = _run_candidate_model_gate(tmp_path, "internal")
    assert result.returncode != 0
    assert "model asset manifest does not match staged content" in result.stderr


def test_native_sovits_assets_use_an_explicit_single_copy_before_program_sealing() -> None:
    source = (ROOT / "tools/release/build-windows-test-candidate.ps1").read_text(
        encoding="utf-8"
    )
    assert "[string]$SoVitsNativeAssetSourceRoot" in source
    assert "[switch]$SoVitsNativeAssetsLocalOnly" in source
    guard = source.index("if ($SoVitsNativeAssetsLocalOnly")
    assert guard < source.index('"assert-frontend-dev-server-stopped.ps1"')
    guard_block = source[guard:source.index("$projectRoot =", guard)]
    assert '(-not $hasSoVitsNativeAssets -and -not $hasSoVitsNativeRuntime) -or $PackageProfile -eq "official"' in guard_block
    copy = source.index("Copy-Item -LiteralPath $sidecarBundle")
    loop = "foreach ($nativeStage in $nativeStages)"
    preflight, assembly = source.index(loop), source.index(loop, copy)
    stager = "stage-windows-sovits-native-files.ps1"
    stage = source.index(stager, assembly)
    manifest = source.index("$candidateSidecarManifest.files =")
    seal = source.index("& $maintenanceExecutable seal $candidateRoot")
    assert preflight < copy < assembly < stage < manifest < seal
    assert source[preflight:copy].count(stager) == 1 and "-ManifestOnly" in source[preflight:copy]
    assert source[assembly:seal].count(stager) == 1 and "-ManifestOnly" not in source[assembly:seal]
    assert '-Kind $nativeStage.kind -SourceRoot $nativeSource -ResourceRoot $nativeResourceRoot' in source[assembly:manifest]
    assert '-LocalOnly:$SoVitsNativeAssetsLocalOnly -ProgramOnly:$nativeStage.program_only' in source[assembly:manifest]
    assert '$nativeResourceRoot = Join-Path $runtimeRoot "beichen-sidecar\\_internal"' in source
    assert '"stage-windows-sovits-runtime.ps1"' not in source
    assert "$nativeAssetStagingExitCode -ne 0" in source
    assert "sha256 = [string]$entry.sha256" in source
    assert "Get-Sha256Hex -LiteralPath $nativeManifestPath" in source
    assert "Native SoVITS assets conflict with the Beichen sidecar manifest" in source


@pytest.mark.parametrize(
    "profile, source, local_only, accepted",
    [
        ("test", "", False, True),
        ("test", "", True, False),
        ("test", "models/sovits-native", True, True),
        ("official", "models/sovits-native", False, True),
        ("official", "models/sovits-native", True, False),
    ],
)
def test_native_sovits_local_only_guard_precedes_all_build_work(
    profile: str, source: str, local_only: bool, accepted: bool
) -> None:
    pwsh = shutil.which("pwsh")
    assert pwsh is not None
    builder = (ROOT / "tools/release/build-windows-test-candidate.ps1").read_text(
        encoding="utf-8"
    )
    guard = builder.split("$hasSoVitsNativeAssets =", 1)[1].split(
        "$projectRoot =", 1
    )[0]
    def invoke(selected_profile: str) -> subprocess.CompletedProcess[str]:
        command = "\n".join(
            (
                '$ErrorActionPreference = "Stop"',
                "Set-StrictMode -Version Latest",
                f"$PackageProfile = '{selected_profile}'",
                "$DependencyCatalogSchemaVersion = '1'",
                "$SourceExportReceipt = $SourceExportSha256 = $null",
                "$SoVitsNativeRuntimeSourceRoot = ''",
                f"$SoVitsNativeAssetSourceRoot = '{source}'",
                f"$SoVitsNativeAssetsLocalOnly = ${str(local_only).lower()}",
                "$hasSoVitsNativeAssets =" + guard,
            )
        )
        return subprocess.run(
            [pwsh, "-NoProfile", "-Command", command],
            capture_output=True, text=True, encoding="utf-8", check=False,
        )

    result = invoke(profile)
    assert (result.returncode == 0) is accepted, result.stderr
    if not accepted:
        assert "explicit source and a test or internal package profile" in result.stderr
        if profile == "official":
            for local_profile in ("test", "internal"):
                local = invoke(local_profile)
                assert local.returncode == 0, local.stderr


@pytest.mark.parametrize("outcome", ["complete", "stage-failed", "conflict"])
def test_native_sovits_candidate_manifest_extends_only_verified_asset_inventory(
    tmp_path: Path, outcome: str
) -> None:
    pwsh = shutil.which("pwsh")
    assert pwsh is not None
    runtime = tmp_path / "candidate" / "runtime"
    bundle = runtime / "beichen-sidecar"
    bundle.mkdir(parents=True)
    (bundle / "beichen-sidecar.exe").write_bytes(b"existing-sidecar")
    baseline = {
        "schema_version": 1,
        "runtime_id": "beichen-sidecar",
        "runtime_version": "0.1.0",
        "platform": "windows-x86_64",
        "packager": "pyinstaller-6.21.0",
        "files": [
            {
                "path": "beichen-sidecar.exe",
                "length": 16,
                "sha256": hashlib.sha256(b"existing-sidecar").hexdigest(),
            }
        ],
    }
    native_prefix = "_internal/core/llm_core/local_deploy/models/sovits-native"
    if outcome == "conflict":
        baseline["files"].append(
            {"path": f"{native_prefix}/official-base/GPT.ckpt", "length": 1, "sha256": "0" * 64}
        )
    manifest_path = runtime / "beichen-sidecar-manifest.json"
    original_manifest = json.dumps(baseline).encode("utf-8")
    manifest_path.write_bytes(original_manifest)
    native_source = tmp_path / "native-source"
    native_source.mkdir()
    native_files = []
    for relative, payload in (
        ("official-base/GPT.ckpt", b"gpt"),
        ("official-base/SoVITS.pth", b"sovits"),
        ("official-base/voice.json", b'{"voice_id":"official-base"}'),
        ("licenses/NOTICE.txt", b"retained license"),
    ):
        path = native_source / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(payload)
        native_files.append(
            {"path": relative, "length": len(payload), "sha256": hashlib.sha256(payload).hexdigest()}
        )
    native_manifest_name = "sovits-native-assets-manifest.json"
    (native_source / native_manifest_name).write_text(
        json.dumps({"schema_version": 2, "kind": "assets", "files": native_files}),
        encoding="utf-8",
    )
    release_scripts = tmp_path / "release-scripts"
    release_scripts.mkdir()
    # Only the builder's wiring is under test here, not large model preparation or compilation.
    stub = "\n".join(
        (
            "param([string]$Kind, [string]$SourceRoot, [string]$ResourceRoot, [switch]$LocalOnly, [switch]$ProgramOnly)",
            "if ($Kind -cne 'assets' -or $ProgramOnly) { throw 'Expected a complete native model projection' }",
            f"if ('{outcome}' -eq 'stage-failed') {{ $global:LASTEXITCODE = 19; return }}",
            "$ErrorActionPreference = 'Stop'",
            "$target = Join-Path $ResourceRoot 'core/llm_core/local_deploy/models/sovits-native'",
            "[void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($target))",
            "Copy-Item -LiteralPath $SourceRoot -Destination $target -Recurse",
            "[pscustomobject]@{source = $SourceRoot; resource = $ResourceRoot; local_only = [bool]$LocalOnly} |",
            "  ConvertTo-Json | Set-Content -LiteralPath (Join-Path $ResourceRoot 'invocation.json')",
        )
    )
    (release_scripts / "stage-windows-sovits-native-files.ps1").write_text(stub, encoding="utf-8")

    def literal(path: Path) -> str:
        return "'" + str(path).replace("'", "''") + "'"

    builder = ROOT / "tools/release/build-windows-test-candidate.ps1"
    script = builder.read_text(encoding="utf-8")
    stage_selection = script[script.index("$nativeStages = @()"):script.index("foreach ($nativeStage in $nativeStages)")]
    command = "\n".join(
        (
            "$ErrorActionPreference = 'Stop'",
            "Set-StrictMode -Version Latest",
            f"$projectRoot = {literal(ROOT)}",
            f"$PSScriptRoot = {literal(release_scripts)}",
            f"$runtimeRoot = {literal(runtime)}",
            f"$SoVitsNativeAssetSourceRoot = {literal(native_source)}",
            "$hasSoVitsNativeAssets = $true",
            "$hasSoVitsNativeRuntime = $false",
            "$SoVitsNativeAssetsLocalOnly = $true",
            stage_selection,
            "function Write-BuildPhase($Phase) { if ($Phase -cne 'native-assets-staging') { throw 'Unexpected stage' } }",
            "$tokens = $null",
            "$parseErrors = $null",
            f"$ast = [System.Management.Automation.Language.Parser]::ParseFile({literal(builder)}, [ref]$tokens, [ref]$parseErrors)",
            "if ($parseErrors.Count -ne 0) { throw 'Builder AST has parse errors' }",
            "$stage = @($ast.EndBlock.Statements | Where-Object {",
            "  $_ -is [System.Management.Automation.Language.ForEachStatementAst] -and",
            "  $_.Condition.Extent.Text -ceq '$nativeStages' -and",
            "  $_.Extent.Text.Contains('$candidateSidecarManifest.files =')",
            "})",
            "if ($stage.Count -ne 1) { throw 'Expected exactly one native asset stage' }",
            "$stageScriptPath = Join-Path $PSScriptRoot 'candidate-stage-under-test.ps1'",
            "[IO.File]::WriteAllText($stageScriptPath, $stage[0].Extent.Text)",
            "& $stageScriptPath",
        )
    )
    result = subprocess.run(
        [pwsh, "-NoProfile", "-Command", command],
        capture_output=True,
        text=True,
        encoding="utf-8",
        check=False,
    )
    if outcome != "complete":
        assert result.returncode != 0
        assert manifest_path.read_bytes() == original_manifest
        expected_error = "exit code 19" if outcome == "stage-failed" else "conflict with the Beichen sidecar manifest"
        assert expected_error in result.stderr
        return
    assert result.returncode == 0, result.stderr
    invocation_path = bundle / "_internal" / "invocation.json"
    invocation = json.loads(invocation_path.read_text(encoding="utf-8"))
    assert Path(invocation["source"]) == native_source
    assert Path(invocation["resource"]) == bundle / "_internal"
    assert invocation["local_only"] is True
    invocation_path.unlink()
    extended = json.loads(manifest_path.read_text(encoding="utf-8"))
    assert {key: value for key, value in extended.items() if key != "files"} == {
        key: value for key, value in baseline.items() if key != "files"
    }
    assert len(extended["files"]) == len(baseline["files"]) + len(native_files) + 1
    assert _run_sidecar_manifest_verifier(pwsh, bundle, manifest_path).returncode == 0
    assert not (bundle / "_internal" / "runtime" / "gpt-sovits-minimal").exists()


@pytest.mark.parametrize(
    "relative, local_only, expected_error",
    [
        ("official-base/private.pth", True, "unapproved model/reference/private voice file"),
        ("official-base/reference.wav", True, "unapproved model/reference/private voice file"),
        ("python-runtime/python.exe", True, "outside native asset layout"),
        ("official-base/private.pth", False, "Redistribution review is incomplete"),
    ],
)
def test_native_asset_stager_retains_private_runtime_and_redistribution_rejections(
    tmp_path: Path, relative: str, local_only: bool, expected_error: str
) -> None:
    pwsh = shutil.which("pwsh")
    assert pwsh is not None
    payload = tmp_path / relative
    payload.parent.mkdir(parents=True)
    payload.write_bytes(b"forbidden")
    manifest = {
        "schema_version": 2,
        "kind": "assets",
        "backend": "minimal_native",
        "runtime_id": "gpt-sovits-minimal",
        "platform": "windows-x86_64",
        "profile": "torch-2.10.0-cpu-native",
        "upstream_commit": "6916eb2e9c227aeb28468ce6fa86ad5b17ead532",
        "runner_sha256": "8e914bad2db9844a51e1a27acfbfff3c15698aa6d67a2c70b7946e6416fd2f14",
        "redistribution_review": {"status": "blocked", "evidence": []},
        "bytes": 9,
        "files": [{"path": relative, "length": 9, "sha256": hashlib.sha256(b"forbidden").hexdigest()}],
    }
    (tmp_path / "sovits-native-assets-manifest.json").write_text(
        json.dumps(manifest), encoding="utf-8"
    )
    command = [
        pwsh, "-NoProfile", "-File", str(ROOT / "tools/release/stage-windows-sovits-native-assets.ps1"),
        "-SourceRoot", str(tmp_path), "-VerifyOnly",
    ]
    if local_only:
        command.append("-LocalOnly")
    result = subprocess.run(command, capture_output=True, text=True, encoding="utf-8", check=False)
    assert result.returncode != 0
    assert expected_error in result.stderr


def test_test_candidate_model_filter_is_exact_in_pwsh_7(
    tmp_path: Path,
) -> None:
    pwsh = shutil.which("pwsh")
    assert pwsh is not None
    source = (
        ROOT / "tools/release/verify-windows-test-candidate.ps1"
    ).read_text(encoding="utf-8")
    lines = source.splitlines()
    start = next(
        index for index, line in enumerate(lines) if "$embeddedModels =" in line
    )
    end = next(
        index
        for index in range(start + 1, len(lines))
        if lines[index].strip() == "}"
    )
    model_filter = "\n".join(line.strip() for line in lines[start : end + 1])
    assert "-Include" not in model_filter
    assert '$_ .Extension' not in model_filter
    assert "$_.Extension" in model_filter

    bundle = tmp_path / "llm-workbench-sidecar"
    nested = bundle / "nested"
    nested.mkdir(parents=True)
    (nested / "ordinary.dll").write_bytes(b"runtime")

    def run_filter() -> dict[str, object]:
        quoted_bundle = str(bundle).replace("'", "''")
        command = "\n".join(
            (
                f"$workbenchBundle = '{quoted_bundle}'",
                model_filter,
                "[pscustomobject]@{",
                "  Count = @($embeddedModels).Count",
                "  Names = @($embeddedModels | ForEach-Object { $_.Name })",
                "} | ConvertTo-Json -Compress",
            )
        )
        result = subprocess.run(
            [pwsh, "-NoProfile", "-Command", command],
            check=False,
            capture_output=True,
            text=True,
            encoding="utf-8",
        )
        assert result.returncode == 0, result.stderr
        return json.loads(result.stdout)

    assert run_filter()["Count"] == 0
    (nested / "payload.GGUF").write_bytes(b"model")
    result = run_filter()
    assert result["Count"] == 1
    assert result["Names"] == ["payload.GGUF"]


def test_release_scripts_call_script_dependencies_in_the_current_pwsh_host() -> None:
    sources = {
        path.name: path.read_text(encoding="utf-8")
        for path in (
            ROOT / "tools/release/package-windows-release.ps1",
            ROOT / "tools/release/build-windows-test-candidate.ps1",
            ROOT / "tools/release/verify-windows-test-candidate.ps1",
        )
    }

    for source in sources.values():
        assert "& powershell " not in source.lower()
        assert "& pwsh " not in source.lower()
        assert '$ErrorActionPreference = "Stop"' in source
        assert "$global:LASTEXITCODE = 0" in source
        assert "= $global:LASTEXITCODE" in source

    verifier = sources["verify-windows-test-candidate.ps1"]
    assert (
        '& (Join-Path $projectRoot "tools\\verify\\smoke-desktop-launch.ps1") '
        "-ExecutablePath $candidateExecutable -ValidateFrontend"
    ) in verifier


def test_windows_execution_baseline_requires_pwsh_7() -> None:
    package = json.loads((ROOT / "package.json").read_text(encoding="utf-8"))
    powershell_scripts = [
        command
        for command in package["scripts"].values()
        if ".ps1" in command
    ]
    assert powershell_scripts
    assert all("powershell " not in command.lower() for command in powershell_scripts)
    assert all("pwsh " in command.lower() for command in powershell_scripts)

    critical_release_entries = {
        "build-windows-test-candidate.ps1",
        "check-release-purity.ps1",
        "clean-source-worktree.ps1",
        "package-windows-release.ps1",
        "publish-release-archive.ps1",
        "release-target-safety.ps1",
        "verify-windows-test-candidate.ps1",
    }
    classify = runpy.run_path(str(ROOT / "tools/release/prepare-private-source-snapshot.py"))["classify"]
    assert classify("tools/migration/import-xingshi-history.ps1") == ("excluded", "machine_local_engineering_material")
    assert classify("tools/verify/credential-desktop-once.ps1") == ("excluded", "machine_local_credential_diagnostic")
    scripts = {
        relative: path.read_text(encoding="utf-8-sig")
        for path in sorted((ROOT / "tools").rglob("*.ps1"))
        if classify(relative := path.relative_to(ROOT).as_posix())[0] != "excluded"
    }
    for name in critical_release_entries:
        script = scripts[f"tools/release/{name}"]
        assert script.startswith("#requires -Version 7.0") or (
            "$PSVersionTable.PSVersion.Major -lt 7" in script
            and "Re-run this release entry with pwsh" in script
        ), name

    builder = scripts["tools/release/build-windows-test-candidate.ps1"]
    assert "tools/release/stage-managed-maintenance.ps1" in scripts
    assert builder.index("$PSVersionTable.PSVersion.Major -lt 7") < builder.index(
        '& (Join-Path $PSScriptRoot "stage-managed-maintenance.ps1")'
    )
    installer = package["scripts"]["release:windows:internal-installer"]
    assert installer.startswith("pwsh ") and "-File tools/release/build-windows-test-installer.ps1 " in installer
    observers = (ROOT / "tools/verify/native-session.mjs").read_text(encoding="utf-8")
    assert 'export const systemPowerShell = "pwsh.exe";' in observers
    assert 'runFile(systemPowerShell, ["-NoProfile", "-File", readonlyObserverScript' in observers
    assert 'startOwned(systemPowerShell, ["-NoProfile", "-File", fileURLToPath(new URL("./observe-owned-exit.ps1"' in observers
    assert ". (Join-Path $PSScriptRoot 'readonly-process-scope.ps1')" in scripts["tools/verify/readonly-process-observer.ps1"]

    tool_sources = "\n".join(scripts.values()).lower()
    assert "& powershell " not in tool_sources
    assert "start-process -filepath 'powershell.exe'" not in tool_sources

    firewall = (
        ROOT / "crates/yichen-platform-windows/src/firewall.rs"
    ).read_text(encoding="utf-8")
    sidecar_process = (
        ROOT / "crates/yichen-managed-sidecar/src/process.rs"
    ).read_text(encoding="utf-8")
    assert 'Command::new("powershell.exe")' not in firewall
    assert "Start-Process -FilePath 'powershell.exe'" not in firewall
    assert firewall.count("pwsh.exe") >= 4
    assert 'Path::new("powershell.exe")' not in sidecar_process
    assert sidecar_process.count('Path::new("pwsh.exe")') == 2


def test_release_frontend_preflight_rejects_a_running_dev_server() -> None:
    source = (
        ROOT / "tools/release/assert-frontend-dev-server-stopped.ps1"
    ).read_text(encoding="utf-8")

    assert '"apps\\yichen-desktop\\src-tauri\\tauri.conf.json"' in source
    assert "$tauriConfig.build.devUrl" in source
    assert '$developmentUrl.Host -ne "127.0.0.1"' in source
    assert "Get-NetTCPConnection" in source
    assert "-State Listen" in source
    assert "packaged frontend cannot be built from or verified against devUrl" in source


def test_sidecar_manifest_verifier_rejects_missing_extra_and_changed_files(
    tmp_path: Path,
) -> None:
    pwsh = shutil.which("pwsh")
    assert pwsh is not None
    bundle = tmp_path / "bundle"
    tracked = bundle / "nested" / "asset.bin"
    tracked.parent.mkdir(parents=True)
    tracked.write_bytes(b"alpha")
    manifest_path = tmp_path / "beichen-sidecar-manifest.json"
    manifest_path.write_text(
        json.dumps(
            {
                "schema_version": 1,
                "files": [
                    {
                        "path": "nested/asset.bin",
                        "length": 5,
                        "sha256": hashlib.sha256(b"alpha").hexdigest(),
                    }
                ],
            }
        ),
        encoding="utf-8",
    )

    assert _run_sidecar_manifest_verifier(pwsh, bundle, manifest_path).returncode == 0

    extra = bundle / "extra.bin"
    extra.write_bytes(b"extra")
    result = _run_sidecar_manifest_verifier(pwsh, bundle, manifest_path)
    assert result.returncode != 0
    assert "complete bundle" in result.stderr

    extra.unlink()
    tracked.unlink()
    result = _run_sidecar_manifest_verifier(pwsh, bundle, manifest_path)
    assert result.returncode != 0
    assert "file is missing" in result.stderr

    tracked.write_bytes(b"omega")
    result = _run_sidecar_manifest_verifier(pwsh, bundle, manifest_path)
    assert result.returncode != 0
    assert "hash mismatch" in result.stderr


def _run_sidecar_manifest_verifier(
    pwsh: str,
    bundle: Path,
    manifest_path: Path,
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            pwsh,
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            str(ROOT / "tools/sidecar/verify-beichen-sidecar-manifest.ps1"),
            "-Bundle",
            str(bundle),
            "-ManifestPath",
            str(manifest_path),
        ],
        check=False,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )


def test_packaged_sidecar_smoke_verifies_every_builtin_script_module() -> None:
    smoke = (
        ROOT / "tools/verify/smoke-beichen-sidecar-integration.py"
    ).read_text(encoding="utf-8")
    sidecar = (ROOT / "core/beichen_hub/sidecar.py").read_text(encoding="utf-8")

    assert '"--verify-packaged-scripts"' in smoke
    assert "verify_packaged_scripts(" in smoke
    assert "verify_packaged_script_modules" in sidecar
    assert "sidecar.packaged_scripts_unavailable" in sidecar


def test_packaged_sidecar_smoke_exercises_supervised_bootstrap_and_repair() -> None:
    smoke = (
        ROOT / "tools/verify/smoke-beichen-sidecar-integration.py"
    ).read_text(encoding="utf-8")

    assert '"--supervised-stdio"' in smoke
    assert '".yichen-generation.v1"' in smoke
    assert '".yichen-repair-shell.v1"' in smoke
    assert '"command": "begin_load"' in smoke
    assert '"command": "grant_effects"' in smoke
    assert '"system.repair_channel_control"' in smoke
    assert 'runtime_state="awaiting_grant"' in smoke
    assert 'runtime_state="ready"' in smoke
    assert "deadline = time.monotonic() + timeout_seconds" in smoke
    assert '{"type": "shutdown", "protocol_version": PROTOCOL_VERSION}' in smoke


def test_supervised_smoke_helpers_create_markers_and_enforce_ready_contract(
    tmp_path: Path,
) -> None:
    namespace = runpy.run_path(
        str(ROOT / "tools/verify/smoke-beichen-sidecar-integration.py")
    )
    write_marker = namespace["write_supervised_marker"]
    validate_health = namespace["validate_supervised_health"]
    remaining_seconds = namespace["remaining_seconds"]
    smoke_failure = namespace["SmokeFailure"]

    normal_root = tmp_path / "normal"
    normal_root.mkdir()
    write_marker(
        normal_root,
        worker_mode="normal",
        data_generation="candidate-normal-generation",
        incident_id=None,
    )
    normal_marker = json.loads(
        (normal_root / ".yichen-generation.v1").read_text(encoding="utf-8")
    )
    assert normal_marker["generation_id"] == "candidate-normal-generation"
    assert normal_marker["generation_kind"] == "first_profile"

    repair_root = tmp_path / "repair"
    repair_root.mkdir()
    write_marker(
        repair_root,
        worker_mode="repair",
        data_generation="candidate-repair-generation",
        incident_id="candidate-repair-incident",
    )
    repair_marker = json.loads(
        (repair_root / ".yichen-repair-shell.v1").read_text(encoding="utf-8")
    )
    assert repair_marker["repair_generation"] == "candidate-repair-generation"
    assert repair_marker["incident_id"] == "candidate-repair-incident"
    assert repair_marker["generation_kind"] == "repair"

    ready = {
        "protocol": "beichen-sidecar-bootstrap.v2",
        "bootstrap_contract": "beichen.supervised.v1",
        "worker_mode": "normal",
        "runtime_state": "ready",
        "status": "ready",
        "stage": "bootstrap.ready",
        "worker_generation": 1,
        "data_generation": "candidate-normal-generation",
        "effects_gate_state": "open",
        "effects_gate_enforced": True,
        "diagnostic_code": None,
    }
    validate_health(
        ready,
        worker_mode="normal",
        runtime_state="ready",
        data_generation="candidate-normal-generation",
    )
    with pytest.raises(smoke_failure, match="effects grant"):
        validate_health(
            ready | {"effects_gate_state": "closed"},
            worker_mode="normal",
            runtime_state="ready",
            data_generation="candidate-normal-generation",
        )
    with pytest.raises(smoke_failure, match="hard timeout"):
        remaining_seconds(0.0)


def test_candidate_tool_packages_use_the_rust_manifest_resolver() -> None:
    verifier = (
        ROOT / "tools/release/verify-windows-test-candidate.ps1"
    ).read_text(encoding="utf-8")
    resolver = (
        ROOT / "crates/yichen-llm-toolbox/src/tool_package.rs"
    ).read_text(encoding="utf-8")
    example = (
        ROOT
        / "crates/yichen-llm-toolbox/examples/verify_resource_index_tool_packages.rs"
    ).read_text(encoding="utf-8")
    build = (ROOT / "tools/release/build-windows-test-candidate.ps1").read_text(
        encoding="utf-8"
    )
    purity = (ROOT / "tools/release/check-release-purity.ps1").read_text(
        encoding="utf-8"
    )
    sidecar_verify = (
        ROOT / "tools/sidecar/verify-llm-workbench-sidecar.ps1"
    ).read_text(encoding="utf-8")
    compatibility = (
        ROOT / "tools/release/assert-resource-tool-package-compatibility.ps1"
    ).read_text(encoding="utf-8")

    assert "cargo run" in verifier
    assert "--locked" in verifier and "--offline" in verifier
    assert "--example verify_resource_index_tool_packages" in verifier
    assert "FileToolPackageResolver" in resolver
    assert "jsonschema::validator_for" in resolver
    assert "python_canonical_json" in resolver
    assert "lower_sha256(&canonical) != self.package_digest" in resolver
    for stage in ("STAGE1", "STAGE2", "STAGE3"):
        assert f"RESOURCE_{stage}_TOOL_PACKAGE_DIGEST" in example
    for legacy_path in (
        "resource_index.stage1\\versions\\4\\manifest.json",
        "resource_index.stage1\\versions\\3\\manifest.json",
        "resource_index.stage1\\versions\\2\\manifest.json",
        "resource_index.stage1\\versions\\1\\manifest.json",
        "resource_index.stage2\\versions\\5\\manifest.json",
        "resource_index.stage3\\versions\\2\\manifest.json",
        "resource_index.stage3\\versions\\1\\manifest.json",
    ):
        for source in (build, verifier, compatibility):
            assert legacy_path in source
    assert "assert-resource-tool-package-compatibility.ps1" in build
    assert "assert-resource-tool-package-compatibility.ps1" in verifier
    assert "assert-resource-tool-package-compatibility.ps1" in purity
    assert "assert-resource-tool-package-compatibility.ps1" not in sidecar_verify
    assert "ToolPackageRoot" not in sidecar_verify
    assert "164b2a126c481412f09211da32428990b8f19ae8fb34512afb5855a435f37fb6" in compatibility
    assert "f893f5d73395ccbdd05f71b7dcd59c14a3ae363df6480f811cc61449d4cc7d3e" in compatibility
    assert "e7478392d20e42c0e1d333c2320469b14bf51390eb8b0ef7773418a9e2c5cfb6" in compatibility
    assert "01be924e9ccc6708a329f22a05535498f62f4f63021fbba15bddd19ac7ed952f" in compatibility
    assert "ec9df8ad6815d98b4615b6d0024cfc548f32284a48ca7ec55c1de281d3fd6506" in compatibility
    assert "f29afeca3b03a7730d7e5294653a840237f9c20e48d9966506520be8650692bf" in compatibility
    assert "f6f52c81010524d1886905dc96cc3384a09f7ce274a74920e4f9a4d446b2a1e5" in compatibility
    assert "c71750e1d496764f3bc81b9c4bd833498b552e0cff2226f08c55bb9e57d3cf15" in compatibility
    assert "94b2e92b67525b2d512711d2f276d1432350c8ff1579456b2f3dbd83882cb636" in compatibility
    assert "8d4ff6cbb636a6a36c611c2d0a1270f46553d13e3407b5be57d78c346e9f69eb" in compatibility
    assert "a5abc394dbcd04fb5b6cc324e8be7661f812f4b953a7a2b5e56ff1434a6945b0" in compatibility
    assert "d00142f118ccc38eeca2f0910756f53a0a1366d28cafd698003bf515ba591b16" in compatibility
    assert "f2efd8932a2a3899ccfeb504d73f679fcce7ad7e8278efa4458fe6365a3d3d38" in compatibility
    assert "db827676a7ed829d7beed2ad7550ea69eb2ba7ff1b50beee8e17cb09d0786f23" in compatibility
    assert "3632df142cc0ea7d810041378e08bae332882da722dd81141feed49155337177" in compatibility
    assert "9543997fe37071f089814e3b6b98be0d852ce2db53550f5edab3fac0624773f1" in compatibility
    assert "7fa1e2128392337f7f8b63df0e3a616b00dafef7d61f514ee1a1cf939299a18c" in compatibility
    assert "a1fb68646a5b4cb73f839bd26d6ba780b77befa1c056a2f12e9fa846c0a91705" in compatibility
    assert "772681cdb193cb27112686d40cbb4083197083b595ecf11922dfda856e2bb79f" in compatibility
    assert "88c26982adcfcea3c8a34a798402a2b08bc8d1d0bee52e36fc85d6f8bd6ad5a2" in compatibility
    for runtime_artifact in ("base_library.zip", "python313.dll"):
        assert runtime_artifact in build
        assert runtime_artifact in verifier
        assert runtime_artifact in sidecar_verify
    for package_id in (
        "browser.service",
        "beichen.target",
        "resource_index.structure",
    ):
        runtime_manifest = f"tool_packages\\{package_id}\\manifest.json"
        assert runtime_manifest in build
        assert runtime_manifest in verifier
        assert runtime_manifest in purity
        assert runtime_manifest in sidecar_verify


def test_resource_tool_package_compatibility_runs_under_pwsh_7() -> None:
    script = ROOT / "tools/release/assert-resource-tool-package-compatibility.ps1"
    source_bytes = script.read_bytes()
    assert not source_bytes.startswith(b"\xef\xbb\xbf")
    assert source_bytes.isascii()

    pwsh = shutil.which("pwsh")
    assert pwsh is not None
    result = subprocess.run(
        [
            pwsh,
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            str(script),
            "-ToolPackageRoot",
            str(ROOT / "tool_packages"),
        ],
        check=False,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    assert result.returncode == 0, result.stderr


def test_windows_release_packager_enforces_purity_and_portable_archive() -> None:
    package = json.loads((ROOT / "package.json").read_text(encoding="utf-8"))
    purity = (ROOT / "tools/release/check-release-purity.ps1").read_text(
        encoding="utf-8"
    )
    packager = (ROOT / "tools/release/package-windows-release.ps1").read_text(
        encoding="utf-8"
    )
    publisher = (ROOT / "tools/release/publish-release-archive.ps1").read_text(
        encoding="utf-8"
    )
    archive_writer = (
        ROOT / "tools/release/create_verified_release_archive.py"
    ).read_text(encoding="utf-8")
    candidate_builder = (
        ROOT / "tools/release/build-windows-test-candidate.ps1"
    ).read_text(encoding="utf-8")
    verifier = (ROOT / "tools/release/verify-windows-test-candidate.ps1").read_text(
        encoding="utf-8"
    )

    assert package["scripts"]["release:windows:package"].endswith(
        "tools/release/build-windows-test-candidate.ps1"
    )
    assert package["scripts"]["release:windows:package:official"].endswith(
        "tools/release/package-windows-release.ps1 -PackageProfile official"
    )
    assert '"dist\\.release-staging\\yichen-v0.1.0-windows-x64"' in packager
    assert '"dist\\yichen-v0.1.0-windows-x64.zip"' in packager
    assert "verify-windows-test-candidate.ps1" in packager
    assert "check-release-purity.ps1" in packager
    assert "SHA256SUMS.txt" in packager
    assert "publish-release-archive.ps1" in packager
    assert "Compress-Archive" not in publisher
    assert "create_verified_release_archive.py" in publisher
    assert "force_zip64=True" in archive_writer
    assert "allowZip64=True" in archive_writer
    assert "ZIP_DEFLATED" in archive_writer
    assert "SHA256SUMS.txt does not exactly cover" in archive_writer
    assert "release archive SHA-256 mismatch" in archive_writer
    assert "model asset manifest does not match the packaged model tree" in archive_writer
    assert "forbidden persistent path" in archive_writer
    assert "[System.IO.File]::Replace" in publisher
    assert "must be a direct child of dist" in publisher
    assert publisher.index("Get-Sha256Hex -LiteralPath $temporaryArchive") < publisher.index(
        "[System.IO.File]::Replace"
    )
    assert "Get-Sha256Hex -LiteralPath $archivePath" not in publisher
    assert '[string]$PackageProfile = "official"' in packager
    assert 'if ($PackageProfile -ne "official")' in packager
    assert "build-windows-test-candidate.ps1 for test candidates" in packager
    assert "[switch]$TemporaryAuthBypassCapable" in packager
    assert "Official Windows release packaging forbids temporary authentication" in packager
    assert "-TemporaryAuthBypassCapable:$TemporaryAuthBypassCapable" not in packager
    assert '"portable-release"' in candidate_builder
    assert 'manifest.get("distribution") != "portable-release"' in archive_writer
    assert "-VerifiedOcrRuntime" in packager
    assert "TemporaryAuthBypassCapable" not in package["scripts"][
        "release:windows:package:official"
    ]
    assert '"data"' in purity
    assert 'segment.Equals("runtime_state"' in purity
    assert "VerifiedOcrRuntime" in purity
    assert "VerifiedOcrRuntime" in verifier
    assert "verify-packaged-ocr-deployment.py" in verifier
    assert "Model-complete Windows candidate packaged OCR deployment gate failed" in verifier
    assert "Packaged channel contains an API key" in purity
    assert "Remote channel must be disabled" in purity


def test_release_cleanup_is_dry_run_first_and_preserves_non_cache_roots() -> None:
    cleanup = (ROOT / "tools/release/clean-source-worktree.ps1").read_text(encoding="utf-8")
    build_cleanup = (ROOT / "tools/release/clean-build-children.ps1").read_text(encoding="utf-8")
    assert "SupportsShouldProcess" in cleanup
    assert "[switch]$Execute" in cleanup
    assert 'mode = "dry_run"' in cleanup
    assert "Resolve-WorkspaceChild" in cleanup
    assert "Cleanup target escaped the project root" in cleanup
    assert "Assert-OrdinaryAncestors" in cleanup
    assert "ReparsePoint" in cleanup
    assert "Get-Process" in cleanup
    assert "FileShare]::None" in cleanup
    assert "Complete every preflight before the first removal" in cleanup
    assert cleanup.index("$blocked =") < cleanup.index("Remove-Item -LiteralPath")
    assert "if ($Execute)" in cleanup
    assert "ShouldProcess" in cleanup
    assert "Remove-Item -LiteralPath $checked.absolute_path -Recurse -Force" in cleanup
    allowlist = cleanup.split("$generatedRoots = [ordered]@{", 1)[1].split("}", 1)[0]
    for generated in (
        "target/debug/incremental", ".pytest_cache", ".mypy_cache", ".ruff_cache",
        "build/lib", "build/bdist.win-amd64", ".tmp/yichen-desktop-ui-tests",
        ".tmp/capability-registry-gate",
    ):
        assert f'"{generated}"' in allowlist
    for protected in (
        "build/model-assets", "build/ocr-runtime-source", "build/ocr-cuda-runtime-source",
        "node_modules", "runtime_state", "logs", "var", "artifacts", "dist", ".tmp", ".g1temp",
    ):
        assert f'"{protected}"' not in allowlist
        assert f'"{protected}"' in cleanup
    assert "clean-source-worktree.ps1" in build_cleanup
    assert 'Paths = @("build/lib", "build/bdist.win-amd64", "build/__pycache__")' in build_cleanup
    assert "Remove-Item" not in build_cleanup
    assert "Get-ChildItem" not in build_cleanup
    assert "release-target-safety.ps1" not in build_cleanup
