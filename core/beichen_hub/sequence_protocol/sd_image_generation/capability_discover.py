"""Discover available capabilities from a Stable Diffusion backend.

For WebUI: queries /sdapi/v1/samplers, /sdapi/v1/upscalers, /sdapi/v1/sd-models
For ComfyUI: queries /object_info to enumerate available node types
"""

from __future__ import annotations

import json
import urllib.error
import urllib.request
from typing import Any


def discover_capabilities(
    *,
    backend: str,
    url: str,
    timeout_seconds: float = 5.0,
) -> dict[str, Any]:
    """Discover capabilities from the given backend.

    Args:
        backend: "webui" or "comfyui"
        url: Base URL of the backend API
        timeout_seconds: Request timeout

    Returns a dict with:
      - backend: str
      - url: str
      - capabilities: dict with backend-specific capability lists
    """
    if backend == "webui":
        return _discover_webui(url, timeout_seconds)
    if backend == "comfyui":
        return _discover_comfyui(url, timeout_seconds)
    return {
        "backend": backend,
        "url": url,
        "capabilities": {},
        "error": f"Unknown backend: {backend}",
    }


def _discover_webui(url: str, timeout: float) -> dict[str, Any]:
    """Discover WebUI capabilities (simplified summary to stay under 2048 chars)."""
    base = url.rstrip("/")
    capabilities: dict[str, Any] = {}

    # SD Models (summary only)
    try:
        req = urllib.request.Request(f"{base}/sdapi/v1/sd-models", method="GET")
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            sd_models = json.loads(resp.read().decode("utf-8"))
        capabilities["sd_model_count"] = len(sd_models)
        if sd_models:
            capabilities["sd_model_names"] = [m.get("title", m.get("name", "")) for m in sd_models[:5]]
    except Exception as exc:
        capabilities["sd_model_count"] = 0
        capabilities["sd_model_names"] = []
        capabilities["sd_models_error"] = str(exc)[:100]

    # Samplers (summary only)
    try:
        req = urllib.request.Request(f"{base}/sdapi/v1/samplers", method="GET")
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            samplers = json.loads(resp.read().decode("utf-8"))
        capabilities["sampler_count"] = len(samplers)
        if samplers:
            capabilities["sampler_names"] = [s.get("name", "") for s in samplers[:5]]
    except Exception as exc:
        capabilities["sampler_count"] = 0
        capabilities["sampler_names"] = []
        capabilities["samplers_error"] = str(exc)[:100]

    # Upscalers (summary only)
    try:
        req = urllib.request.Request(f"{base}/sdapi/v1/upscalers", method="GET")
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            upscalers = json.loads(resp.read().decode("utf-8"))
        capabilities["upscaler_count"] = len(upscalers)
        if upscalers:
            capabilities["upscaler_names"] = [u.get("name", "") for u in upscalers[:5]]
    except Exception as exc:
        capabilities["upscaler_count"] = 0
        capabilities["upscaler_names"] = []
        capabilities["upscalers_error"] = str(exc)[:100]

    # Options (summary only)
    try:
        req = urllib.request.Request(f"{base}/sdapi/v1/options", method="GET")
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            options = json.loads(resp.read().decode("utf-8"))
        capabilities["current_sd_model_checkpoint"] = options.get("sd_model_checkpoint", "")
    except Exception as exc:
        capabilities["current_sd_model_checkpoint"] = ""
        capabilities["options_error"] = str(exc)[:100]

    return {
        "backend": "webui",
        "url": url,
        "capabilities": capabilities,
    }


def _discover_comfyui(url: str, timeout: float) -> dict[str, Any]:
    """Discover ComfyUI capabilities via /object_info (simplified summary)."""
    base = url.rstrip("/")
    capabilities: dict[str, Any] = {}

    try:
        req = urllib.request.Request(f"{base}/object_info", method="GET")
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            object_info = json.loads(resp.read().decode("utf-8"))
    except Exception as exc:
        return {
            "backend": "comfyui",
            "url": url,
            "capabilities": {},
            "error": str(exc)[:200],
        }

    # Categorize nodes by type for LLM consumption
    categories: dict[str, list[str]] = {
        "loaders": [],
        "samplers": [],
        "conditioning": [],
        "latent": [],
        "image": [],
        "vae": [],
        "upscale": [],
        "controlnet": [],
        "ipadapter": [],
        "other": [],
    }

    for node_name, node_info in object_info.items():
        name_lower = node_name.lower()
        if "load" in name_lower or "checkpoint" in name_lower:
            categories["loaders"].append(node_name)
        elif "sampler" in name_lower or "ksample" in name_lower:
            categories["samplers"].append(node_name)
        elif "clip" in name_lower or "condition" in name_lower or "encode" in name_lower:
            categories["conditioning"].append(node_name)
        elif "latent" in name_lower or "vae" in name_lower:
            categories["latent"].append(node_name)
        elif "image" in name_lower or "preview" in name_lower or "save" in name_lower:
            categories["image"].append(node_name)
        elif "vae" in name_lower:
            categories["vae"].append(node_name)
        elif "upscale" in name_lower:
            categories["upscale"].append(node_name)
        elif "controlnet" in name_lower:
            categories["controlnet"].append(node_name)
        elif "ipadapter" in name_lower:
            categories["ipadapter"].append(node_name)
        else:
            categories["other"].append(node_name)

    capabilities["total_nodes"] = len(object_info)
    # Only keep counts and first 5 names per category to stay under 2048 chars
    category_summary = {}
    for category_name, node_names in categories.items():
        category_summary[f"{category_name}_count"] = len(node_names)
        if node_names:
            category_summary[f"{category_name}_sample"] = node_names[:5]
    capabilities["node_categories_summary"] = category_summary

    return {
        "backend": "comfyui",
        "url": url,
        "capabilities": capabilities,
    }


def run(**kwargs: Any) -> dict[str, Any]:
    """Wrapper entry point for sequence protocol runtime."""
    backend = kwargs.get("backend", "none")
    url = kwargs.get("url", "")
    if not url and isinstance(kwargs.get("detect_backend"), dict):
        url = kwargs["detect_backend"].get("url", "")
        if not backend:
            backend = kwargs["detect_backend"].get("backend", "none")
    if not url and kwargs.get("detect_backend"):
        url = kwargs["detect_backend"].get("url", "")
        if not backend:
            backend = kwargs["detect_backend"].get("backend", "none")
    return discover_capabilities(
        backend=backend,
        url=url,
        timeout_seconds=kwargs.get("timeout_seconds", 5.0),
    )