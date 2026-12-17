from __future__ import annotations

import sys

VISION_CONTROL_UTILITY_SWITCH = "--vision-control-utility"
MANAGED_SCRIPT_UTILITY_SWITCH = "--managed-script-worker"
MANAGED_MCP_UTILITY_SWITCH = "--managed-mcp-worker"
MAINTENANCE_INSPECT_SWITCH = "--maintenance-inspect"
CONVERSATION_IMAGE_CODEC_SWITCH = "--conversation-image-codec"
OCR_WORKER_SWITCH = "--ocr-worker"
WINDOWS_11_X64_REQUIRED = "maintenance.platform.windows_11_x64_required"
WINDOWS_11_X64_UNAVAILABLE = "maintenance.platform.windows_11_x64_detection_unavailable"


def _system_dll(name):
    # Use native System32-only search before the frozen ctypes binder, which
    # otherwise tries a bundled file with the requested basename in _MEIPASS.
    import ctypes
    from _ctypes import LoadLibrary

    return ctypes.WinDLL("", handle=LoadLibrary(name, 0x00000800))


def _windows_version() -> tuple[int, int, int, int, int] | None:
    import ctypes
    from ctypes import wintypes

    class OsVersionInfoEx(ctypes.Structure):
        _fields_ = [
            (version_field, wintypes.DWORD)
            for version_field in ("size", "major", "minor", "build", "platform")
        ] + [
            ("service_pack", wintypes.WCHAR * 128),
            ("service_pack_major", wintypes.WORD),
            ("service_pack_minor", wintypes.WORD),
            ("suite_mask", wintypes.WORD),
            ("product_type", wintypes.BYTE),
            ("reserved", wintypes.BYTE),
        ]

    query = _system_dll("ntdll.dll").RtlGetVersion
    query.argtypes = (ctypes.POINTER(OsVersionInfoEx),)
    query.restype = ctypes.c_long
    version = OsVersionInfoEx(size=ctypes.sizeof(OsVersionInfoEx))
    if query(ctypes.byref(version)) < 0:
        return None
    return (version.major, version.minor, version.build, version.platform, version.product_type)


def _native_machine() -> int | None:
    import ctypes
    from ctypes import wintypes

    kernel = _system_dll("kernel32.dll")
    get_process = kernel.GetCurrentProcess
    get_process.argtypes = ()
    get_process.restype = wintypes.HANDLE
    query = kernel.IsWow64Process2
    query.argtypes = (wintypes.HANDLE, ctypes.POINTER(wintypes.USHORT), ctypes.POINTER(wintypes.USHORT))
    query.restype = wintypes.BOOL
    process, native = wintypes.USHORT(), wintypes.USHORT()
    if not query(get_process(), ctypes.byref(process), ctypes.byref(native)) or not native.value:
        return None
    return native.value


def _windows_021_maintenance_rejection() -> str | None:
    try:
        version = _windows_version()
        if version is None:
            return WINDOWS_11_X64_UNAVAILABLE
        major, minor, build, platform, product = version
        if platform != 2 or not major or not build or product not in (1, 2, 3):
            return WINDOWS_11_X64_UNAVAILABLE
        if (major, minor) != (10, 0) or build < 22000 or product != 1:
            return WINDOWS_11_X64_REQUIRED
        machine = _native_machine()
    except (AttributeError, ImportError, OSError):
        return WINDOWS_11_X64_UNAVAILABLE
    if machine is None:
        return WINDOWS_11_X64_UNAVAILABLE
    return None if machine == 0x8664 else WINDOWS_11_X64_REQUIRED


def main() -> int:
    if sys.argv[1:2] == ["--note-conversion"]:
        from core.shared.note_conversion_cli import main as note_conversion_main

        return note_conversion_main(sys.argv[2:])
    if sys.argv[1:2] == [OCR_WORKER_SWITCH]:
        from core.llm_core_ocr_worker_bootstrap import worker_main

        return worker_main(sys.argv[2:])
    if len(sys.argv) > 1 and sys.argv[1] == CONVERSATION_IMAGE_CODEC_SWITCH:
        from core.conversation_image_codec_cli import main as image_codec_main

        return image_codec_main(sys.argv[2:])
    if len(sys.argv) > 1 and sys.argv[1] == MAINTENANCE_INSPECT_SWITCH:
        if (
            sys.platform == "win32"
            and getattr(sys, "frozen", False) is True
            and getattr(sys, "_yichen_windows_021_only", False) is True
        ):
            rejection = _windows_021_maintenance_rejection()
            if rejection is not None:
                import json

                print(json.dumps({
                    "schema_version": 1,
                    "read_only": True,
                    "supported": False,
                    "block_reasons": [rejection],
                }))
                return 2
        from core.beichen_hub.maintenance_inspect import main as maintenance_main

        return maintenance_main(sys.argv[2:])
    if len(sys.argv) > 1 and sys.argv[1] == MANAGED_SCRIPT_UTILITY_SWITCH:
        from core.beichen_hub.sequence_protocol.managed_script_worker import (
            main as managed_script_main,
        )

        return managed_script_main(sys.argv[2:])
    if len(sys.argv) > 1 and sys.argv[1] == MANAGED_MCP_UTILITY_SWITCH:
        from core.beichen_hub.sequence_protocol.managed_mcp_server_worker import (
            main as managed_mcp_main,
        )

        return managed_mcp_main(sys.argv[2:])
    if len(sys.argv) > 1 and sys.argv[1] == VISION_CONTROL_UTILITY_SWITCH:
        from core.beichen_hub.tools.vision_control.utility_cli import (
            main as vision_control_main,
        )

        return vision_control_main(sys.argv[2:])
    from core.beichen_hub.sidecar import main as sidecar_main

    return sidecar_main()


if __name__ == "__main__":
    raise SystemExit(main())
