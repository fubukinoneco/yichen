"""Exercise release projection only; the frozen workbench is not started."""

import ast
import runpy
import sys
import sysconfig
from pathlib import Path
from types import ModuleType, SimpleNamespace

import pytest


ROOT = Path(__file__).resolve().parents[2]
SPEC = ROOT / "tools/sidecar/llm-workbench-sidecar.spec"


@pytest.mark.parametrize("layout", ["bundled", "external"])
def test_actual_spec_preserves_program_and_omits_both_local_asset_projections(monkeypatch, tmp_path, layout):
    monkeypatch.setenv("YICHEN_LOCAL_RUNTIME_LAYOUT", layout)
    workbench = ROOT / "core/yichen_llm_workbench"
    local = workbench / "local_deploy"
    excluded = [
        local / "runtime/llama.cpp-b10082-win-cpu-x64/llama-server.exe",
        local / "runtime/llama.cpp-b10082-win-cpu-x64/ggml.dll",
        local / "licenses/llama.cpp-MIT.txt",
        local / "local_llm_assets.json",
        local / "models/model.gguf",
        workbench / "frontend/main.js",
        workbench / "config/channels.json",
        workbench / "config/search.json",
        *(workbench / f"config/templates/{name}.json" for name in (
            "deepseek", "glm", "ollama", "openai", "qwen", "volcengine",
        )),
    ]
    retained = [
        workbench / "config/runtime.json",
        workbench / "config/settings.json",
        workbench / "config/templates/unrelated.json",
        workbench / "v2/search.json",
    ]
    neutral = ROOT / "core/shared/local_llm"
    shared_excluded = [neutral / "local_llm_assets.json", neutral / "runtime/llama-server.exe"]
    shared_retained = ROOT / "core/shared/transport.json"
    (tmp_path / "os.py").touch()
    monkeypatch.setattr(sysconfig, "get_path", lambda _name: str(tmp_path))
    hooks = ModuleType("PyInstaller.utils.hooks")
    by_package = {
        "core.yichen_llm_workbench": excluded + retained,
        "core.shared": [*shared_excluded, shared_retained],
    }

    def collect_data_files(name, *, excludes=()):
        package = ROOT.joinpath(*name.split("."))
        return [
            (str(path), "fixture") for path in by_package.get(name, ())
            if path.relative_to(package).as_posix() not in excludes
        ]

    hooks.collect_data_files = collect_data_files
    hooks.collect_submodules = lambda _name, **_options: []
    hooks.collect_all = lambda _name, **_options: ([], [], [])
    hooks.copy_metadata = lambda _name, **_options: []
    hooks.is_module_or_submodule = lambda *_args: False
    monkeypatch.setitem(sys.modules, "PyInstaller.utils.hooks", hooks)

    def analysis(*args, **kwargs):
        return SimpleNamespace(pure=[], scripts=[], binaries=[], datas=kwargs["datas"])

    values = runpy.run_path(str(SPEC), init_globals={
        "SPECPATH": str(SPEC.parent), "Analysis": analysis,
        "PYZ": lambda *args: None, "EXE": lambda *args, **kwargs: None,
        "COLLECT": lambda *args, **kwargs: None,
    })
    selected = {Path(source) for source, _ in values["analysis"].datas}
    assert {*retained, shared_retained} <= selected
    assert not set(excluded + shared_excluded) & selected
    assert {destination for _, destination in values["analysis"].datas} >= {
        "tool_packages/browser.service", "tool_packages/beichen.target", "tool_packages/resource_index.structure",
    }


@pytest.mark.parametrize("spec_name", [SPEC.name, "beichen-sidecar.spec"])
def test_sidecar_specs_exclude_only_test_financial_policy_cases(spec_name):
    tree = ast.parse(SPEC.with_name(spec_name).read_text(encoding="utf-8"))
    [policy_collection] = [
        node for node in ast.walk(tree)
        if isinstance(node, ast.Call)
        and isinstance(node.func, ast.Name)
        and node.func.id == "collect_data_files"
        and node.args
        and isinstance(node.args[0], ast.Constant)
        and node.args[0].value == "core.browser_security"
    ]
    assert {keyword.arg: ast.literal_eval(keyword.value) for keyword in policy_collection.keywords} == {
        "excludes": ["financial_policy_cases.json"],
    }


def test_candidate_and_verifier_keep_legacy_layout_parameter_compatibility():
    for name in ("build-windows-test-candidate.ps1", "verify-windows-test-candidate.ps1"):
        source = (ROOT / "tools/release" / name).read_text(encoding="utf-8")
        assert "$localRuntimeLayout = if ($DependencyCatalogSchemaVersion -eq '2') { 'external' } else { 'bundled' }" in source
        assert "-LocalRuntimeLayout $localRuntimeLayout" in source
