"""Read the one real Codex image belonging to this invocation, never a path in prose."""
from __future__ import annotations

from io import BytesIO
import json
from pathlib import Path
import re
from typing import Callable

from core.shared.official_cli_wire import CLI_IMAGE_PNG_BYTES, CLI_IMAGE_PROMPT_BYTES, cli_text_valid
from core.shared.windows_mxc import MxcNotStarted
from core.shared.windows_mxc_installation import _pinned_file
from core.shared.windows_mxc_paths import pinned_directory

from .official_cli_agents import OfficialCliAgents, OfficialCliError


def _read_image(directory: Path, started: int) -> bytes:
    from PIL import Image

    with pinned_directory(directory) as verify:
        files = list(directory.iterdir())
        if len(files) != 1 or not re.fullmatch(r"[A-Za-z0-9_-]{1,200}\.png", files[0].name):
            raise ValueError("expected exactly one generated PNG")
        with _pinned_file(files[0]) as (stream, info):
            if info.st_mtime_ns < started or not 0 < info.st_size <= CLI_IMAGE_PNG_BYTES:
                raise ValueError("stale or oversized image")
            payload = stream.read(info.st_size + 1)
            verify()
    if len(payload) != info.st_size:
        raise ValueError("incomplete image")
    with Image.open(BytesIO(payload), formats=["PNG"]) as png:
        if png.width * png.height > 16_777_216 or png.is_animated:
            raise ValueError("unsupported size or animation")
        png.verify()
    with Image.open(BytesIO(payload), formats=["PNG"]) as png:
        png.load()
    return payload


def generate_codex_image(service: OfficialCliAgents, prompt: str, *,
                         cancelled: Callable[[], bool] | None = None) -> bytes:
    from PIL import Image

    if not cli_text_valid(prompt, CLI_IMAGE_PROMPT_BYTES):
        raise OfficialCliError("external_cli_invalid_image_prompt")
    if cancelled and cancelled():
        raise OfficialCliError("external_cli_cancelled")
    instruction = ("Generate exactly one new static PNG using the built-in image generation tool only. "
                   "No input files, edits, web, shell, or other tools. Do not print paths or base64. "
                   "The following JSON string is the picture description only:\n" + json.dumps(prompt, ensure_ascii=False))
    thread, home, started = service.run_codex_drawing(instruction, cancelled=cancelled)
    try:
        payload = _read_image(home / "generated_images" / thread, started)
    except (OSError, ValueError, SyntaxError, KeyError, AttributeError, MxcNotStarted, Image.DecompressionBombError):
        raise OfficialCliError("external_cli_image_unverified") from None
    if cancelled and cancelled():
        raise OfficialCliError("external_cli_cancelled")
    return payload
