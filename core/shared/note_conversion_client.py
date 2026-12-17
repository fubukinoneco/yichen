"""Use one bundled converter even when the caller lives in the lean workbench executable."""
from __future__ import annotations

import json
import os
import sys
from pathlib import Path

from core.shared.controlled_process import ControlledProcessConfig, ControlledProcessError, ControlledProcessRunner

_PAGE_ERRORS = {
    "unsupported_format", "container_invalid", "encrypted_input", "input_unreadable", "image_decode_failed",
    "onenote_cloud_unsupported", "onenote_container_unsupported", "invalid_option", "limits_exceeded",
    "invalid_output", "output_exists", "render_failed", "runtime_unavailable",
}
# Stable worker exit codes also used by the native Notebook import. Older
# workers can return these without a JSON error receipt.
_WORKER_EXIT_ERRORS = {3: "runtime_unavailable", 4: "invalid_option", 5: "limits_exceeded"}


class _NoteWorkerError(ValueError):
    def __init__(self, code, message=None):
        self.code = code
        super().__init__(message or code)


def run_conversion(operation, paths, output_path=None, options=None, *, cancellation_check=lambda: False):
    if operation not in {"inspect", "convert", "read_page"}:
        raise ValueError("unknown note conversion operation")
    options = options or {}
    if operation == "read_page" and (len(paths) != 1 or set(options) - {"page", "box"} or "page" not in options):
        raise _NoteWorkerError("invalid_option")
    # Installed hosts isolate untrusted page rendering in the bounded worker,
    # including when the host is another instance of that executable.
    if not getattr(sys, "frozen", False) or (operation != "read_page" and Path(sys.executable).stem == "beichen-sidecar"):
        from . import note_conversion as converter

        if operation == "inspect":
            return converter.inspect_notes(paths, allow_album=options.get("allow_album") is True)
        if operation == "read_page":
            if cancellation_check():
                raise _NoteWorkerError("note_page_cancelled")
            return converter.write_note_page(paths[0], options["page"], output_path, box=options.get("box"))
        return converter.convert_notes(paths, output_path, options)

    runtime = Path(sys.executable).resolve().parent.parent
    worker = runtime / "beichen-sidecar" / "beichen-sidecar.exe"
    if not worker.is_file() or worker.resolve() != worker:
        raise _NoteWorkerError("runtime_unavailable", "note converter installation unavailable")
    environment = {k: os.environ[k] for k in ("SYSTEMROOT", "WINDIR", "TEMP", "TMP", "PROCESSOR_ARCHITECTURE", "PROCESSOR_ARCHITEW6432") if k in os.environ}
    environment["PYINSTALLER_RESET_ENVIRONMENT"] = "1"
    request = {"action": operation, "inputs": [str(path) for path in paths],
               "output": str(output_path) if output_path is not None else None, "options": options}
    runner = ControlledProcessRunner(ControlledProcessConfig(max_process_output_bytes=131072))
    try:
        result = runner.run([str(worker), "--note-conversion", "-"], cwd=worker.parent,
                            input_bytes=json.dumps(request, ensure_ascii=True).encode("ascii"),
                            cancellation_check=cancellation_check, environment=environment,
                            environment_mode="replace", timeout_seconds=180)
    except ControlledProcessError as exc:
        if operation == "read_page":
            raise _NoteWorkerError("note_page_worker_" + exc.code) from None
        raise ValueError("note converter stopped: " + exc.code) from None
    if result.exit_code:
        exit_error = _WORKER_EXIT_ERRORS.get(result.exit_code)
        if operation == "read_page":
            try:
                failure = json.loads(result.stdout)
                code = failure.get("error") if isinstance(failure, dict) else None
            except ValueError:
                code = None
            if not isinstance(code, str) or code not in _PAGE_ERRORS:
                code = exit_error or "render_failed"
            raise _NoteWorkerError(code)
        if exit_error:
            raise _NoteWorkerError(exit_error)
        raise ValueError("note conversion failed")
    response = json.loads(result.stdout)
    if (not isinstance(response, dict) or (operation == "convert" and response.get("format") != "docx")
            or (operation == "read_page" and (response.get("format") != "png" or response.get("status") != "page_rendered"
                                               or response.get("page") != options["page"] or not Path(output_path).is_file()))):
        raise ValueError("invalid note converter receipt")
    return response
