"""Mount OCR libraries before the frozen host can preload other versions."""

from __future__ import annotations

import argparse
from pathlib import Path
import site
import stat
import sys


_frozen_arguments: tuple[str, ...] | None = None


def checked_runtime_root(value: str | Path) -> Path:
    root = Path(value)
    if not root.is_absolute() or any(part in {".", ".."} for part in str(value).replace("\\", "/").split("/")):
        raise ValueError("OCR software must have an absolute path")
    info = root.lstat()
    resolved = root.resolve(strict=True)
    if (not stat.S_ISDIR(info.st_mode) or getattr(info, "st_file_attributes", 0) & 0x400
            or resolved != root):
        raise ValueError("OCR software paths cannot traverse links")
    return resolved


def _prepare_worker_runtime(argv: list[str]) -> bool:
    parser = argparse.ArgumentParser(prog="furnace-ocr-worker")
    parser.add_argument("--ocr-runtime-root", required=True)
    options = parser.parse_args(argv)
    try:
        root = checked_runtime_root(options.ocr_runtime_root)
        python_runtime = checked_runtime_root(root / "python-runtime")
        if python_runtime.parent != root:
            raise ValueError("OCR library package left its runtime")
        import_path = str(python_runtime)
        drive = python_runtime.drive
        if (sys.platform == "win32" and len(drive) == 6
                and drive.startswith("\\\\?\\") and drive.endswith(":")):
            # Paddle appends base\..\libs. Win32 only normalizes that spelling without the verbatim prefix.
            ordinary = Path(import_path[4:])
            if not ordinary.samefile(python_runtime):
                raise ValueError("Ordinary OCR import path differs from its checked runtime")
            import_path = str(ordinary)
    except (OSError, RuntimeError, ValueError):
        return False
    if import_path not in sys.path:
        sys.path.insert(0, import_path)
    if bool(getattr(sys, "frozen", False)) and site.USER_SITE is None:
        site.USER_SITE = import_path
    return True


def prepare_frozen_worker_runtime(argv: list[str]) -> bool:
    global _frozen_arguments
    if not _prepare_worker_runtime(argv):
        return False
    _frozen_arguments = tuple(argv)
    return True


def worker_main(argv: list[str]) -> int:
    if _frozen_arguments != tuple(argv) and not _prepare_worker_runtime(argv):
        return 2
    from core.llm_core.ocr.worker import main

    return main()
