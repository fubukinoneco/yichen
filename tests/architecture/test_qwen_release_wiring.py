from __future__ import annotations

import hashlib
import json
from pathlib import Path
import shutil
import subprocess

import pytest


ROOT = Path(__file__).resolve().parents[2]
STAGE = ROOT / "tools/release/stage-windows-model-assets.ps1"
PURITY = ROOT / "tools/release/check-release-purity.ps1"
PWSH = shutil.which("pwsh")
pytestmark = pytest.mark.skipif(
    PWSH is None, reason="PowerShell 7 (pwsh) is required for synthetic release wiring tests"
)
MODEL_ID = "qwen3_5_0_8b_q8_0"
MODEL_DIRECTORY = "qwen3.5-0.8b-q8_0"
MODEL_FILE = "Qwen3.5-0.8B-Q8_0.gguf"
MODEL_RELATIVE = f"{MODEL_DIRECTORY}/{MODEL_FILE}"
RELEASE_DIRECTORY = f"runtime/model-assets/models/{MODEL_DIRECTORY}"
RELEASE_MODEL = f"{RELEASE_DIRECTORY}/{MODEL_FILE}"
PP_ASSETS = {
    "pp_ocr_detector_params": "ocr/pp-ocrv5/det/inference.pdiparams",
    "pp_ocr_detector_graph": "ocr/pp-ocrv5/det/inference.json",
    "pp_ocr_recognizer_params": "ocr/pp-ocrv5/rec/inference.pdiparams",
    "pp_ocr_recognizer_graph": "ocr/pp-ocrv5/rec/inference.json",
}
DEEPSEEK_ASSETS = {
    "deepseek_ocr_index": "ocr/deepseek-ocr/model.safetensors.index.json",
    "deepseek_ocr_weights": "ocr/deepseek-ocr/model-00001-of-000001.safetensors",
    "deepseek_ocr_config": "ocr/deepseek-ocr/config.json",
}


@pytest.fixture
def staging_tree(tmp_path: Path) -> dict[str, Path]:
    # A separate checkout layout prevents any access to the production model.
    repo = tmp_path / "repo"
    script = repo / "tools/release/stage-windows-model-assets.ps1"
    script.parent.mkdir(parents=True)
    shutil.copyfile(STAGE, script)
    source = repo / "build/reuse/source"
    for relative in [*PP_ASSETS.values(), *DEEPSEEK_ASSETS.values(), MODEL_RELATIVE, "unused.txt"]:
        path = source / "models" / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(("synthetic asset: " + relative + "\n").encode())
    model = source / "models" / MODEL_RELATIVE
    content = model.read_bytes()
    catalog = repo / "core/shared/local_llm/local_llm_assets.json"
    catalog.parent.mkdir(parents=True)
    catalog.write_text(json.dumps({"models": [{
        "model_id": MODEL_ID,
        "directory": f"models/{MODEL_DIRECTORY}",
        "file": {
            "path": MODEL_FILE,
            "size": len(content),
            "sha256": hashlib.sha256(content).hexdigest(),
        },
    }]}), encoding="utf-8")
    legacy = repo / "core/yichen_llm_workbench/local_deploy/local_llm_assets.json"
    legacy.parent.mkdir(parents=True)
    legacy.write_text(json.dumps({"models": []}), encoding="utf-8")
    return {
        "repo": repo, "script": script, "source": source,
        "candidate": repo / "dist/candidate", "catalog": catalog, "legacy": legacy,
    }


def _stage(paths: dict[str, Path], profile: str = "official", *, dry_run: bool = False) -> subprocess.CompletedProcess[str]:
    assert PWSH is not None
    args = [
        PWSH, "-NoLogo", "-NoProfile", "-NonInteractive", "-File", str(paths["script"]),
        "-Profile", profile, "-CandidateRoot", str(paths["candidate"]),
        "-ReuseRoot", str(paths["source"]),
    ]
    if dry_run:
        args.append("-DryRun")
    return subprocess.run(
        args, cwd=paths["repo"], capture_output=True, text=True,
        encoding="utf-8", errors="replace", timeout=60, check=False,
    )


def _tree_metadata(root: Path) -> dict[str, int | str]:
    files = sorted(
        (path for path in root.rglob("*") if path.is_file()),
        key=lambda path: path.relative_to(root).as_posix(),
    )
    digest = hashlib.sha256()
    total = 0
    for path in files:
        content = path.read_bytes()
        total += len(content)
        relative = path.relative_to(root).as_posix()
        digest.update(f"{relative}\0{len(content)}\0{hashlib.sha256(content).hexdigest()}\n".encode())
    return {"file_count": len(files), "total_bytes": total, "tree_sha256": digest.hexdigest()}


@pytest.mark.parametrize("profile", ["test", "official", "internal"])
def test_staging_profiles_include_qwen_in_the_actual_staged_tree(staging_tree: dict[str, Path], profile: str) -> None:
    result = _stage(staging_tree, profile)
    assert result.returncode == 0, result.stdout + result.stderr
    candidate = staging_tree["candidate"]
    model_root = candidate / "runtime/model-assets/models"
    expected = {**PP_ASSETS, MODEL_ID: MODEL_RELATIVE}
    if profile != "internal":
        expected.update(DEEPSEEK_ASSETS)
    manifest = json.loads((candidate / "yichen-model-assets-manifest.json").read_text(encoding="utf-8"))
    assert manifest["profile"] == profile
    assert manifest["source_kind"] == "embedded"
    assert set(manifest["present"]) == set(expected)
    assert manifest["missing"] == []
    assert {path.relative_to(model_root).as_posix() for path in model_root.rglob("*") if path.is_file()} == set(expected.values())
    for key, value in _tree_metadata(model_root).items():
        assert manifest[key] == value
    assert (candidate / RELEASE_MODEL).read_bytes() == (staging_tree["source"] / "models" / MODEL_RELATIVE).read_bytes()
    if profile == "internal":
        assert not (model_root / "ocr/deepseek-ocr").exists()


def test_dry_run_prefers_shared_metadata_and_does_not_replace_assets(staging_tree: dict[str, Path]) -> None:
    sentinel = staging_tree["candidate"] / "runtime/model-assets/keep.txt"
    sentinel.parent.mkdir(parents=True)
    sentinel.write_bytes(b"keep existing candidate")
    result = _stage(staging_tree, dry_run=True)
    assert result.returncode == 0, result.stdout + result.stderr
    manifest = json.loads(result.stdout)
    assert MODEL_ID in manifest["present"]
    assert manifest["file_count"] == 8
    assert sentinel.read_bytes() == b"keep existing candidate"
    assert not (staging_tree["candidate"] / "yichen-model-assets-manifest.json").exists()


def test_staging_can_read_the_supplied_legacy_manifest_location(staging_tree: dict[str, Path]) -> None:
    staging_tree["catalog"].replace(staging_tree["legacy"])
    result = _stage(staging_tree, dry_run=True)
    assert result.returncode == 0, result.stdout + result.stderr
    assert MODEL_ID in json.loads(result.stdout)["present"]


def test_staging_checks_real_synthetic_qwen_content_before_deleting(staging_tree: dict[str, Path]) -> None:
    model = staging_tree["source"] / "models" / MODEL_RELATIVE
    content = bytearray(model.read_bytes())
    content[0] ^= 1  # Same size, different content: a size-only check is insufficient.
    model.write_bytes(content)
    sentinel = staging_tree["candidate"] / "runtime/model-assets/keep.txt"
    sentinel.parent.mkdir(parents=True)
    sentinel.write_bytes(b"keep existing candidate")
    result = _stage(staging_tree)
    assert result.returncode != 0
    assert "integrity" in (result.stdout + result.stderr).lower()
    assert sentinel.read_bytes() == b"keep existing candidate"


@pytest.mark.parametrize("relative,is_directory", [
    (f"{MODEL_DIRECTORY}/extra.txt", False),
    (f"{MODEL_DIRECTORY}/nested", True),
    ("qwen3.5-2b-q8_0", True),
    ("nested/Qwen3.5-2B-Q8_0.gguf", False),
    (f"shadow/{MODEL_RELATIVE}", False),
])
def test_staging_rejects_extra_or_unadmitted_model_paths(staging_tree: dict[str, Path], relative: str, is_directory: bool) -> None:
    target = staging_tree["source"] / "models" / relative
    if is_directory:
        target.mkdir(parents=True)
    else:
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(b"unadmitted synthetic asset")
    result = _stage(staging_tree, dry_run=True)
    assert result.returncode != 0
    assert "bundled model" in (result.stdout + result.stderr).lower()


def _symlink(link: Path, target: Path, *, directory: bool) -> None:
    try:
        link.symlink_to(target, target_is_directory=directory)
    except (OSError, NotImplementedError) as exc:
        pytest.skip(f"Synthetic symlink creation is unavailable: {exc}")


@pytest.mark.parametrize("location", [
    "source-ancestor", "selected-directory", "selected-file",
    "candidate-ancestor", "candidate-runtime", "candidate-model-assets", "candidate-descendant",
])
def test_staging_rejects_linked_roots_ancestors_and_descendants(staging_tree: dict[str, Path], location: str) -> None:
    outside = staging_tree["repo"].parent / "outside"
    outside.mkdir()
    sentinel = outside / "keep.txt"
    sentinel.write_bytes(b"outside must remain unchanged")
    source = staging_tree["source"]
    candidate = staging_tree["candidate"]
    if location == "source-ancestor":
        original = source.parent
        moved = outside / "source-parent"
        original.rename(moved)
        _symlink(original, moved, directory=True)
    elif location == "selected-directory":
        original = source / "models/ocr/pp-ocrv5"
        moved = outside / "pp-ocrv5"
        original.rename(moved)
        _symlink(original, moved, directory=True)
    elif location == "selected-file":
        original = source / "models/ocr/pp-ocrv5/det/inference.json"
        original.unlink()
        _symlink(original, sentinel, directory=False)
    elif location == "candidate-ancestor":
        candidate.parent.mkdir(parents=True)
        staging_tree["candidate"] = candidate.parent / "linked/candidate"
        _symlink(candidate.parent / "linked", outside, directory=True)
    elif location == "candidate-runtime":
        candidate.mkdir(parents=True)
        _symlink(candidate / "runtime", outside, directory=True)
    elif location == "candidate-model-assets":
        (candidate / "runtime").mkdir(parents=True)
        _symlink(candidate / "runtime/model-assets", outside, directory=True)
    else:
        models = candidate / "runtime/model-assets/models"
        models.mkdir(parents=True)
        _symlink(models / "linked", outside, directory=True)
    result = _stage(staging_tree)
    assert result.returncode != 0
    assert "reparse" in (result.stdout + result.stderr).lower()
    assert sentinel.read_bytes() == b"outside must remain unchanged"


@pytest.mark.parametrize("candidate_inside_source", [True, False])
def test_staging_rejects_source_destination_overlap(staging_tree: dict[str, Path], candidate_inside_source: bool) -> None:
    source = staging_tree["source"]
    staging_tree["candidate"] = source / "candidate" if candidate_inside_source else source.parent
    before = (source / "models" / MODEL_RELATIVE).read_bytes()
    result = _stage(staging_tree)
    assert result.returncode != 0
    assert "overlap" in (result.stdout + result.stderr).lower()
    assert (source / "models" / MODEL_RELATIVE).read_bytes() == before


def _purity_result(tmp_path: Path, fixture: dict[str, object]) -> subprocess.CompletedProcess[str]:
    assert PWSH is not None
    wrapper = tmp_path / "purity-functions.ps1"
    # Execute the actual owned functions, without stubbing dependency validators
    # or pretending this is a full packaged-release purity integration test.
    wrapper.write_text(r'''param([string]$PurityScript, [string]$FixturePath)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$tokens = $null
$parseErrors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile($PurityScript, [ref]$tokens, [ref]$parseErrors)
if ($parseErrors) { throw 'Purity script has parse errors' }
foreach ($name in @('Assert-ReleaseBundledModelPath', 'Assert-ReleaseChannelModelIds')) {
    $definition = $ast.Find({ param($node)
        $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -ceq $name
    }, $true)
    if ($null -eq $definition) { throw 'Required purity policy function is missing' }
    . ([scriptblock]::Create($definition.Extent.Text))
}
$fixture = Get-Content -LiteralPath $FixturePath -Raw -Encoding UTF8 | ConvertFrom-Json
if ($fixture.kind -ceq 'paths') {
    foreach ($entry in $fixture.entries) {
        Assert-ReleaseBundledModelPath -RelativePath $entry.relative -IsDirectory ([bool]$entry.is_directory)
    }
} else {
    $seen = [System.Collections.Generic.List[string]]::new()
    foreach ($entry in $fixture.entries) {
        Assert-ReleaseChannelModelIds -Channel $entry.channel -Location $entry.location -SeenApprovedChannels $seen
    }
}
''', encoding="utf-8")
    data = tmp_path / "purity-fixture.json"
    data.write_text(json.dumps(fixture), encoding="utf-8")
    return subprocess.run(
        [PWSH, "-NoLogo", "-NoProfile", "-NonInteractive", "-File", str(wrapper), str(PURITY), str(data)],
        capture_output=True, text=True, encoding="utf-8", errors="replace",
        timeout=30, check=False,
    )


@pytest.mark.parametrize("relative,is_directory,accepted", [
    (RELEASE_DIRECTORY, True, True),
    (RELEASE_MODEL, False, True),
    (RELEASE_DIRECTORY, False, False),
    (RELEASE_MODEL, True, False),
    ("sidecar/" + RELEASE_MODEL, False, False),
    (RELEASE_MODEL.lower(), False, False),
    (RELEASE_MODEL.replace("runtime/", "Runtime/", 1), False, False),
    (RELEASE_MODEL + ".", False, False),
    (RELEASE_DIRECTORY + "/extra.txt", False, False),
    ("nested/Qwen3.5-2B-Q8_0.gguf", False, False),
    ("nested/qwen3.5-2b-q8_0.", True, False),
])
def test_purity_model_path_policy(tmp_path: Path, relative: str, is_directory: bool, accepted: bool) -> None:
    result = _purity_result(tmp_path, {
        "kind": "paths", "entries": [{"relative": relative, "is_directory": is_directory}],
    })
    assert (result.returncode == 0) is accepted, result.stdout + result.stderr
    if not accepted:
        assert "bundled model" in (result.stdout + result.stderr).lower()


@pytest.mark.parametrize("groups,accepted", [
    ([[MODEL_ID]], True),
    ([["qwen3_5_2b_q8_0"]], False),
    ([["QWEN3_5_2B_Q8_0"]], False),
    ([[MODEL_ID.upper()]], False),
    ([[MODEL_ID, MODEL_ID]], False),
    ([[MODEL_ID], [MODEL_ID]], False),
])
def test_purity_admits_canonical_metadata_without_duplicate_or_retired_channels(tmp_path: Path, groups: list[list[str]], accepted: bool) -> None:
    entries = [{
        "location": "beichen" if index == 0 else "workbench",
        "channel": {
            "channel_id": f"synthetic-channel-{index}",
            "system_managed": False,
            "models": [{"model_id": model_id} for model_id in group],
        },
    } for index, group in enumerate(groups)]
    result = _purity_result(tmp_path, {"kind": "channels", "entries": entries})
    assert (result.returncode == 0) is accepted, result.stdout + result.stderr
    if not accepted:
        assert "bundled model" in (result.stdout + result.stderr).lower()
