"""Execute image generation on ComfyUI.

ComfyUI uses a workflow-based API where you POST a JSON workflow
to /prompt and poll for results. This module provides functions to:
1. Build a basic txt2img workflow from parameters
2. Submit a workflow and wait for completion
3. Retrieve generated images
"""

from __future__ import annotations

import json
import time
import urllib.error
import urllib.request
from typing import Any


# ---------------------------------------------------------------------------
# Workflow builder: constructs a ComfyUI workflow JSON from high-level params
# ---------------------------------------------------------------------------

def build_txt2img_workflow(
    *,
    prompt: str,
    negative_prompt: str = "",
    checkpoint: str = "",
    seed: int = -1,
    steps: int = 20,
    cfg: float = 7.0,
    width: int = 512,
    height: int = 512,
    sampler_name: str = "euler",
    scheduler: str = "normal",
    batch_size: int = 1,
) -> dict[str, Any]:
    """Build a ComfyUI txt2img workflow dict.

    The workflow uses standard nodes:
      - CheckpointLoaderSimple (node 4)
      - CLIPTextEncode for positive (node 6) and negative (node 7)
      - EmptyLatentImage (node 5)
      - KSampler (node 3)
      - VAEDecode (node 8)
      - SaveImage (node 9)

    Returns a dict that can be submitted to ComfyUI /prompt endpoint.
    """
    import random

    if seed == -1:
        seed = random.randint(0, 2**32 - 1)

    workflow: dict[str, Any] = {
        "3": {
            "inputs": {
                "seed": seed,
                "steps": steps,
                "cfg": cfg,
                "sampler_name": sampler_name,
                "scheduler": scheduler,
                "denoise": 1.0,
                "model": ["4", 0],
                "positive": ["6", 0],
                "negative": ["7", 0],
                "latent_image": ["5", 0],
            },
            "class_type": "KSampler",
            "_meta": {"title": "KSampler"},
        },
        "4": {
            "inputs": {
                "ckpt_name": checkpoint or "",
            },
            "class_type": "CheckpointLoaderSimple",
            "_meta": {"title": "Load Checkpoint"},
        },
        "5": {
            "inputs": {
                "width": width,
                "height": height,
                "batch_size": batch_size,
            },
            "class_type": "EmptyLatentImage",
            "_meta": {"title": "Empty Latent Image"},
        },
        "6": {
            "inputs": {
                "text": prompt,
                "clip": ["4", 1],
            },
            "class_type": "CLIPTextEncode",
            "_meta": {"title": "CLIP Text Encode (Positive)"},
        },
        "7": {
            "inputs": {
                "text": negative_prompt,
                "clip": ["4", 1],
            },
            "class_type": "CLIPTextEncode",
            "_meta": {"title": "CLIP Text Encode (Negative)"},
        },
        "8": {
            "inputs": {
                "samples": ["3", 0],
                "vae": ["4", 2],
            },
            "class_type": "VAEDecode",
            "_meta": {"title": "VAE Decode"},
        },
        "9": {
            "inputs": {
                "filename_prefix": "ComfyUI",
                "images": ["8", 0],
            },
            "class_type": "SaveImage",
            "_meta": {"title": "Save Image"},
        },
    }

    return workflow


def build_img2img_workflow(
    *,
    prompt: str,
    negative_prompt: str = "",
    checkpoint: str = "",
    seed: int = -1,
    steps: int = 20,
    cfg: float = 7.0,
    denoise: float = 0.75,
    sampler_name: str = "euler",
    scheduler: str = "normal",
    input_image_base64: str = "",
) -> dict[str, Any]:
    """Build a ComfyUI img2img workflow dict.

    Adds a LoadImage node (node 10) and VAEEncode (node 11) before the KSampler.
    """
    import random

    if seed == -1:
        seed = random.randint(0, 2**32 - 1)

    workflow: dict[str, Any] = {
        "3": {
            "inputs": {
                "seed": seed,
                "steps": steps,
                "cfg": cfg,
                "sampler_name": sampler_name,
                "scheduler": scheduler,
                "denoise": denoise,
                "model": ["4", 0],
                "positive": ["6", 0],
                "negative": ["7", 0],
                "latent_image": ["11", 0],
            },
            "class_type": "KSampler",
            "_meta": {"title": "KSampler"},
        },
        "4": {
            "inputs": {
                "ckpt_name": checkpoint or "",
            },
            "class_type": "CheckpointLoaderSimple",
            "_meta": {"title": "Load Checkpoint"},
        },
        "6": {
            "inputs": {
                "text": prompt,
                "clip": ["4", 1],
            },
            "class_type": "CLIPTextEncode",
            "_meta": {"title": "CLIP Text Encode (Positive)"},
        },
        "7": {
            "inputs": {
                "text": negative_prompt,
                "clip": ["4", 1],
            },
            "class_type": "CLIPTextEncode",
            "_meta": {"title": "CLIP Text Encode (Negative)"},
        },
        "8": {
            "inputs": {
                "samples": ["3", 0],
                "vae": ["4", 2],
            },
            "class_type": "VAEDecode",
            "_meta": {"title": "VAE Decode"},
        },
        "9": {
            "inputs": {
                "filename_prefix": "ComfyUI",
                "images": ["8", 0],
            },
            "class_type": "SaveImage",
            "_meta": {"title": "Save Image"},
        },
        "10": {
            "inputs": {
                "image": input_image_base64 or "",
            },
            "class_type": "LoadImage",
            "_meta": {"title": "Load Image"},
        },
        "11": {
            "inputs": {
                "pixels": ["10", 0],
                "vae": ["4", 2],
            },
            "class_type": "VAEEncode",
            "_meta": {"title": "VAE Encode"},
        },
    }

    return workflow


# ---------------------------------------------------------------------------
# Prompt submission and result polling
# ---------------------------------------------------------------------------

def submit_workflow(
    *,
    url: str,
    workflow: dict[str, Any],
    client_id: str = "",
    timeout_seconds: float = 30.0,
) -> dict[str, Any]:
    """Submit a workflow to ComfyUI and return the prompt_id.

    Returns:
        {"success": bool, "prompt_id": str, "error": str | None}
    """
    payload = {
        "prompt": workflow,
        "client_id": client_id,
    }
    try:
        data = json.dumps(payload).encode("utf-8")
        req = urllib.request.Request(
            f"{url.rstrip('/')}/prompt",
            data=data,
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with urllib.request.urlopen(req, timeout=timeout_seconds) as resp:
            result = json.loads(resp.read().decode("utf-8"))
        return {
            "success": True,
            "prompt_id": result.get("prompt_id", ""),
            "error": None,
        }
    except Exception as exc:
        return {
            "success": False,
            "prompt_id": "",
            "error": str(exc),
        }


def wait_for_completion(
    *,
    url: str,
    prompt_id: str,
    poll_interval: float = 1.0,
    max_wait_seconds: float = 300.0,
) -> dict[str, Any]:
    """Poll ComfyUI history endpoint until the prompt completes.

    Returns:
        {
            "success": bool,
            "completed": bool,
            "outputs": dict,  # node_id -> output data
            "error": str | None,
        }
    """
    elapsed = 0.0
    while elapsed < max_wait_seconds:
        try:
            req = urllib.request.Request(
                f"{url.rstrip('/')}/history/{prompt_id}",
                method="GET",
            )
            with urllib.request.urlopen(req, timeout=10.0) as resp:
                history = json.loads(resp.read().decode("utf-8"))
        except urllib.error.HTTPError:
            # Prompt not yet in history, keep polling
            time.sleep(poll_interval)
            elapsed += poll_interval
            continue
        except Exception as exc:
            return {
                "success": False,
                "completed": False,
                "outputs": {},
                "error": str(exc),
            }

        if prompt_id in history:
            outputs = history[prompt_id].get("outputs", {})
            return {
                "success": True,
                "completed": True,
                "outputs": outputs,
                "error": None,
            }

        time.sleep(poll_interval)
        elapsed += poll_interval

    return {
        "success": False,
        "completed": False,
        "outputs": {},
        "error": f"Timed out after {max_wait_seconds}s",
    }


def comfyui_run(
    *,
    url: str = "http://127.0.0.1:8188",
    prompt: str,
    negative_prompt: str = "",
    checkpoint: str = "",
    seed: int = -1,
    steps: int = 20,
    cfg: float = 7.0,
    width: int = 512,
    height: int = 512,
    sampler_name: str = "euler",
    scheduler: str = "normal",
    batch_size: int = 1,
    timeout_seconds: float = 300.0,
) -> dict[str, Any]:
    """High-level function: build workflow, submit, poll, return results.

    Returns:
        {
            "success": bool,
            "_images_base64": list[str],  # for internal use
            "image_count": int,
            "has_image": bool,
            "info_preview": dict,
            "parameters": dict,
            "error": str | None,
        }
    """
    workflow = build_txt2img_workflow(
        prompt=prompt,
        negative_prompt=negative_prompt,
        checkpoint=checkpoint,
        seed=seed,
        steps=steps,
        cfg=cfg,
        width=width,
        height=height,
        sampler_name=sampler_name,
        scheduler=scheduler,
        batch_size=batch_size,
    )

    submit_result = submit_workflow(url=url, workflow=workflow)
    if not submit_result["success"]:
        return {
            "success": False,
            "image_count": 0,
            "has_image": False,
            "info_preview": {},
            "parameters": {
                "prompt": prompt,
                "negative_prompt": negative_prompt,
                "checkpoint": checkpoint,
                "seed": seed,
                "steps": steps,
                "cfg": cfg,
                "width": width,
                "height": height,
                "sampler_name": sampler_name,
                "scheduler": scheduler,
                "batch_size": batch_size,
            },
            "error": submit_result["error"],
            "_images_base64": [],
        }

    prompt_id = submit_result["prompt_id"]
    wait_result = wait_for_completion(
        url=url,
        prompt_id=prompt_id,
        max_wait_seconds=timeout_seconds,
    )

    if not wait_result["completed"]:
        return {
            "success": False,
            "image_count": 0,
            "has_image": False,
            "info_preview": {},
            "parameters": {
                "prompt": prompt,
                "negative_prompt": negative_prompt,
                "checkpoint": checkpoint,
                "seed": seed,
                "steps": steps,
                "cfg": cfg,
                "width": width,
                "height": height,
                "sampler_name": sampler_name,
                "scheduler": scheduler,
                "batch_size": batch_size,
            },
            "error": wait_result.get("error", "Unknown error"),
            "_images_base64": [],
        }

    # Extract images from outputs
    images: list[str] = []
    outputs = wait_result["outputs"]
    for node_id, node_output in outputs.items():
        image_list = node_output.get("images", [])
        for img in image_list:
            filename = img.get("filename", "")
            subfolder = img.get("subfolder", "")
            img_type = img.get("type", "output")
            # Fetch image via /view endpoint
            try:
                img_req = urllib.request.Request(
                    f"{url.rstrip('/')}/view?filename={filename}&subfolder={subfolder}&type={img_type}",
                    method="GET",
                )
                with urllib.request.urlopen(img_req, timeout=30.0) as img_resp:
                    import base64

                    img_data = img_resp.read()
                    images.append(base64.b64encode(img_data).decode("utf-8"))
            except Exception:
                # If we can't fetch the image, include the filename for reference
                images.append(f"[unable to fetch: {filename}]")

    return {
        "success": True,
        "image_count": len(images),
        "has_image": len(images) > 0,
        "info_preview": {
            "seed": seed,
            "steps": steps,
            "cfg": cfg,
            "width": width,
            "height": height,
            "sampler_name": sampler_name,
            "scheduler": scheduler,
        },
        "parameters": {
            "prompt": prompt,
            "negative_prompt": negative_prompt,
            "checkpoint": checkpoint,
            "seed": seed,
            "steps": steps,
            "cfg": cfg,
            "width": width,
            "height": height,
            "sampler_name": sampler_name,
            "scheduler": scheduler,
            "batch_size": batch_size,
        },
        "error": None,
        "_images_base64": images,
    }


def run(**kwargs: Any) -> dict[str, Any]:
    """Wrapper entry point for sequence protocol runtime."""
    url = kwargs.get("url", "http://127.0.0.1:8188")
    if not url and isinstance(kwargs.get("detect_backend"), dict):
        url = kwargs["detect_backend"].get("url", "http://127.0.0.1:8188")
    return comfyui_run(
        url=url,
        prompt=kwargs.get("prompt", "1girl"),
        negative_prompt=kwargs.get("negative_prompt", ""),
        checkpoint=kwargs.get("checkpoint", ""),
        seed=kwargs.get("seed", -1),
        steps=kwargs.get("steps", 20),
        cfg=kwargs.get("cfg", 7.0),
        width=kwargs.get("width", 512),
        height=kwargs.get("height", 512),
        sampler_name=kwargs.get("sampler_name", "euler"),
        scheduler=kwargs.get("scheduler", "normal"),
        batch_size=kwargs.get("batch_size", 1),
        timeout_seconds=kwargs.get("timeout_seconds", 300.0),
    )