import json
from pathlib import Path, PurePosixPath
from runpy import run_path

from PyInstaller.utils.hooks import collect_all, collect_data_files, collect_submodules


project_root = Path(SPECPATH).parents[1]
entry = project_root / "tools" / "sidecar" / "beichen-sidecar-entry.py"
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
    binaries=[*speech_binaries, *mcp_binaries],
    datas=[
        *collect_data_files("core.beichen_hub"),
        *collect_data_files("core.llm_core"),
        *collect_data_files("core.browser_security"),
        *collect_data_files("core.shared"),
        *trusted_script_datas,
        (str(project_root / "core/llm_core/local_deploy/sovits_worker.py"), "core/llm_core/local_deploy"),
        (str(project_root / "core/llm_core/local_deploy/sovits_native_weights.py"), "core/llm_core/local_deploy"),
        (str(project_root / "core/llm_core/local_deploy/sovits_runtime.py"), "core/llm_core/local_deploy"),
        (str(project_root / "core/beichen_hub/sovits_importer_worker.py"), "core/beichen_hub"),
        *speech_datas,
        *mcp_datas,
    ],
    hiddenimports=[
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
        "PIL.BmpImagePlugin",
        "PIL.GifImagePlugin",
        "PIL.JpegImagePlugin",
        "PIL.PngImagePlugin",
        "PIL.WebPImagePlugin",
        "markdown_it",
    ],
    hookspath=[],
    hooksconfig={},
    runtime_hooks=[],
    excludes=[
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
