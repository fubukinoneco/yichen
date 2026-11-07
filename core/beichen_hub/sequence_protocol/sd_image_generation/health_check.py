"""Health check and fallback txt2img for Stable Diffusion backends.

When called as health check, probes the backend and returns health status.
When called with prompt parameters, runs txt2img directly via WebUI API.
"""

from __future__ import annotations

import json
import urllib.error
import urllib.request
from typing import Any


def run(**kwargs: Any) -> dict[str, Any]:
    """Entry point for protocol runtime: generate and save image with default params."""
    url = kwargs.get("url", "http://127.0.0.1:7860")
    prompt = kwargs.get("prompt", "1girl, masterpiece, best quality, high quality, detailed face")
    negative_prompt = kwargs.get("negative_prompt", "nsfw, low quality, bad anatomy, ugly")
    backend = kwargs.get("backend", "webui")
    
    if not url and isinstance(kwargs.get("detect_backend"), dict):
        url = kwargs["detect_backend"].get("url", "http://127.0.0.1:7860")
        backend = kwargs["detect_backend"].get("backend", "webui")
    
    # Just run health check if no prompt given
    if not prompt:
        return check_health(backend=backend, url=url)
    
    # Otherwise run txt2img
    return check_health(
        backend=backend,
        url=url,
        prompt=prompt,
        negative_prompt=negative_prompt,
        width=kwargs.get("width", 512),
        height=kwargs.get("height", 512),
        steps=kwargs.get("steps", 20),
        seed=kwargs.get("seed", -1),
        cfg_scale=kwargs.get("cfg_scale", 7.0),
        sampler_name=kwargs.get("sampler_name", "Euler a"),
        enable_hr=kwargs.get("enable_hr", False),
        timeout_seconds=kwargs.get("timeout_seconds", 120.0),
    )


def check_health(
    *,
    backend: str = "webui",
    url: str = "http://127.0.0.1:7860",
    prompt: str = "",
    negative_prompt: str = "",
    width: int = 512,
    height: int = 512,
    steps: int = 20,
    seed: int = -1,
    cfg_scale: float = 7.0,
    sampler_name: str = "Euler a",
    enable_hr: bool = False,
    timeout_seconds: float = 120.0,
) -> dict[str, Any]:
    """Check backend health, or generate image if prompt provided.

    Args:
        backend: "webui" or "comfyui"
        url: Base URL of the backend API
        prompt: Positive prompt (if empty, just runs health check)
        negative_prompt: Negative prompt
        width: Image width
        height: Image height
        steps: Sampling steps
        seed: Random seed (-1 for random)
        cfg_scale: CFG scale
        sampler_name: Sampler name
        enable_hr: Enable high-res fix
        timeout_seconds: Request timeout

    Returns:
        Health check or image generation result
    """
    if not prompt:
        # Health check mode
        if backend == "webui":
            return _check_webui(url, 5.0)
        if backend == "comfyui":
            return _check_comfyui(url, 5.0)
        return {"healthy": False, "error": f"Unknown backend: {backend}", "details": {}}

    # Image generation mode - directly call WebUI txt2img
    payload = {
        "prompt": prompt,
        "negative_prompt": negative_prompt,
        "seed": seed,
        "steps": steps,
        "cfg_scale": cfg_scale,
        "width": width,
        "height": height,
        "sampler_name": sampler_name,
        "batch_size": 1,
        "n_iter": 1,
        "restore_faces": False,
        "tiling": False,
        "enable_hr": enable_hr,
    }

    try:
        data = json.dumps(payload).encode("utf-8")
        req = urllib.request.Request(
            f"{url.rstrip('/')}/sdapi/v1/txt2img",
            data=data,
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with urllib.request.urlopen(req, timeout=timeout_seconds) as resp:
            result = json.loads(resp.read().decode("utf-8"))

        images = result.get("images", [])
        info = {}
        try:
            info = json.loads(result.get("info", "{}"))
        except (json.JSONDecodeError, TypeError):
            info = {"raw_info": result.get("info", "")}

        # Return first image as base64 (trimmed preview for safety)
        return {
            "success": True,
            "image_count": len(images),
            "image_preview": images[0][:200] + "..." if images else "",
            "has_image": len(images) > 0,
            "seed_used": info.get("seed", seed),
            "error": None,
            "_images_base64": images,
        }
    except urllib.error.HTTPError as exc:
        error_body = ""
        try:
            error_body = exc.read().decode("utf-8")
        except Exception:
            pass
        return {
            "success": False,
            "image_count": 0,
            "error": f"HTTP {exc.code}: {exc.reason} - {error_body[:200]}",
            "_images_base64": [],
        }
    except Exception as exc:
        return {
            "success": False,
            "image_count": 0,
            "error": str(exc),
            "_images_base64": [],
        }


def _check_webui(url: str, timeout: float) -> dict[str, Any]:
    try:
        req = urllib.request.Request(
            f"{url.rstrip('/')}/sdapi/v1/sd-models", method="GET"
        )
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            models = json.loads(resp.read().decode("utf-8"))
        return {
            "healthy": True,
            "error": None,
            "details": {"model_count": len(models)},
        }
    except Exception as exc:
        return {"healthy": False, "error": str(exc), "details": {}}


def _check_comfyui(url: str, timeout: float) -> dict[str, Any]:
    try:
        req = urllib.request.Request(
            f"{url.rstrip('/')}/system_stats", method="GET"
        )
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            stats = json.loads(resp.read().decode("utf-8"))
        return {
            "healthy": True,
            "error": None,
            "details": {"system": stats.get("system", {})},
        }
    except Exception as exc:
        return {"healthy": False, "error": str(exc), "details": {}}
