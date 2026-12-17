import json
import os
import sys
from pathlib import Path, PurePosixPath
from runpy import run_path

from PyInstaller.utils.hooks import collect_all, collect_data_files, collect_submodules


project_root = Path(SPECPATH).parents[1]
runtime_layout = os.environ.get("YICHEN_LOCAL_RUNTIME_LAYOUT", "bundled")
if runtime_layout not in {"bundled", "external"}:
    raise ValueError("Unknown local runtime packaging layout")
local_llm_datas = run_path(
    str(project_root / "tools" / "sidecar" / "pyinstaller_local_llm.py")
)["collect_local_llm_assets"](project_root, runtime_layout=runtime_layout)
chart_vendor_datas = run_path(str(project_root / "tools/sidecar/pyinstaller_data_chart.py"))[
    "collect_chart_vendor"
](project_root)
entry = project_root / "tools" / "sidecar" / "beichen-sidecar-entry.py"
package_version = json.loads((project_root / "package.json").read_text(encoding="utf-8"))["version"]
windows_policy = run_path(str(project_root / "tools" / "release" / "windows_release_policy.py"))
release_hooks = [
    str(entry.with_name("beichen-sidecar-windows-021-hook.py"))
] if sys.platform == "win32" and windows_policy["requires_windows_11_x64"](package_version) else []
ocr_worker_hook = str(entry.with_name("beichen-ocr-worker-runtime-hook.py"))
stdlib_hiddenimports = run_path(
    str(entry.with_name("pyinstaller_stdlib_modules.py"))
)["collect_windows_stdlib_modules"]() if sys.platform == "win32" else []
speech_datas, speech_binaries, speech_hiddenimports = collect_all("sherpa_onnx")
speech_datas = [
    (source, destination)
    for source, destination in speech_datas
    if Path(source).suffix not in {".py", ".pyc"}
]
websocket_hiddenimports = collect_submodules("websockets")
mcp_datas, mcp_binaries, mcp_hiddenimports = run_path(
    str(project_root / "tools" / "sidecar" / "pyinstaller_mcp_sdk.py")
)["collect_mcp_sdk"]()
sequence_protocol_root = (
    project_root / "core" / "beichen_hub" / "sequence_protocol"
)
managed_script_imports = run_path(
    str(sequence_protocol_root / "managed_script_worker.py")
)["BUNDLED_IMPORTS"]
managed_mcp_imports = run_path(
    str(sequence_protocol_root / "managed_mcp_server_worker.py")
)["MCP_SERVER_IMPORTS"]
trusted_script_manifest = json.loads(
    (sequence_protocol_root / "bundled_script_manifest.json").read_text(
        encoding="utf-8"
    )
)
trusted_script_datas = []
note_runtime = run_path(str(entry.with_name("pyinstaller_note_conversion.py")))
note_datas, note_binaries, note_imports = note_runtime["collect_note_runtime"](project_root)
for source_path in sorted(
    {
        record["source_path"]
        for record in trusted_script_manifest["handlers"]
    }
):
    relative = PurePosixPath(source_path)
    if relative.is_absolute() or ".." in relative.parts or relative.suffix != ".py":
        raise ValueError(f"invalid bundled script source path: {source_path}")
    source = sequence_protocol_root.joinpath(*relative.parts)
    if not source.is_file():
        raise FileNotFoundError(source)
    destination = Path("core/beichen_hub/sequence_protocol").joinpath(
        *relative.parent.parts
    )
    trusted_script_datas.append((str(source), str(destination)))

analysis = Analysis(
    [str(entry)],
    pathex=[str(project_root)],
    binaries=[*speech_binaries, *mcp_binaries, *note_binaries],
    datas=[
        *note_datas,
        *collect_data_files("core.beichen_hub", excludes=["data_chart_toolkit/assets/vendor"]),
        *chart_vendor_datas,
        *collect_data_files("core.llm_core"),
        *collect_data_files("core.browser_security", excludes=["financial_policy_cases.json"]),
        *collect_data_files("core.shared", excludes=["note_conversion"]),
        (str(project_root / "tool_packages/browser.service/manifest.json"), "tool_packages/browser.service"),
        *local_llm_datas,
        *trusted_script_datas,
        (str(project_root / "core/llm_core/local_deploy/sovits_worker.py"), "core/llm_core/local_deploy"),
        (str(project_root / "core/llm_core/local_deploy/sovits_native_weights.py"), "core/llm_core/local_deploy"),
        (str(project_root / "core/llm_core/local_deploy/sovits_runtime.py"), "core/llm_core/local_deploy"),
        (str(project_root / "core/beichen_hub/sovits_importer_worker.py"), "core/beichen_hub"),
        *speech_datas,
        *mcp_datas,
    ],
    hiddenimports=[
        "core.shared.note_conversion_cli",
        *note_imports,
        *collect_submodules("core.web_search"),
        "core.conversation_image_codec",
        "core.conversation_image_codec_cli",
        "core.beichen_hub.sequence_protocol.managed_script_worker",
        "core.beichen_hub.sequence_protocol.managed_mcp_server_worker",
        *managed_script_imports,
        *managed_mcp_imports,
        *collect_submodules("core.beichen_hub", filter=lambda name: name != "core.beichen_hub.sovits_importer_worker"),
        *collect_submodules("core.llm_core", filter=lambda name: name != "core.llm_core.local_deploy.sovits_worker"),
        *speech_hiddenimports,
        *websocket_hiddenimports,
        *mcp_hiddenimports,
        *stdlib_hiddenimports,
        "PIL.BmpImagePlugin",
        "PIL.GifImagePlugin",
        "PIL.JpegImagePlugin",
        "PIL.PngImagePlugin",
        "PIL.WebPImagePlugin",
        "markdown_it",
    ],
    hookspath=[],
    hooksconfig={},
    runtime_hooks=[*release_hooks, ocr_worker_hook],
    excludes=[
        *note_runtime["NOTE_RUNTIME_EXCLUDES"],
        "core.llm_core.local_deploy.sovits_worker",
        "core.beichen_hub.sovits_importer_worker",
        "core.yichen_llm_workbench",
        "mypy",
        "pytest",
        "ruff",
        "playwright",
        "tkinter",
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
    name="beichen-sidecar",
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
    name="beichen-sidecar",
)
