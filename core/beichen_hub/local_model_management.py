"""Local model-setting projections and bounded managed reference imports."""
from __future__ import annotations

import base64
import binascii
import hashlib
import io
import ipaddress
import os
from pathlib import Path, PureWindowsPath
import re
import stat
import subprocess
import sys
import tempfile
from typing import Any, Mapping
from uuid import uuid4
import wave

from core.llm_core.local_deploy.sovits_contract import (
    SovitsPackageError, SovitsPaths, contained_file, selected_package,
)


VITS_MODEL_ID = "vits_aishell3_zh_int8"
VITS_SPEAKER_COUNT = 174
MAX_REFERENCE_BYTES = 8 * 1024 * 1024
_VOICE_ID = re.compile(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,127}")


class LocalModelManagementError(ValueError):
    def __init__(self, code: str, message: str, *, forbidden: bool = False) -> None:
        super().__init__(message)
        self.code = code
        self.forbidden = forbidden


def require_local_desktop(host: str, peer: str, headers: Mapping[str, str]) -> None:
    try:
        local = ipaddress.ip_address(host).is_loopback and ipaddress.ip_address(peer).is_loopback
    except ValueError:
        local = False
    if not local or headers.get("Forwarded") or headers.get("X-Forwarded-For"):
        raise LocalModelManagementError(
            "model.local_desktop_required", "Model files can only be managed from the local desktop.",
            forbidden=True,
        )


def windows_shell_directory(path: str) -> str:
    if not isinstance(path, str) or not path or any(ord(character) < 32 for character in path):
        raise LocalModelManagementError("model.directory_path_invalid", "The model directory is invalid.")
    if path.lower().startswith("\\\\?\\unc\\"):
        path = "\\\\" + path[8:]
    elif path.startswith("\\\\?\\"):
        path = path[4:]
    if path.startswith(("\\\\.\\", "\\??\\", "\\\\?\\")) or not PureWindowsPath(path).is_absolute():
        raise LocalModelManagementError("model.directory_path_invalid", "The model directory is invalid.")
    return path


def open_sovits_model_directory(paths: SovitsPaths) -> dict[str, bool]:
    try:
        directory = paths.data_directory("models", create=True)
        if sys.platform == "win32":
            os.startfile(windows_shell_directory(str(directory)))
        elif sys.platform == "darwin":
            subprocess.Popen(["open", str(directory)])
        else:
            subprocess.Popen(["xdg-open", str(directory)])
    except LocalModelManagementError:
        raise
    except (OSError, ValueError) as error:
        raise LocalModelManagementError(
            "model.directory_open_failed", "The model directory could not be opened. Try again from the local desktop.",
        ) from error
    return {"opened": True}


def is_vits_channel(channel: Mapping[str, Any]) -> bool:
    models = channel.get("models") or []
    return (channel.get("provider_id") == "local"
            and channel.get("adapter") in {"local_speech", "local_placeholder"}
            and channel.get("channel_role") == "tts"
            and len(models) == 1 and models[0].get("model_id") == VITS_MODEL_ID
            and "text_to_speech" in models[0].get("operations", []))


def vits_speaker_page(channel: Mapping[str, Any], *, page: int, page_size: int) -> dict[str, Any]:
    if not is_vits_channel(channel):
        raise LocalModelManagementError("model.voice_catalog_unavailable", "This channel has no built-in VITS voice catalog.")
    if (isinstance(page, bool) or isinstance(page_size, bool) or not isinstance(page, int)
            or not isinstance(page_size, int) or page < 1 or not 1 <= page_size <= 50):
        raise LocalModelManagementError("model.voice_page_invalid", "The voice page is invalid.")
    total_pages = (VITS_SPEAKER_COUNT + page_size - 1) // page_size
    page = min(page, total_pages)
    start = (page - 1) * page_size
    return {
        "channel_id": channel["channel_id"], "model_id": VITS_MODEL_ID,
        "page": page, "page_size": page_size, "total": VITS_SPEAKER_COUNT,
        "categories": [],
        "voices": [{"voice_id": f"speaker-{index}", "speaker_id": index}
                   for index in range(start, min(start + page_size, VITS_SPEAKER_COUNT))],
    }


def _is_link(path: Path) -> bool:
    info = path.lstat()
    return path.is_symlink() or bool(getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT)


def _selected_package(paths: SovitsPaths, voice_id: str) -> Path:
    try:
        directory, _ = selected_package(paths, voice_id)
        return directory
    except SovitsPackageError as error:
        code = "model.voice_duplicate" if error.code == "SOVITS-VOICE-DUPLICATE" else "model.voice_package_missing"
        raise LocalModelManagementError(code, "Select one installed native weight pair before importing a reference.") from error


def _reference_bytes(payload: Mapping[str, Any]) -> bytes:
    if set(payload) != {"voice_id", "file_name", "content_base64"}:
        raise LocalModelManagementError("model.reference_request_invalid", "Choose a PCM WAV file for the selected voice package.")
    name, encoded = payload["file_name"], payload["content_base64"]
    if (not isinstance(name, str) or not name or len(name) > 256
            or "/" in name or "\\" in name or ":" in name
            or any(ord(character) < 32 for character in name) or not name.lower().endswith(".wav")):
        raise LocalModelManagementError("model.reference_format_invalid", "Only an uncompressed PCM WAV file is supported.")
    if not isinstance(encoded, str) or not encoded or len(encoded) > 4 * ((MAX_REFERENCE_BYTES + 2) // 3):
        raise LocalModelManagementError("model.reference_size_invalid", "The reference must be a PCM WAV file no larger than 8 MiB.")
    try:
        content = base64.b64decode(encoded, validate=True)
    except (ValueError, binascii.Error) as error:
        raise LocalModelManagementError("model.reference_content_invalid", "The selected reference could not be read. Choose the file again.") from error
    if not content or len(content) > MAX_REFERENCE_BYTES:
        raise LocalModelManagementError("model.reference_size_invalid", "The reference must be a PCM WAV file no larger than 8 MiB.")
    try:
        with wave.open(io.BytesIO(content), "rb") as source:
            channels, width, rate, frames = (source.getnchannels(), source.getsampwidth(),
                                            source.getframerate(), source.getnframes())
            if (source.getcomptype() != "NONE" or not 1 <= channels <= 2 or width not in {1, 2, 4}
                    or not 8000 <= rate <= 96000 or frames <= 0):
                raise ValueError("invalid PCM WAV")
            if len(source.readframes(frames)) != frames * channels * width:
                raise ValueError("truncated PCM WAV")
    except (EOFError, ValueError, wave.Error) as error:
        raise LocalModelManagementError("model.reference_format_invalid", "Choose a complete mono/stereo PCM WAV file (8, 16, or 32-bit).") from error
    return content


def import_sovits_reference(paths: SovitsPaths, payload: Mapping[str, Any]) -> dict[str, Any]:
    content = _reference_bytes(payload)
    voice_id = payload["voice_id"]
    if not isinstance(voice_id, str) or not _VOICE_ID.fullmatch(voice_id):
        raise LocalModelManagementError("model.voice_id_invalid", "Select a valid voice package.")
    try:
        _selected_package(paths, voice_id)
        references = paths.reference_root(voice_id, create=True)
        if _is_link(references) or not references.is_dir():
            raise LocalModelManagementError("model.reference_directory_invalid", "The managed reference directory is invalid.")
        references = references.resolve(strict=True)
        target = references / f"reference-{uuid4().hex}.wav"
        temporary = None
        try:
            with tempfile.NamedTemporaryFile(dir=references, prefix=".reference-", suffix=".tmp", delete=False) as stream:
                temporary = Path(stream.name)
                stream.write(content)
                stream.flush()
                os.fsync(stream.fileno())
            # Both operations publish a complete file and refuse an existing target.
            if os.name == "nt":
                os.rename(temporary, target)
            else:
                os.link(temporary, target)
                temporary.unlink()
            temporary = None
        finally:
            if temporary is not None:
                temporary.unlink(missing_ok=True)
        relative = "references/" + target.name
        contained_file(references, target.name)
    except LocalModelManagementError:
        raise
    except (OSError, ValueError) as error:
        raise LocalModelManagementError("model.reference_save_failed", "The reference was not saved. Check the managed voice package and try again.") from error
    return {"voice_id": voice_id, "audio": relative, "file_name": payload["file_name"],
            "size_bytes": len(content), "content_sha256": hashlib.sha256(content).hexdigest()}
