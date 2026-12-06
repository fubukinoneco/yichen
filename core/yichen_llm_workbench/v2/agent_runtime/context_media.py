"""Bounded PDF expansion evidence for already materialized interactive copies."""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass
import json
import os
from pathlib import Path
import re
import sys
from time import monotonic

from core.shared.controlled_process import ControlledProcessConfig, ControlledProcessError, ControlledProcessRunner

from ...material_worker import (
    CONTEXT_PDF_MAX_INPUT_BYTES, CONTEXT_PDF_MAX_PAGES, CONTEXT_PDF_MAX_TEXT_BYTES, PROTOCOL,
)
from ..provider_media import MaterializedProviderInputs
from .contracts import InteractiveError


_ASSET_ID = re.compile(r"v2a-[a-f0-9]{48}\Z")
_FROZEN_FILE = re.compile(r"[a-f0-9]{64}\.asset\Z")
_SHA = re.compile(r"[a-f0-9]{64}\Z")
_TIMEOUT_SECONDS = 8.0
_OUTPUT_LIMIT = 8192


@dataclass(frozen=True, slots=True)
class PdfContextCost:
    sha256: str
    pages: int
    text_bytes: int


def has_context_pdf(inputs: MaterializedProviderInputs) -> bool:
    return any(binding.get("mime_type") == "application/pdf" for binding in inputs.resolved_asset_bindings)


def _worker() -> tuple[list[str], dict[str, str]]:
    environment = {"PYTHONUTF8": "1", "PYTHONDONTWRITEBYTECODE": "1"}
    for name in ("SYSTEMROOT", "WINDIR", "PATH", "TEMP", "TMP", "TMPDIR", "LD_LIBRARY_PATH"):
        if value := os.environ.get(name):
            environment[name] = value
    # The existing sidecar bootstrap prepends this exact bundled runtime. Do
    # not take an OCR runtime, executable, or Python path from the attachment.
    python_runtime = next((Path(path) for path in sys.path if path and Path(path).name == "python-runtime"
                           and (Path(path) / "pypdfium2").is_dir()), None)
    if getattr(sys, "frozen", False):
        if python_runtime is None:
            raise InteractiveError("llm.interactive.context_media_unverified")
        environment["PYINSTALLER_RESET_ENVIRONMENT"] = "1"
        return [sys.executable, "--material-worker", "--ocr-runtime-root", str(python_runtime.parent)], environment
    if python_runtime is not None:
        environment["PYTHONPATH"] = str(python_runtime)
    return [sys.executable, "-m", "core.yichen_llm_workbench.material_worker"], environment


def probe_context_media(inputs: MaterializedProviderInputs, *, cancellation_check=lambda: False,
                        input_root: Path | None = None) -> dict[str, PdfContextCost]:
    """Call once in the existing worker lane; no file or provider authority is returned."""
    if type(inputs) is not MaterializedProviderInputs:
        raise InteractiveError("llm.interactive.context_media_unverified")
    if not has_context_pdf(inputs):
        return {}
    started = monotonic()
    command, environment = _worker()
    cwd = Path(sys.executable).parent if getattr(sys, "frozen", False) else Path(__file__).resolve().parents[4]
    runner = ControlledProcessRunner(ControlledProcessConfig(max_process_output_bytes=_OUTPUT_LIMIT))
    public = {binding["asset_id"]: binding["handle"] for binding in inputs.asset_bindings}
    costs = {}
    try:
        root = None if input_root is None else input_root.resolve(strict=True)
        for binding in inputs.resolved_asset_bindings:
            if binding.get("mime_type") != "application/pdf":
                continue
            asset_id, size, sha = binding["asset_id"], binding["size_bytes"], binding["sha256"]
            path = Path(binding["sandbox_path"])
            handle = public.get(asset_id)
            if (type(asset_id) is not str or not _ASSET_ID.fullmatch(asset_id) or asset_id not in inputs.asset_ids
                    or asset_id in costs or not isinstance(handle, Mapping) or handle.get("mime_type") != "application/pdf"
                    or handle.get("sha256") != sha or handle.get("size_bytes") != size
                    or handle.get("handle_id") != binding.get("handle_id")
                    or not path.is_absolute() or not _FROZEN_FILE.fullmatch(path.name)
                    or not _SHA.fullmatch(path.parent.name) or path.parent.parent.name != "inputs"
                    or (root is not None and path.parent.parent.resolve(strict=True) != root)
                    or any(candidate.is_symlink() or getattr(candidate, "is_junction", lambda: False)()
                           for candidate in (path, path.parent, path.parent.parent))
                    or type(sha) is not str or not _SHA.fullmatch(sha)
                    or type(size) is not int or not 0 < size <= CONTEXT_PDF_MAX_INPUT_BYTES):
                raise ValueError("not a frozen PDF input")
            remaining = _TIMEOUT_SECONDS - (monotonic() - started)
            if remaining <= 0 or cancellation_check():
                raise ValueError("PDF probe deadline")
            request = {"protocol": PROTOCOL, "operation": "context_probe_pdf", "input_path": str(path),
                       "size_bytes": size, "sha256": sha}
            result = runner.run(command, cwd=cwd, timeout_seconds=remaining, cancellation_check=cancellation_check,
                                environment=environment, environment_mode="replace",
                                input_bytes=json.dumps(request, ensure_ascii=True).encode("ascii"))
            response = json.loads(result.stdout)
            if (result.exit_code != 0 or type(response) is not dict or response.keys() != {"ok", "sha256", "pages", "text_bytes"}
                    or response["ok"] is not True or response["sha256"] != sha
                    or type(response["pages"]) is not int or not 1 <= response["pages"] <= CONTEXT_PDF_MAX_PAGES
                    or type(response["text_bytes"]) is not int or not 0 <= response["text_bytes"] <= CONTEXT_PDF_MAX_TEXT_BYTES):
                raise ValueError("PDF probe evidence unavailable")
            costs[asset_id] = PdfContextCost(sha, response["pages"], response["text_bytes"])
    except (ControlledProcessError, AttributeError, OSError, KeyError, TypeError, ValueError):
        raise InteractiveError("llm.interactive.context_media_unverified") from None
    return costs
