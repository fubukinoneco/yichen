"""Exercise release projection only; the frozen workbench is not started."""

import json
import runpy
import shutil
import subprocess
import sys
from pathlib import Path
from types import ModuleType, SimpleNamespace

import pytest


ROOT = Path(__file__).resolve().parents[2]
SPEC = ROOT / "tools/sidecar/llm-workbench-sidecar.spec"


@pytest.mark.parametrize("layout", ["bundled", "external"])
def test_actual_spec_preserves_program_and_notices_but_selects_runtime(monkeypatch, layout):
    monkeypatch.setenv("YICHEN_LOCAL_RUNTIME_LAYOUT", layout)
    local = ROOT / "core/yichen_llm_workbench/local_deploy"
    inputs = [
        local / "runtime/llama.cpp-b10082-win-cpu-x64/llama-server.exe",
        local / "runtime/llama.cpp-b10082-win-cpu-x64/ggml.dll",
        local / "licenses/llama.cpp-MIT.txt",
        local / "local_llm_assets.json",
        local / "models/model.gguf",
        ROOT / "core/yichen_llm_workbench/frontend/main.js",
        ROOT / "core/yichen_llm_workbench/v2/policy.json",
    ]
    hooks = ModuleType("PyInstaller.utils.hooks")
    hooks.collect_data_files = lambda name: [(str(p), "fixture") for p in inputs] if name == "core.yichen_llm_workbench" else []
    hooks.collect_submodules = lambda name: []
    monkeypatch.setitem(sys.modules, "PyInstaller.utils.hooks", hooks)

    def analysis(*args, **kwargs):
        return SimpleNamespace(pure=[], scripts=[], binaries=[], datas=kwargs["datas"])

    values = runpy.run_path(str(SPEC), init_globals={
        "SPECPATH": str(SPEC.parent), "Analysis": analysis,
        "PYZ": lambda *args: None, "EXE": lambda *args, **kwargs: None,
        "COLLECT": lambda *args, **kwargs: None,
    })
    selected = {Path(source) for source, _ in values["workbench_datas"]}
    assert set(inputs[2:4]) <= selected
    assert inputs[6] in selected
    assert inputs[4] not in selected and inputs[5] not in selected
    assert (set(inputs[:2]) <= selected) == (layout == "bundled")
    if layout == "external":
        assert not any(p.is_relative_to(local / "runtime") for p in selected)


@pytest.mark.parametrize("layout,present,expected", [
    ("bundled", True, 0), ("bundled", False, 1),
    ("external", False, 0), ("external", True, 1),
])
def test_actual_verifier_requires_exact_layout(layout, present, expected):
    pwsh = shutil.which("pwsh")
    if not pwsh:
        pytest.skip("PowerShell 7 is required for the Windows packaging gate")
    source = (ROOT / "tools/sidecar/verify-llm-workbench-sidecar.ps1").read_text(encoding="utf-8")
    start = source.index("function Assert-LocalAssetManifestEntry")
    end = source.index("foreach ($model in $localManifest.models)", start)
    member = "_internal/core/yichen_llm_workbench/local_deploy/runtime/llama/llama-server.exe"
    setup = {
        "layout": layout,
        "manifest": {"runtime": {"directory": "runtime/llama", "files": [
            {"path": "llama-server.exe", "size": 5, "sha256": "a" * 64},
        ]}},
        "entries": {member: {"length": 5, "sha256": "a" * 64}} if present else {},
    }
    script = """
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
try {
    $fixture = @'
""" + json.dumps(setup) + """
'@ | ConvertFrom-Json -AsHashtable
    $LocalRuntimeLayout = $fixture.layout
    $localManifest = $fixture.manifest
    $manifestEntriesByPath = $fixture.entries
    $manifestPaths = @($fixture.entries.Keys)
    $localDeployRelative = '_internal/core/yichen_llm_workbench/local_deploy'
""" + source[start:end] + "\n} catch { Write-Output $_.Exception.Message; exit 1 }\n"
    result = subprocess.run([pwsh, "-NoProfile", "-NonInteractive", "-Command", script],
                            capture_output=True, text=True, timeout=20)
    assert result.returncode == expected, result.stdout + result.stderr


def test_candidate_and_verifier_select_layout_from_explicit_catalog_version():
    for name in ("build-windows-test-candidate.ps1", "verify-windows-test-candidate.ps1"):
        source = (ROOT / "tools/release" / name).read_text(encoding="utf-8")
        assert "$localRuntimeLayout = if ($DependencyCatalogSchemaVersion -eq '2') { 'external' } else { 'bundled' }" in source
        assert "-LocalRuntimeLayout $localRuntimeLayout" in source
