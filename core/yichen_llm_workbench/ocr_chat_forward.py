"""Shared managed-image bridge for the OCR ordinary-chat mode."""

from __future__ import annotations

import hashlib
import os
from pathlib import Path
import threading
import time
from typing import Callable

from .assets import WorkbenchAssetManager
from .contracts import JobRequest


OcrChatExecutor = Callable[[JobRequest, int, threading.Event], str]


def execute_ocr_chat_forward(
    payload: dict[str, object],
    cancellation: threading.Event,
    *,
    data_root: str | Path,
    asset_manager: WorkbenchAssetManager,
    chat_executor: OcrChatExecutor,
) -> dict[str, object]:
    """Transcribe one OCR-managed image through an ordinary vision CHAT call."""

    resolved_data_root = Path(data_root).resolve()
    source_path = Path(str(payload.get("input_path") or ""))
    expected_root = (resolved_data_root / "ocr_state" / "inputs").resolve(
        strict=True
    )
    try:
        source_path.relative_to(expected_root)
        if source_path.is_symlink():
            raise OSError("OCR managed input cannot be a symlink")
        source_path = source_path.resolve(strict=True)
        if not source_path.is_relative_to(expected_root):
            raise OSError("OCR managed input escaped its staging root")
        source = source_path.read_bytes()
    except (OSError, ValueError) as error:
        raise RuntimeError("llm.workbench.ocr.managed_input_invalid") from error
    source_sha256 = str(payload.get("source_sha256") or "")
    source_size_bytes = int(payload.get("source_size_bytes") or 0)
    if (
        not source
        or len(source) != source_size_bytes
        or hashlib.sha256(source).hexdigest() != source_sha256
    ):
        raise RuntimeError("llm.workbench.ocr.source_changed")

    try:
        from PIL import Image

        with Image.open(source_path) as image:
            width, height = int(image.width), int(image.height)
            mime_type = str(Image.MIME.get(image.format or "") or "")
    except Exception as error:
        raise RuntimeError("llm.workbench.ocr.input_invalid") from error
    if width < 1 or height < 1 or not mime_type.startswith("image/"):
        raise RuntimeError("llm.workbench.ocr.input_invalid")

    task_id = str(payload.get("task_id") or "")
    request_id = str(payload.get("request_id") or "")
    route = payload.get("route")
    if not isinstance(route, dict):
        raise RuntimeError("llm.workbench.ocr.chat_route_unavailable")
    timeout_ms = int(payload.get("timeout_ms") or 0)
    if timeout_ms < 1:
        raise RuntimeError("llm.workbench.ocr.task_state_invalid")

    asset_id = "ocr-image"
    handle_id = task_id
    suffix = source_path.suffix if source_path.suffix.isascii() else ".img"
    staged_path = asset_manager.input_root / f"{handle_id}{suffix[:10]}"
    temporary_path = staged_path.with_name(
        f".{staged_path.name}.{os.getpid()}.{threading.get_ident()}.tmp"
    )
    submitted_at = time.monotonic()
    try:
        with temporary_path.open("wb") as stream:
            stream.write(source)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary_path, staged_path)

        expires_at_unix_ms = int(time.time() * 1_000) + timeout_ms + 60_000
        display_name = source_path.name[:256] or "ocr-image"
        binding = {
            "asset_id": asset_id,
            "handle": {
                "handle_id": handle_id,
                "kind": "image",
                "mime_type": mime_type,
                "display_name": display_name,
                "size_bytes": source_size_bytes,
                "sha256": source_sha256,
                "expires_at_unix_ms": expires_at_unix_ms,
            },
        }
        resolved = {
            "asset_id": asset_id,
            "handle_id": handle_id,
            "kind": "image",
            "mime_type": mime_type,
            "display_name": display_name,
            "size_bytes": source_size_bytes,
            "sha256": source_sha256,
            "sandbox_path": str(staged_path),
        }
        prompt = (
            "You are the OCR module's text extraction route. Transcribe all "
            "visible text in reading order. Preserve paragraph breaks and do "
            "not describe, summarize, translate, or answer the document."
        )
        continuation_hint = payload.get("continuation_hint")
        if isinstance(continuation_hint, str) and continuation_hint:
            prompt += (
                " The previous page ends with this text; use it only to keep "
                f"the transcription continuous: {continuation_hint}"
            )
        job_id = f"ocr-forward-{task_id}"
        request = JobRequest.model_validate(
            {
                "job_id": job_id,
                "step_id": "extract",
                "channel_id": route.get("channel_id"),
                "model_id": route.get("model_id"),
                "definition_fingerprint": route.get("definition_fingerprint"),
                "operation": "chat",
                "required_capabilities": ["vision_input"],
                "input": {
                    "messages": [
                        {
                            "role": "user",
                            "content": [
                                {"type": "text", "text": prompt},
                                {"type": "asset_ref", "asset_id": asset_id},
                            ],
                        }
                    ],
                    "asset_bindings": [binding],
                    "_resolved_asset_bindings": [resolved],
                },
                # This is an internal Workbench request.  The public request
                # validator rejects tool-control keys, while these explicit
                # nulls clear native defaults before the ordinary CHAT reaches
                # a provider.  Token limits remain intentionally absent.
                "parameters": {},
            },
            context={"allow_resolved_assets": True},
        )
        request = request.model_copy(
            update={
                "parameters": {
                    "response_format": None,
                    "tools": None,
                    "tool_choice": None,
                }
            }
        )
        text = chat_executor(request, timeout_ms, cancellation)
        if not isinstance(text, str) or not text.strip():
            raise RuntimeError("llm.workbench.ocr.chat_response_invalid")

        polygon = [
            {"x": 0, "y": 0},
            {"x": width, "y": 0},
            {"x": width, "y": height},
            {"x": 0, "y": height},
        ]
        result_payload: dict[str, object] = {
            "request_id": request_id,
            "source_sha256": source_sha256,
            "model_id": str(route.get("model_id") or ""),
            "execution_kind": "chat_forward",
            "engine_version": "workbench-chat-forward.v1",
            "model_revision": str(route.get("definition_fingerprint") or ""),
            "model_digest_sha256": None,
            "dependency_digest_sha256": None,
            "pages": [
                {
                    "page_index": 0,
                    "width": width,
                    "height": height,
                    "source_sha256": source_sha256,
                    "text": text,
                    "regions": (
                        [
                            {
                                "region_id": "region-0",
                                "order": 0,
                                "polygon": polygon,
                                "text": text,
                                "confidence": None,
                            }
                        ]
                        if text
                        else []
                    ),
                    "warnings": ["llm.workbench.ocr.chat_forward"],
                }
            ],
            "wall_time_ms": max(1, int((time.monotonic() - submitted_at) * 1_000)),
            "peak_rss_bytes": None,
        }
        return result_payload
    finally:
        temporary_path.unlink(missing_ok=True)
        staged_path.unlink(missing_ok=True)


def execute_legacy_runtime_chat(
    runtime: object,
    request: JobRequest,
    timeout_ms: int,
    cancellation: threading.Event,
) -> str:
    """Run the shared OCR request through an unclaimed legacy runtime."""

    runtime.submit(request)
    submitted_at = time.monotonic()
    while True:
        if cancellation.is_set():
            runtime.cancel(request.job_id, request.step_id)
            raise RuntimeError("llm.workbench.ocr.cancelled")
        result = runtime.poll(request.job_id, request.step_id)
        state = result.get("state")
        if state == "succeeded":
            output = result.get("output")
            data = output.get("data") if isinstance(output, dict) else None
            text = data.get("text") if isinstance(data, dict) else None
            if not isinstance(text, str):
                raise RuntimeError("llm.workbench.ocr.chat_response_invalid")
            return text
        if state == "failed":
            error = result.get("error")
            code = error.get("code") if isinstance(error, dict) else None
            raise RuntimeError(str(code or "llm.workbench.ocr.chat_forward_failed"))
        if state == "cancelled":
            raise RuntimeError("llm.workbench.ocr.cancelled")
        if (time.monotonic() - submitted_at) * 1_000 > timeout_ms:
            runtime.cancel(request.job_id, request.step_id)
            raise RuntimeError("llm.workbench.ocr.chat_forward_timed_out")
        cancellation.wait(0.05)


__all__ = ["execute_legacy_runtime_chat", "execute_ocr_chat_forward"]
