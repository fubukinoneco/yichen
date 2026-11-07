from importlib.util import module_from_spec, spec_from_file_location
import os
from pathlib import Path

from PyInstaller.utils.hooks import collect_data_files, collect_submodules


project_root = Path(SPECPATH).parents[1]
entry = project_root / "tools" / "sidecar" / "llm-workbench-sidecar-entry.py"
stdlib_helper_path = project_root / "tools" / "sidecar" / "pyinstaller_stdlib_modules.py"
stdlib_helper_spec = spec_from_file_location(
    "yichen_pyinstaller_stdlib_modules",
    stdlib_helper_path,
)
if stdlib_helper_spec is None or stdlib_helper_spec.loader is None:
    raise RuntimeError("Unable to load PyInstaller standard-library collector")
stdlib_helper = module_from_spec(stdlib_helper_spec)
stdlib_helper_spec.loader.exec_module(stdlib_helper)
stdlib_hiddenimports = stdlib_helper.collect_windows_stdlib_modules()
local_deploy_root = (
    project_root / "core" / "yichen_llm_workbench" / "local_deploy"
)
model_root = local_deploy_root / "models"
runtime_layout = os.environ.get("YICHEN_LOCAL_RUNTIME_LAYOUT", "bundled")
if runtime_layout not in {"bundled", "external"}:
    raise ValueError("Unknown local runtime packaging layout")
optional_runtime_root = local_deploy_root / "runtime"
workbench_datas = [
    data
    for data in collect_data_files("core.yichen_llm_workbench")
    if not Path(data[0]).is_relative_to(model_root)
    and not (runtime_layout == "external" and Path(data[0]).is_relative_to(optional_runtime_root))
    and "frontend" not in Path(data[0]).parts
]
for package_id in (
    "browser.service",
    "beichen.target",
    "resource_index.structure",
):
    workbench_datas.append(
        (
            str(project_root / "tool_packages" / package_id / "manifest.json"),
            f"tool_packages/{package_id}",
        )
    )

analysis = Analysis(
    [str(entry)],
    pathex=[str(project_root)],
    binaries=[],
    datas=[*workbench_datas, *collect_data_files("core.browser_security"), *collect_data_files("core.shared")],
    hiddenimports=(
        collect_submodules("core.yichen_llm_workbench.v2")
        + ["core.yichen_llm_workbench.material_worker"]
        + collect_submodules("core.web_search")
        + stdlib_hiddenimports
    ),
    hookspath=[],
    hooksconfig={},
    runtime_hooks=[],
    excludes=[
        "core.beichen_hub",
        "core.llm_core",
        "mypy",
        "numpy",
        "playwright",
        "pytest",
        "ruff",
        "setuptools",
        "pkg_resources",
        "sherpa_onnx",
        "tkinter",
        "websockets",
    ],
    noarchive=False,
    optimize=1,
)
python_archive = PYZ(analysis.pure)
executable = EXE(
    python_archive,
    analysis.scripts,
    [],
    exclude_binaries=True,
    name="llm-workbench-sidecar",
    debug=False,
    bootloader_ignore_signals=False,
    strip=False,
    upx=False,
    console=True,
    disable_windowed_traceback=False,
)
bundle = COLLECT(
    executable,
    analysis.binaries,
    analysis.datas,
    strip=False,
    upx=False,
    name="llm-workbench-sidecar",
)
