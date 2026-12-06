"""Vision+Control module - local capture cache and cleanup.

Captures written by this module live only under this module's .runtime/captures
folder. YiChen's own page-capture storage is intentionally never touched.
"""

from __future__ import annotations

import json
import time
from pathlib import Path
from typing import Any

from .screen_capture import capture_target_png, png_pixel_size

MODULE_DIR = Path(__file__).resolve().parent
CACHE_DIR = MODULE_DIR / ".runtime" / "captures"
MAX_CACHE_FILES = 10
DEFAULT_CACHE_FILES = 10
DEFAULT_CLEANUP_COUNT = 5


def _capture_name(purpose: str) -> str:
    nonce = f"{time.time_ns():020d}"
    return f"{purpose}-{nonce}.png"


def _meta_name(png_path: Path) -> Path:
    return png_path.with_suffix(".png.meta.json")


def _write_meta(png_path: Path, metadata: dict[str, Any]) -> None:
    _meta_name(png_path).write_text(
        json.dumps(metadata, ensure_ascii=False, sort_keys=True),
        encoding="utf-8",
    )


def _list_captures(cache_dir: Path) -> list[Path]:
    if not cache_dir.is_dir():
        return []
    return sorted(
        [path for path in cache_dir.iterdir() if path.is_file() and path.suffix.lower() == ".png"],
        key=lambda path: path.stat().st_ctime,
    )


def cleanup_capture_cache(
    *,
    cache_dir: Path = CACHE_DIR,
    max_files: int = DEFAULT_CACHE_FILES,
    cleanup_count: int = DEFAULT_CLEANUP_COUNT,
) -> dict[str, int]:
    """Remove the oldest captures when the cache exceeds the hard user cap.

    The module cache is intentionally bounded to ten PNGs.  ``cleanup_count``
    is a batch size, but overflow is always removed as well so an old caller
    cannot leave more than the hard cap behind.
    """
    max_files = max(1, min(MAX_CACHE_FILES, int(max_files)))
    cleanup_count = max(1, min(max_files, int(cleanup_count)))
    cache_dir.mkdir(parents=True, exist_ok=True)
    files = _list_captures(cache_dir)
    before = len(files)
    if before <= max_files:
        return {"removed": 0, "remaining": before}
    remove = files[: max(cleanup_count, before - max_files)]
    for path in remove:
        try:
            path.unlink(missing_ok=True)
        except OSError:
            continue
        try:
            _meta_name(path).unlink(missing_ok=True)
        except OSError:
            continue
    after = len(_list_captures(cache_dir))
    return {"removed": before - after, "remaining": after}


def capture_and_cache(
    *,
    resolution: str = "720p",
    purpose: str = "sentinel",
    cache_dir: Path = CACHE_DIR,
    max_files: int = DEFAULT_CACHE_FILES,
    cleanup_count: int = DEFAULT_CLEANUP_COUNT,
    target_kind: str = "display",
    target_id: str | None = None,
    timings: dict[str, float] | None = None,
) -> dict[str, Any]:
    max_files = max(1, min(MAX_CACHE_FILES, int(max_files)))
    cleanup_count = max(1, min(max_files, int(cleanup_count)))
    cache_dir.mkdir(parents=True, exist_ok=True)
    data = capture_target_png(
        target_kind=target_kind,
        target_id=target_id,
        resolution=resolution,
        timings=timings,
    )
    width, height = png_pixel_size(data)
    png_path = cache_dir / _capture_name(purpose)
    png_path.write_bytes(data)
    _write_meta(
        png_path,
        {
            "purpose": purpose,
            "resolution": resolution,
            "target_kind": target_kind,
            "target_id": target_id,
            "requested_at": int(time.time() * 1000),
            "width": width,
            "height": height,
            "mime_type": "image/png",
            "size_bytes": len(data),
        },
    )
    cleanup = cleanup_capture_cache(
        cache_dir=cache_dir, max_files=max_files, cleanup_count=cleanup_count
    )
    return {
        "ok": True,
        "path": str(png_path),
        "mime_type": "image/png",
        "size_bytes": len(data),
        "pixel_size": {"width": width, "height": height},
        "cleanup": cleanup,
    }
