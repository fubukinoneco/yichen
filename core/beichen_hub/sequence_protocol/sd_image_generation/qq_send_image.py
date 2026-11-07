"""Prepare generated images for delivery to the requesting channel.

The response pipeline and channel adapters send real image files or URLs. This
step converts generated base64 payloads into controlled local PNG artifacts and
declares them through the internal response-attachment envelope.
"""

from __future__ import annotations

import base64
import time
from pathlib import Path
from typing import Any


def run(**kwargs: Any) -> dict[str, Any]:
    """Materialize generated images for the protocol response.

    Args:
        **kwargs: Should include images from webui_txt2img, comfyui_run,
            health_fallback, direct_txt2img or health_check.

    Returns:
        Public delivery summary plus an internal response-attachment envelope.
    """
    # Try to get images from multiple sources
    images = []

    # Check in webui_txt2img result (first check _images_base64 for full data)
    if not images and isinstance(kwargs.get("webui_txt2img"), dict):
        if isinstance(kwargs["webui_txt2img"].get("_images_base64"), list):
            images = kwargs["webui_txt2img"]["_images_base64"]
        elif isinstance(kwargs["webui_txt2img"].get("images"), list):
            images = kwargs["webui_txt2img"]["images"]

    # Check in comfyui_run result
    if not images and isinstance(kwargs.get("comfyui_run"), dict):
        if isinstance(kwargs["comfyui_run"].get("_images_base64"), list):
            images = kwargs["comfyui_run"]["_images_base64"]
        elif isinstance(kwargs["comfyui_run"].get("images"), list):
            images = kwargs["comfyui_run"]["images"]

    # Check in direct_txt2img result
    if not images and isinstance(kwargs.get("direct_txt2img"), dict):
        if isinstance(kwargs["direct_txt2img"].get("_images_base64"), list):
            images = kwargs["direct_txt2img"]["_images_base64"]
        elif isinstance(kwargs["direct_txt2img"].get("images"), list):
            images = kwargs["direct_txt2img"]["images"]

    # The published protocol runs direct_txt2img under the health_fallback
    # node, and the runtime keys script results by node_id.
    if not images and isinstance(kwargs.get("health_fallback"), dict):
        if isinstance(kwargs["health_fallback"].get("_images_base64"), list):
            images = kwargs["health_fallback"]["_images_base64"]
        elif isinstance(kwargs["health_fallback"].get("images"), list):
            images = kwargs["health_fallback"]["images"]

    # Check in health_check result
    if not images and isinstance(kwargs.get("health_check"), dict):
        if isinstance(kwargs["health_check"].get("_images_base64"), list):
            images = kwargs["health_check"]["_images_base64"]
        elif isinstance(kwargs["health_check"].get("images"), list):
            images = kwargs["health_check"]["images"]

    # Check for images in kwargs directly (last resort)
    if not images and isinstance(kwargs.get("images"), list) and kwargs["images"]:
        images = kwargs["images"]

    image_files = _write_images(
        images,
        output_dir=(
            Path(str(kwargs["_runtime_artifact_dir"]))
            if kwargs.get("_runtime_artifact_dir")
            else None
        ),
    )
    return {
        "success": len(images) > 0,
        "image_count": len(images),
        "has_images": len(images) > 0,
        "message": (
            "Images prepared for delivery to the requesting channel"
            if image_files
            else "No generated images were available for delivery"
        ),
        "delivered_attachment_count": len(image_files),
        "_response_attachments": [
            {
                "media_type": "image",
                "filename": Path(item).name,
                "mime_type": "image/png",
                "size_bytes": Path(item).stat().st_size,
                "locators": [
                    {
                        "kind": "local_path",
                        "value": str(Path(item).resolve()),
                        "temporary": True,
                    }
                ],
                "metadata": {"source": "sd_image_generation.generate"},
            }
            for item in image_files
        ],
    }


def _write_images(
    images: list[Any],
    *,
    output_dir: Path | None = None,
) -> list[str]:
    output_dir = output_dir or (
        Path("runtime_state") / "beichen_hub" / "sd_generated"
    )
    output_dir.mkdir(parents=True, exist_ok=True)
    saved: list[str] = []
    timestamp = time.time_ns()
    for index, raw in enumerate(images):
        if not isinstance(raw, str) or not raw.strip():
            continue
        data = raw.strip()
        if data.startswith("[unable to fetch:"):
            continue
        if "," in data and data.lower().startswith("data:"):
            data = data.split(",", 1)[1]
        try:
            missing_padding = (-len(data)) % 4
            image_bytes = base64.b64decode(
                data + ("=" * missing_padding),
                validate=False,
            )
        except Exception:
            continue
        if not image_bytes:
            continue
        path = output_dir / f"sd_{timestamp}_{index}.png"
        path.write_bytes(image_bytes)
        saved.append(str(path.resolve()))
    return saved
