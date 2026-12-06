"""Execute txt2img on AUTOMATIC1111 WebUI.

Provides a function that accepts a comprehensive set of parameters
and returns the generated image(s) as base64-encoded strings.
"""

from __future__ import annotations

import json
import urllib.error
import urllib.request
from typing import Any


def webui_txt2img(
    *,
    url: str = "http://127.0.0.1:7860",
    prompt: str = "1girl",
    negative_prompt: str = "",
    seed: int = -1,
    steps: int = 20,
    cfg_scale: float = 7.0,
    width: int = 512,
    height: int = 512,
    sampler_name: str = "Euler a",
    batch_size: int = 1,
    n_iter: int = 1,
    restore_faces: bool = False,
    tiling: bool = False,
    enable_hr: bool = False,
    hr_scale: float = 2.0,
    hr_upscaler: str = "Latent",
    hr_second_pass_steps: int = 0,
    denoising_strength: float = 0.7,
    override_settings: dict[str, Any] | None = None,
    override_settings_restore_afterwards: bool = True,
    timeout_seconds: float = 120.0,
) -> dict[str, Any]:
    """Execute txt2img via WebUI API.

    Args:
        url: WebUI API base URL
        prompt: Positive prompt text
        negative_prompt: Negative prompt text
        seed: Random seed (-1 for random)
        steps: Sampling steps
        cfg_scale: CFG scale (classifier-free guidance)
        width: Image width in pixels
        height: Image height in pixels
        sampler_name: Sampler name (e.g., "Euler a", "DPM++ 2M Karras")
        batch_size: Number of images per batch
        n_iter: Number of batches
        restore_faces: Enable face restoration
        tiling: Enable tiling mode
        enable_hr: Enable high-res fix
        hr_scale: High-res fix scale factor
        hr_upscaler: High-res fix upscaler name
        hr_second_pass_steps: High-res fix second pass steps (0 = same as steps)
        denoising_strength: Denoising strength for high-res fix
        override_settings: Dict of settings to override (e.g., {"sd_model_checkpoint": "model.ckpt"})
        override_settings_restore_afterwards: Restore settings after generation
        timeout_seconds: Request timeout

    Returns:
        {
            "success": bool,
            "image_count": int,
            "has_image": bool,
            "info_preview": dict,  # summary of generation info
            "parameters": dict,   # parameters used
            "error": str | None,
            "_images_base64": list[str],  # NOT in message output, for internal use
        }
    """
    payload = {
        "prompt": prompt,
        "negative_prompt": negative_prompt,
        "seed": seed,
        "steps": steps,
        "cfg_scale": cfg_scale,
        "width": width,
        "height": height,
        "sampler_name": sampler_name,
        "batch_size": batch_size,
        "n_iter": n_iter,
        "restore_faces": restore_faces,
        "tiling": tiling,
        "enable_hr": enable_hr,
        "hr_scale": hr_scale,
        "hr_upscaler": hr_upscaler,
        "hr_second_pass_steps": hr_second_pass_steps,
        "denoising_strength": denoising_strength,
        "override_settings": override_settings or {},
        "override_settings_restore_afterwards": override_settings_restore_afterwards,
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

        info_preview = {
            "seed_used": info.get("seed", seed),
            "steps": info.get("steps", steps),
            "cfg_scale": info.get("cfg_scale", cfg_scale),
            "sampler": info.get("sampler_name", sampler_name),
            "model": info.get("sd_model_name", ""),
        }

        return {
            "success": True,
            "image_count": len(images),
            "has_image": len(images) > 0,
            "info_preview": info_preview,
            "parameters": payload,
            "error": None,
            "_images_base64": images,  # Keep for internal use, runtime should not include in message
        }
    except urllib.error.HTTPError as exc:
        return {
            "success": False,
            "image_count": 0,
            "has_image": False,
            "info_preview": {},
            "parameters": payload,
            "error": f"HTTP {exc.code}: {exc.reason}",
            "_images_base64": [],
        }
    except Exception as exc:
        return {
            "success": False,
            "image_count": 0,
            "has_image": False,
            "info_preview": {},
            "parameters": payload,
            "error": str(exc),
            "_images_base64": [],
        }


def run(
    *,
    url: str = "http://127.0.0.1:7860",
    prompt: str = "1girl",
    negative_prompt: str = "",
    seed: int = -1,
    steps: int = 20,
    cfg_scale: float = 7.0,
    width: int = 512,
    height: int = 512,
    sampler_name: str = "Euler a",
    batch_size: int = 1,
    n_iter: int = 1,
    restore_faces: bool = False,
    tiling: bool = False,
    enable_hr: bool = False,
    hr_scale: float = 2.0,
    hr_upscaler: str = "Latent",
    hr_second_pass_steps: int = 0,
    denoising_strength: float = 0.7,
    override_settings: dict[str, Any] | None = None,
    override_settings_restore_afterwards: bool = True,
    timeout_seconds: float = 120.0,
    **kwargs: Any,
) -> dict[str, Any]:
    """Wrapper entry point for sequence protocol runtime."""
    # Use url from detect_backend if available
    if "backend" in kwargs and "url" not in kwargs and isinstance(kwargs.get("detect_backend"), dict):
        detect_result = kwargs["detect_backend"]
        if detect_result.get("url"):
            url = detect_result["url"]
    elif "backend" in kwargs and isinstance(kwargs.get("backend"), str) and kwargs.get("url"):
        url = kwargs["url"]
    return webui_txt2img(
        url=url,
        prompt=prompt,
        negative_prompt=negative_prompt,
        seed=seed,
        steps=steps,
        cfg_scale=cfg_scale,
        width=width,
        height=height,
        sampler_name=sampler_name,
        batch_size=batch_size,
        n_iter=n_iter,
        restore_faces=restore_faces,
        tiling=tiling,
        enable_hr=enable_hr,
        hr_scale=hr_scale,
        hr_upscaler=hr_upscaler,
        hr_second_pass_steps=hr_second_pass_steps,
        denoising_strength=denoising_strength,
        override_settings=override_settings,
        override_settings_restore_afterwards=override_settings_restore_afterwards,
        timeout_seconds=timeout_seconds,
    )
