"""Detect which Stable Diffusion backend is available.

Both AUTOMATIC1111 WebUI and ComfyUI share the same model directories,
so only one can be active at a time. This script probes both APIs and
returns the first healthy backend found.
"""

from __future__ import annotations

import json
import urllib.error
import urllib.request
from typing import Any


def detect_backend(
    *,
    webui_url: str = "http://127.0.0.1:7860",
    comfyui_url: str = "http://127.0.0.1:8188",
    timeout_seconds: float = 5.0,
) -> dict[str, Any]:
    """Probe both backends and return the first healthy one.

    Returns a dict with:
      - backend: "webui" | "comfyui" | "none"
      - url: str
      - healthy: bool
      - error: str | None
      - details: dict with minimal version/model info from the backend
    """
    webui_result = _probe_webui(webui_url, timeout_seconds)
    if webui_result["healthy"]:
        return {
            "success": True,
            "backend": "webui",
            "url": webui_url,
            "healthy": True,
            "error": None,
            "details": webui_result["details"],
        }

    comfyui_result = _probe_comfyui(comfyui_url, timeout_seconds)
    if comfyui_result["healthy"]:
        return {
            "success": True,
            "backend": "comfyui",
            "url": comfyui_url,
            "healthy": True,
            "error": None,
            "details": comfyui_result["details"],
        }

    return {
        "success": False,
        "backend": "none",
        "url": "",
        "healthy": False,
        "error": (
            f"WebUI ({webui_url}): {webui_result['error']}; "
            f"ComfyUI ({comfyui_url}): {comfyui_result['error']}"
        ),
        "error_code": "sd_backend_unavailable",
        "details": {},
    }


def _probe_webui(url: str, timeout: float) -> dict[str, Any]:
    """Probe AUTOMATIC1111 WebUI via /sdapi/v1/sd-models endpoint."""
    try:
        req = urllib.request.Request(
            f"{url.rstrip('/')}/sdapi/v1/sd-models",
            method="GET",
        )
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            models = json.loads(resp.read().decode("utf-8"))
        # Also try to get current options for sampler/upscaler info
        try:
            opt_req = urllib.request.Request(
                f"{url.rstrip('/')}/sdapi/v1/options",
                method="GET",
            )
            with urllib.request.urlopen(opt_req, timeout=timeout) as opt_resp:
                options = json.loads(opt_resp.read().decode("utf-8"))
        except Exception:
            options = {}

        # Return minimal details to stay under step message size limit
        sampler_names = []
        for s in options.get("samplers", []):
            name = s.get("name", "") if isinstance(s, dict) else str(s)
            sampler_names.append(name)

        upscaler_names = []
        for u in options.get("upscalers", []):
            name = u.get("name", "") if isinstance(u, dict) else str(u)
            upscaler_names.append(name)

        return {
            "healthy": True,
            "error": None,
            "details": {
                "model_count": len(models),
                "sd_model_checkpoint": options.get("sd_model_checkpoint", ""),
                "sampler_names": sampler_names[:5],
                "upscaler_names": upscaler_names[:5],
            },
        }
    except urllib.error.HTTPError as exc:
        message = f"HTTP {exc.code}: {exc.reason}"
        if exc.code == 404:
            message = (
                "HTTP 404: WebUI is reachable, but its Stable Diffusion API "
                "is unavailable; start WebUI with --api and verify /sdapi/v1."
            )
        return {"healthy": False, "error": message, "details": {}}
    except urllib.error.URLError as exc:
        return {"healthy": False, "error": f"URLError: {exc.reason}", "details": {}}
    except Exception as exc:
        return {"healthy": False, "error": str(exc), "details": {}}


def _probe_comfyui(url: str, timeout: float) -> dict[str, Any]:
    """Probe ComfyUI via /system_stats endpoint (lightweight health check)."""
    try:
        req = urllib.request.Request(
            f"{url.rstrip('/')}/system_stats",
            method="GET",
        )
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            stats = json.loads(resp.read().decode("utf-8"))
        # Also get object_info for available nodes
        try:
            obj_req = urllib.request.Request(
                f"{url.rstrip('/')}/object_info",
                method="GET",
            )
            with urllib.request.urlopen(obj_req, timeout=timeout) as obj_resp:
                object_info = json.loads(obj_resp.read().decode("utf-8"))
        except Exception:
            object_info = {}

        return {
            "healthy": True,
            "error": None,
            "details": {
                "system": stats.get("system", {}),
                "node_count": len(object_info),
                "node_types": sorted(object_info.keys()),
            },
        }
    except urllib.error.HTTPError as exc:
        message = f"HTTP {exc.code}: {exc.reason}"
        if exc.code == 404:
            message = (
                "HTTP 404: ComfyUI is reachable, but /system_stats is not "
                "available at this address."
            )
        return {"healthy": False, "error": message, "details": {}}
    except urllib.error.URLError as exc:
        return {"healthy": False, "error": f"URLError: {exc.reason}", "details": {}}
    except Exception as exc:
        return {"healthy": False, "error": str(exc), "details": {}}


def run(**kwargs: Any) -> dict[str, Any]:
    """Wrapper entry point for sequence protocol runtime."""
    return detect_backend(
        webui_url=kwargs.get("webui_url", "http://127.0.0.1:7860"),
        comfyui_url=kwargs.get("comfyui_url", "http://127.0.0.1:8188"),
        timeout_seconds=kwargs.get("timeout_seconds", 5.0),
    )
