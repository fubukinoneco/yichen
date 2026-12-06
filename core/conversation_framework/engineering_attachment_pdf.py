"""Local text-layer extraction for an exact, already authorized attachment."""

import hashlib
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory

from core.shared.controlled_process import ControlledProcessConfig, ControlledProcessError, ControlledProcessRunner
from core.yichen_llm_workbench.material_worker import DOCUMENT_PDF_MAX_INPUT_BYTES, MAX_PAGES, PROTOCOL
from core.yichen_llm_workbench.v2.agent_runtime.context_media import _worker
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveError
from core.yichen_llm_workbench.v2.store.store import _PinnedDirectoryAuthority, _write_pinned_regular_file

from .engineering_tools import EngineeringUnavailable
from .storage import STORAGE_FAILURES


_MAX_TEXT_BYTES = 512 * 1024


def extract_attachment_pdf(data: bytes, *, owner_root: Path, is_cancelled) -> tuple[bytes, int]:
    if len(data) > DOCUMENT_PDF_MAX_INPUT_BYTES:
        raise EngineeringUnavailable("engineering_attachment_pdf_too_large")
    if not data.startswith(b"%PDF-"):
        raise EngineeringUnavailable("engineering_attachment_pdf_unreadable")
    try:
        command, environment = _worker()
        cwd = Path(sys.executable).parent if getattr(sys, "frozen", False) else Path(__file__).resolve().parents[2]
        runner = ControlledProcessRunner(ControlledProcessConfig(max_process_output_bytes=6 * _MAX_TEXT_BYTES + 8192))
        # The worker resolves its input by path. Give it only the captured bytes,
        # never the original path (which a borrower could replace during parsing).
        with _PinnedDirectoryAuthority((owner_root,), create=False):
            with TemporaryDirectory(prefix=".pdf-read-", dir=owner_root) as directory:
                path = Path(directory) / "attachment.pdf"
                _write_pinned_regular_file(path, data, create_only=True)
                request = {"protocol": PROTOCOL, "operation": "extract", "input_path": str(path),
                           "max_input_bytes": len(data), "max_output_bytes": _MAX_TEXT_BYTES}
                result = runner.run(command, cwd=cwd, timeout_seconds=8.0, cancellation_check=is_cancelled,
                                    environment=environment, environment_mode="replace",
                                    input_bytes=json.dumps(request, ensure_ascii=True).encode("ascii"))
        response = json.loads(result.stdout)
        if (result.exit_code != 0 or not isinstance(response, dict) or response.get("ok") is not True
                or response.get("byte_length") != len(data) or response.get("sha256") != hashlib.sha256(data).hexdigest()
                or type(pages := response.get("pages")) is not int or not 1 <= pages <= MAX_PAGES
                or type(text := response.get("text")) is not str):
            raise ValueError("invalid attachment PDF result")
        text_bytes = text.encode("utf-8")
    except (ControlledProcessError, InteractiveError, *STORAGE_FAILURES, ValueError) as error:
        if is_cancelled():
            raise EngineeringUnavailable("engineering_cancelled") from error
        raise EngineeringUnavailable("engineering_attachment_pdf_unreadable") from error
    if response.get("route") == "ocr_image" or not text.strip():
        raise EngineeringUnavailable("engineering_attachment_pdf_no_text")
    if response.get("route") != "extract_document" or len(text_bytes) > _MAX_TEXT_BYTES:
        raise EngineeringUnavailable("engineering_attachment_pdf_unreadable")
    return text_bytes, pages
