from importlib.util import module_from_spec, spec_from_file_location
from pathlib import Path
from runpy import run_path

from PyInstaller.utils.hooks import collect_data_files, collect_submodules


project_root = Path(SPECPATH).parents[1]
mcp_datas, mcp_binaries, mcp_hiddenimports = run_path(
    str(project_root / "tools" / "sidecar" / "pyinstaller_mcp_sdk.py"),
)["collect_mcp_sdk"]()
entry = project_root / "tools" / "sidecar" / "llm-workbench-sidecar-entry.py"
resource_database_entry = project_root / "core" / "resource_database" / "desktop_worker.py"
if not resource_database_entry.is_file():
    raise FileNotFoundError(resource_database_entry)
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
local_llm_root = project_root / "core" / "shared" / "local_llm"
workbench_datas = [
    data
    for data in collect_data_files(
        "core.yichen_llm_workbench",
        excludes=[
            "config/channels.json",
            "config/search.json",
            "config/templates/deepseek.json",
            "config/templates/glm.json",
            "config/templates/ollama.json",
            "config/templates/openai.json",
            "config/templates/qwen.json",
            "config/templates/volcengine.json",
        ],
    )
    if not Path(data[0]).is_relative_to(local_deploy_root)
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

furnace_ocr_execution = [
    "core.llm_core.ocr.furnace",
    "core.llm_core.ocr.worker",
    "core.llm_core_ocr_worker_bootstrap",
]

analysis = Analysis(
    [str(entry)],
    pathex=[str(project_root)],
    binaries=mcp_binaries,
    datas=[
        *workbench_datas,
        *mcp_datas,
        *collect_data_files("core.browser_security", excludes=["financial_policy_cases.json"]),
        *(data for data in collect_data_files("core.shared", excludes=["note_conversion"])
          if not Path(data[0]).is_relative_to(local_llm_root)),
    ],
    hiddenimports=(
        collect_submodules("core.yichen_llm_workbench.v2", filter=lambda name: name !=
                           "core.yichen_llm_workbench.v2.reconfiguration")
        + collect_submodules("core.conversation_framework")
        + collect_submodules("core.llm_core.ocr", filter=lambda name: name not in furnace_ocr_execution)
        + ["core.llm_core.channel_registry", "core.llm_core.channel_permit",
           "core.llm_core.search_channels", "core.llm_core.remote_call.providers.openai.adapter",
           "core.llm_core.remote_call.providers.glm.adapter"]
        + ["core.yichen_llm_workbench.material_worker"]
        + collect_submodules("core.web_search")
        + stdlib_hiddenimports
        + mcp_hiddenimports
    ),
    hookspath=[],
    hooksconfig={},
    runtime_hooks=[],
    excludes=[
        "core.beichen_hub",
        "core.llm_core.runtime",
        "core.llm_core.connectivity_test",
        # The frozen Workbench calls the sibling Beichen converter, not this package.
        "core.shared.note_conversion",
        *furnace_ocr_execution,
        # The material and resource database workers use the adjacent OCR runtime.
        "pypdfium2",
        "pypdfium2_raw",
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
