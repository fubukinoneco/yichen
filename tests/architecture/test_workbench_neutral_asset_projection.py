from __future__ import annotations

from hashlib import sha256
import json
from pathlib import Path
import shutil
import subprocess

import pytest


ROOT = Path(__file__).resolve().parents[2]
VERIFIER = ROOT / "tools/sidecar/verify-llm-workbench-sidecar.ps1"
NEUTRAL = "_internal/core/shared/local_llm"
LEGACY = "_internal/core/yichen_llm_workbench/local_deploy"
REQUIRED = (
    "llm-workbench-sidecar.exe", "_internal/base_library.zip", "_internal/python313.dll",
    "_internal/tool_packages/browser.service/manifest.json",
    "_internal/tool_packages/beichen.target/manifest.json",
    "_internal/tool_packages/resource_index.structure/manifest.json",
)


def write(root: Path, relative: str, contents: bytes = b"inert fixture") -> None:
    path = root / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(contents)


@pytest.fixture
def bundle(tmp_path):
    root = tmp_path / "bundle"
    for path in REQUIRED:
        write(root, path)
    return root


def inventory(bundle: Path) -> dict:
    files = []
    for child in sorted(path for path in bundle.rglob("*") if path.is_file()):
        raw = child.read_bytes()
        files.append({"path": child.relative_to(bundle).as_posix(), "length": len(raw), "sha256": sha256(raw).hexdigest()})
    return {"schema_version": 1, "runtime_id": "llm-workbench-sidecar", "runtime_version": "0.2.0", "files": files}


def run_gate(bundle: Path, outer: dict) -> subprocess.CompletedProcess[str]:
    pwsh = shutil.which("pwsh")
    if pwsh is None:
        pytest.skip("PowerShell 7 is required for the bundle verifier")
    manifest = bundle.with_name("outer.json")
    manifest.write_text(json.dumps(outer), encoding="utf-8")

    def literal(value: Path) -> str:
        return "'" + str(value).replace("'", "''") + "'"

    # Run the actual verifier's prelaunch section; never execute our fixture.
    commands = (
        "$ErrorActionPreference = 'Stop'", "Set-StrictMode -Version Latest",
        f"$BundleRoot = {literal(bundle)}", f"$ManifestPath = {literal(manifest)}",
        "$tokens = $errors = $null",
        f"$a = [System.Management.Automation.Language.Parser]::ParseFile({literal(VERIFIER)}, [ref]$tokens, [ref]$errors)",
        "if ($errors.Count -ne 0) { throw 'Verifier syntax is invalid' }",
        f". {literal(ROOT / 'tools/powershell/file-hash.ps1')}",
        "$nodes = @($a.EndBlock.Statements)",
        "$first = @(for ($i=0; $i -lt $nodes.Count; $i++) { if ($nodes[$i].Extent.Text.StartsWith('$bundle = (Resolve-Path ')) { $i } })",
        "$worker = @(for ($i=0; $i -lt $nodes.Count; $i++) { if ($nodes[$i].Extent.Text.StartsWith('$workerStart = ')) { $i } })",
        "if ($first.Count -ne 1 -or $worker.Count -ne 1 -or $worker[0] -le $first[0]) { throw 'Static gate is unavailable' }",
        "$gate = $nodes[$first[0]..($worker[0] - 1)].Extent.Text -join [Environment]::NewLine",
        "& ([scriptblock]::Create($gate))", "Write-Output 'static_gate_verified'",
    )
    return subprocess.run([pwsh, "-NoProfile", "-NonInteractive", "-Command", "\n".join(commands)],
        text=True, encoding="utf-8", errors="replace", capture_output=True, check=False, timeout=20)


def test_verifier_admits_workbench_without_furnace_assets(bundle):
    result = run_gate(bundle, inventory(bundle))
    assert result.returncode == 0, result.stderr
    assert "static_gate_verified" in result.stdout


@pytest.mark.parametrize("relative", [
    f"{NEUTRAL}/local_llm_assets.json", f"{LEGACY}/licenses/notices.txt",
    "_internal/unrelated/alternate.GGUF", "_internal/unrelated/MMPROJ-fixture.bin",
    "_internal/unrelated/LLAMA-SERVER.EXE",
])
def test_verifier_refuses_even_sealed_furnace_assets_in_workbench(bundle, relative):
    write(bundle, relative)
    result = run_gate(bundle, inventory(bundle))
    assert result.returncode != 0
    assert "must not bundle Furnace-owned model assets" in result.stderr


def test_verifier_refuses_empty_legacy_projection(bundle):
    (bundle / LEGACY).mkdir(parents=True)
    result = run_gate(bundle, inventory(bundle))
    assert result.returncode != 0
    assert "must not bundle Furnace-owned model assets" in result.stderr


@pytest.mark.parametrize("mutation,error", [
    ("unlisted", "does not describe the complete bundle"),
    ("tampered", "manifest verification failed"),
    ("missing", "runtime is missing"),
])
def test_verifier_still_binds_original_workbench_assets(bundle, mutation, error):
    before = inventory(bundle)
    if mutation == "unlisted":
        write(bundle, "_internal/unlisted.dll")
    elif mutation == "tampered":
        write(bundle, REQUIRED[0], b"other fixture")
    else:
        (bundle / REQUIRED[-1]).unlink()
    result = run_gate(bundle, before)
    assert result.returncode != 0
    assert error in result.stderr


def test_verifier_projects_only_safe_bootstrap_failure_fields():
    pwsh = shutil.which("pwsh")
    if pwsh is None:
        pytest.skip("PowerShell 7 is required for the bundle verifier")
    verifier = str(VERIFIER).replace("'", "''")
    commands = (
        "$ErrorActionPreference = 'Stop'", "Set-StrictMode -Version Latest",
        "$tokens = $errors = $null",
        f"$ast = [System.Management.Automation.Language.Parser]::ParseFile('{verifier}', [ref]$tokens, [ref]$errors)",
        "if ($errors.Count -ne 0) { throw 'Verifier syntax is invalid' }",
        "$node = $ast.Find({ param($n) $n -is [System.Management.Automation.Language.FunctionDefinitionAst] "
        "-and $n.Name -ceq 'Format-SidecarBootstrapDiagnostic' }, $true)",
        ". ([ScriptBlock]::Create($node.Extent.Text))",
        "Format-SidecarBootstrapDiagnostic -Stderr ([Console]::In.ReadToEnd())",
    )
    recognized = {"protocol": "yichen-llm-workbench-bootstrap.v1", "error": "workbench.bootstrap_failed",
                  "diagnostic": {"stage": "runtime_start", "exception_type": "ModuleNotFoundError",
                                 "frame_owner": "core.conversation_framework.schedule_timing",
                                 "frame_function": "unsafe\n", "frame_line": 9,
                                 "detail": "PRIVATE_PAYLOAD"}}
    stderr = "PRIVATE_RAW_STDERR\n" + json.dumps({**recognized, "protocol": "wrong", "diagnostic": {
        "stage": "REJECT_WRONG_PROTOCOL", "exception_type": "ExampleError",
    }}) + "\n" + json.dumps(recognized) + "\n"
    result = subprocess.run([pwsh, "-NoProfile", "-NonInteractive", "-Command", "\n".join(commands)],
        input=stderr, text=True, encoding="utf-8", capture_output=True, check=False, timeout=20)
    assert result.returncode == 0, result.stderr
    assert result.stdout.strip() == ("stage=runtime_start exception_type=ModuleNotFoundError "
                                     "frame_owner=core.conversation_framework.schedule_timing frame_line=9")
