"""Bounded host configuration and common options for the renderer adapters."""
from __future__ import annotations

import hashlib
import os
import platform
import re
import sys
from dataclasses import dataclass
from pathlib import Path
from types import ModuleType


MAX_PAGES = 64
MAX_IMAGE_PIXELS = 45_000_000
MAX_IMAGE_EDGE = 16_384
MAX_ARCHIVE_BYTES = 160 * 1024**2
MAX_VECTOR_BYTES = 32 * 1024**2


class ConversionError(ValueError):
    def __init__(self, message: str, *, code: str = "render_failed"):
        super().__init__(message)
        self.code = code


def require(module: str) -> ModuleType:
    # Resolve only the requested renderer, without importing arbitrary module names.
    try:
        match module:
            case "PIL":
                import PIL
                return PIL
            case "numpy":
                import numpy
                lib, api = numpy, "asarray"
            case "cv2":
                import cv2
                lib, api = cv2, "getPerspectiveTransform"
            case "resvg_py":
                import resvg_py
                lib, api = resvg_py, "svg_to_bytes"
            case "pymupdf":
                import pymupdf
                lib, api = pymupdf, "open"
            case "reportlab.pdfgen.canvas":
                from reportlab.pdfgen import canvas
                lib, api = canvas, "Canvas"
            case "pillow_heif":
                import pillow_heif
                lib, api = pillow_heif, "register_heif_opener"
            case "vtracer":
                import vtracer
                lib, api = vtracer, "Config"
            case _:
                raise ImportError(module)
        if not callable(getattr(lib, api, None)):
            raise ImportError(module)
        return lib
    except (ImportError, OSError, RuntimeError) as exc:
        raise ConversionError(
            f"Installation is missing a usable note converter component: {module}",
            code="runtime_unavailable",
        ) from exc


_SAMSUNG_SHA256 = {
    ("Windows", "x86_64"): "71ae03512e33696529f7ced96ca72bf4ef8837a93593797c32bf52ecaf4d7af6",
    ("Linux", "x86_64"): "678d22e4b2c6e4b7a65fa19da5bedc37ca720ad44e7e154ab0d0fca5f4e14dca",
    ("Darwin", "aarch64"): "3cb539a0e840a1ba13d78047ec5db2da412d260a89bb397c984f548c16f76d3c",
}


def samsung_program() -> Path:
    """Verify the bundled standalone executable; never use PATH or run setup."""
    machine = platform.machine().lower()
    arch = {"amd64": "x86_64", "arm64": "aarch64"}.get(machine, machine)
    system = platform.system()
    digest = _SAMSUNG_SHA256.get((system, arch))
    suffix = {"Windows": "windows.exe", "Linux": "linux", "Darwin": "macos"}.get(system)
    try:
        if not digest or not suffix:
            raise OSError
        if getattr(sys, "frozen", False):
            root = Path(getattr(sys, "_MEIPASS", "")) / "note-conversion" / "samsung"
            if not root.is_absolute():
                raise OSError
        else:
            root = Path(__file__).resolve().parents[5] / "third_party" / "note-conversion" / "samsung"
        path = root / f"sdocx-cli-{arch}-{suffix}"
        if path.drive.startswith("\\\\") or not path.is_file() or path.stat().st_size > 20 * 1024**2 or not os.access(path, os.X_OK):
            raise OSError
        with path.open("rb") as stream:
            if hashlib.file_digest(stream, "sha256").hexdigest() != digest:
                raise OSError
        return path
    except (OSError, ValueError) as exc:
        raise ConversionError(
            "Bundled Samsung sdocx-cli 1.0.1 is missing or failed its identity check.",
            code="runtime_unavailable",
        ) from exc


def page_numbers(spec: str, total: int) -> list[int]:
    if not 1 <= total <= MAX_PAGES:
        raise ConversionError("Source page count is outside the supported limit.", code="limits_exceeded")
    if spec == "all":
        return list(range(1, total + 1))
    result = set()
    for term in spec.split(","):
        match = re.fullmatch(r"([0-9]{1,3})(?:\s*-\s*([0-9]{1,3}))?", term.strip())
        if not match:
            raise ConversionError("Use page numbers such as 1,3-5.", code="invalid_option")
        first, last = int(match[1]), int(match[2] or match[1])
        if not 1 <= first <= last <= total:
            raise ConversionError("Selected page number is outside the source.", code="invalid_option")
        result.update(range(first, last + 1))
    return sorted(result)


@dataclass(frozen=True)
class Options:
    pages: str = "all"
    width: int | None = None
    tile: int = 6144
    mode: str = "auto"
    corners: list[tuple[float, float]] | None = None
    full_page: bool = False
    quality: str = "original"
    trace: str = "off"
    samsung_order: str = "ink-top"
