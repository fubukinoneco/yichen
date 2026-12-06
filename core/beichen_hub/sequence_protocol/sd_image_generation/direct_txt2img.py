"""Direct txt2img generation for WebUI.

A self-contained script that detects WebUI, then generates an image
using the provided parameters. Used as a fallback when condition
node routing fails in the main protocol.
"""

from __future__ import annotations

import json
import urllib.error
import urllib.request
from typing import Any


def direct_txt2img(
    *,
    prompt: str = "1girl",
    negative_prompt: str = "",
    width: int = 512,
    height: int = 512,
    steps: int = 20,
    seed: int = -1,
    cfg_scale: float = 7.0,
    sampler_name: str = "Euler a",
    enable_hr: bool = False,
    url: str = "http://127.0.0.1:7860",
    timeout_seconds: float = 120.0,
) -> dict[str, Any]:
    """Detect WebUI and generate an image.

    Args:
        prompt: Positive prompt
        negative_prompt: Negative prompt
        width: Image width
        height: Image height
        steps: Sampling steps
        seed: Random seed (-1 for random)
        cfg_scale: CFG scale
        sampler_name: Sampler name
        enable_hr: Enable high-res fix
        url: WebUI base URL
        timeout_seconds: Request timeout

    Returns:
        Generation result with image info
    """
    # Step 1: Probe WebUI
    try:
        req = urllib.request.Request(
            f"{url.rstrip('/')}/sdapi/v1/sd-models", method="GET"
        )
        with urllib.request.urlopen(req, timeout=5.0) as resp:
            models = json.loads(resp.read().decode("utf-8"))
    except Exception as exc:
        return {
            "success": False,
            "error": f"WebUI probe failed: {exc}",
            "backend_healthy": False,
            "_images_base64": [],
        }

    # Step 2: Get current model info
    current_model = ""
    try:
        opt_req = urllib.request.Request(
            f"{url.rstrip('/')}/sdapi/v1/options", method="GET"
        )
        with urllib.request.urlopen(opt_req, timeout=5.0) as opt_resp:
            options = json.loads(opt_resp.read().decode("utf-8"))
            current_model = options.get("sd_model_checkpoint", "")
    except Exception:
        pass

    # Step 3: Generate image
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

        return {
            "success": True,
            "backend_healthy": True,
            "current_model": current_model,
            "model_count": len(models),
            "image_count": len(images),
            "has_image": len(images) > 0,
            "seed_used": info.get("seed", seed),
            "info_preview": {
                "seed": info.get("seed"),
                "steps": info.get("steps"),
                "cfg_scale": info.get("cfg_scale"),
                "width": info.get("width"),
                "height": info.get("height"),
                "sampler": info.get("sampler_name"),
                "model": info.get("sd_model_name", current_model),
            },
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
            "backend_healthy": True,
            "error": f"HTTP {exc.code}: {exc.reason} - {error_body[:300]}",
            "_images_base64": [],
        }
    except Exception as exc:
        return {
            "success": False,
            "backend_healthy": True,
            "error": str(exc),
            "_images_base64": [],
        }


def run(**kwargs: Any) -> dict[str, Any]:
    """Wrapper entry point for sequence protocol runtime."""
    url = kwargs.get("url", "http://127.0.0.1:7860")
    if not url and isinstance(kwargs.get("detect_backend"), dict):
        url = kwargs["detect_backend"].get("url", "http://127.0.0.1:7860")
    return direct_txt2img(
        url=url,
        prompt=kwargs.get("prompt", "1girl"),
        negative_prompt=kwargs.get("negative_prompt", ""),
        width=kwargs.get("width", 512),
        height=kwargs.get("height", 512),
        steps=kwargs.get("steps", 20),
        seed=kwargs.get("seed", -1),
        cfg_scale=kwargs.get("cfg_scale", 7.0),
        sampler_name=kwargs.get("sampler_name", "Euler a"),
        enable_hr=kwargs.get("enable_hr", False),
        timeout_seconds=kwargs.get("timeout_seconds", 120.0),
    )