"""Materialize bounded QQ attachment exports without turning them into model input."""

from __future__ import annotations

import asyncio
import base64
from hashlib import sha256
import os
import re
import stat
import threading
import time
from collections.abc import Callable, Iterable
from dataclasses import dataclass
from pathlib import Path
from typing import Any
from urllib.parse import urlparse
from uuid import uuid4

from core.shared.chat_document_text import CHAT_TEXT_BYTES, conversation_filename_mime, decode_chat_document, small_chat_document

from ..bounded_call import BlockingCallBusy, BoundedBlockingCall
from ..capabilities.engineering.directory_access import validate_path_spelling
from ..errors import HubRuntimeError
from ..multimedia_toolkit.runtime import MediaToolError
from ..multimedia_toolkit.sources import _validate_static_public_url, download_public


MAX_QQ_ATTACHMENT_BYTES = 2 * 1024**3
MAX_QQ_INLINE_ATTACHMENT_BYTES = 64 * 1024**2
QQ_ATTACHMENT_REFERENCE_ONLY = "beichen_qq_attachment_reference_only"
QQ_CURRENT_CDN_IMAGE = "beichen_qq_current_cdn_image"
QQ_SMALL_DOCUMENT = "beichen_qq_current_document_sha256"
QQ_HISTORY_ORIGINAL = "beichen_qq_history_original"
_QQ_IMAGE_HOSTS = frozenset({"gchat.qpic.cn", "multimedia.nt.qq.com.cn"})
_QQ_GROUP_FILE_ID = re.compile(r"/[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}")
_CHUNK_BYTES = 64 * 1024


class NapCatAttachmentError(ValueError):
    def __init__(self, code: str, message: str, *, reference_url: str | None = None) -> None:
        super().__init__(message)
        self.code = code
        self.reference_url = reference_url


def attachment_size(data: dict[str, Any]) -> int | None:
    value = data.get("file_size", data.get("size_bytes"))
    if value is None or value == "":
        return None
    if isinstance(value, str) and len(value) <= 20 and value.isascii() and value.isdecimal():
        value = int(value)
    if type(value) is not int or not 0 <= value <= 2**63 - 1:
        raise NapCatAttachmentError("invalid_size", "Invalid QQ attachment size.")
    return value


def attachment_token(data: dict[str, Any]) -> str | None:
    file_id = data.get("file_id")
    # A QQ group file UUID may start with a slash. It is only an action ID,
    # never a path; the path in a successful action receipt is checked separately.
    if isinstance(file_id, str) and _QQ_GROUP_FILE_ID.fullmatch(file_id):
        return file_id
    for value in (data.get("file_id"), data.get("file")):
        if (
            isinstance(value, str) and 1 <= len(value) <= 512
            and value.isprintable() and value == value.strip()
            and not any(character in value for character in "/\\:*?<>|\"")
            and value not in {".", ".."}
        ):
            return value
    return None


def _filename(*names: Any) -> str | None:
    for name in names:
        if not isinstance(name, str) or "://" in name:
            continue
        name = name.replace("\\", "/").rsplit("/", 1)[-1].strip()[:256]
        if name and name.isprintable() and name not in {".", ".."} and ":" not in name:
            return name
    return None


def attachment_descriptor(data: dict[str, Any], *, kind: str) -> dict[str, Any]:
    filename = _filename(data.get("file_name"), data.get("name"), data.get("file"))
    try:
        size = attachment_size(data)
    except NapCatAttachmentError:
        size = None
    return {
        "file_id": attachment_token(data),
        "file_name": filename,
        "size_bytes": size,
        "mime_type": conversation_filename_mime(filename) if filename and kind == "file" else None,
    }


def is_public_attachment_url(value: Any) -> bool:
    if not isinstance(value, str) or not 1 <= len(value) <= 4096:
        return False
    try:
        _validate_static_public_url(value)
        return True
    except MediaToolError:
        return False


def _receipt_url(receipt: dict[str, Any]) -> str | None:
    return next((
        urlparse(value).geturl()
        for value in (receipt.get("url"), receipt.get("file"), receipt.get("file_path"))
        if is_public_attachment_url(value)
    ), None)


def is_reported_image_url(value: Any) -> bool:
    if not is_public_attachment_url(value):
        return False
    parsed = urlparse(value)
    return parsed.scheme == "https" and parsed.port in {None, 443} and parsed.hostname in _QQ_IMAGE_HOSTS


def _check_deadline(deadline: float, cancelled: Callable[[], bool]) -> None:
    if cancelled() or time.monotonic() >= deadline:
        raise NapCatAttachmentError("deadline", "QQ attachment transfer exceeded its time bound.")


def _check_size(size: int, maximum: int, expected: int | None) -> None:
    if size > maximum:
        raise NapCatAttachmentError("over_attachment_limit", "QQ attachment exceeds its size limit.")
    if expected is not None and size != expected:
        raise NapCatAttachmentError("size_mismatch", "QQ attachment size does not match the export.")


def _local_export(value: str, roots: Iterable[Path]) -> tuple[Path, os.stat_result]:
    try:
        path = validate_path_spelling(value)
    except HubRuntimeError as exc:
        raise NapCatAttachmentError("unsafe_source", "QQ attachment export is not a safe local path.") from exc
    root = next((root for root in roots if root in path.parents), None)
    if root is None:
        raise NapCatAttachmentError("unsafe_source", "QQ attachment export is outside allowed roots.")
    # Reject reparse points before resolve/open; Windows resolves junctions and
    # symlinks, including paths which might otherwise touch a network share.
    for component in (*reversed(path.parents), path):
        info = component.lstat()
        if stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            raise NapCatAttachmentError("unsafe_source", "QQ attachment export uses a symbolic link or junction.")
    resolved = path.resolve(strict=True)
    if root.resolve(strict=True) not in resolved.parents or not stat.S_ISREG(info.st_mode):
        raise NapCatAttachmentError("unsafe_source", "QQ attachment export is not a regular file in allowed roots.")
    return resolved, info


def _decode_chunks(value: str, maximum: int, *, allow_empty: bool) -> Iterable[bytes]:
    start = len("base64://") if value.startswith("base64://") else 0
    if value.startswith("data:"):
        marker = value.find(";base64,", 5, 128)
        if marker < 0:
            raise NapCatAttachmentError("invalid_inline", "QQ attachment data URL is not base64.")
        start = marker + len(";base64,")
    size = len(value) - start
    if size > ((maximum + 2) // 3) * 4:
        raise NapCatAttachmentError("over_attachment_limit", "QQ inline attachment exceeds its independent size limit.")
    if size % 4 or (size == 0 and not allow_empty):
        raise NapCatAttachmentError("invalid_inline", "QQ attachment base64 is invalid.")
    for offset in range(start, len(value), _CHUNK_BYTES):
        piece = value[offset:offset + _CHUNK_BYTES]
        if offset + len(piece) < len(value) and "=" in piece:
            raise NapCatAttachmentError("invalid_inline", "QQ attachment base64 is invalid.")
        try:
            yield base64.b64decode(piece, validate=True)
        except (ValueError, base64.binascii.Error) as exc:
            raise NapCatAttachmentError("invalid_inline", "QQ attachment base64 is invalid.") from exc


def _image_type(prefix: bytes) -> tuple[str, str]:
    signatures = (
        (prefix.startswith(b"\x89PNG\r\n\x1a\n"), "image/png", ".png"),
        (prefix.startswith(b"\xff\xd8\xff"), "image/jpeg", ".jpg"),
        (prefix.startswith(b"BM"), "image/bmp", ".bmp"),
        (prefix.startswith((b"II*\x00", b"MM\x00*")), "image/tiff", ".tiff"),
        (prefix.startswith((b"GIF87a", b"GIF89a")), "image/gif", ".gif"),
        (prefix.startswith(b"RIFF") and prefix[8:12] == b"WEBP", "image/webp", ".webp"),
    )
    for matched, mime_type, suffix in signatures:
        if matched:
            return mime_type, suffix
    raise NapCatAttachmentError("invalid_image", "QQ attachment has an unsupported image signature.")


@dataclass(frozen=True, slots=True)
class _StagedAttachment:
    data: dict[str, Any]
    staging: Path | None = None

    def discard(self) -> None:
        if self.staging is not None:
            self.staging.unlink(missing_ok=True)


class NapCatAttachmentExporter:
    def __init__(self, artifact_dir: Path | None) -> None:
        self._artifact_dir = artifact_dir
        self._worker = BoundedBlockingCall("onebot-attachment")

    async def export_receipt(
        self, original: dict[str, Any], receipt_data: Any, *, kind: str,
        allowed_roots: Iterable[str], maximum_bytes: int, deadline: float, reuse_local: bool = False,
    ) -> dict[str, Any]:
        """Only pass data from the corresponding successful OneBot action receipt."""
        receipt = receipt_data if isinstance(receipt_data, dict) else {"file": receipt_data}
        return await self._export(
            original, receipt, kind=kind, allowed_roots=allowed_roots, maximum_bytes=maximum_bytes,
            deadline=deadline, reuse_local=reuse_local, allowed_hosts=None,
        )

    def export_receipt_sync(
        self, original: dict[str, Any], receipt_data: Any, *, kind: str,
        allowed_roots: Iterable[str], maximum_bytes: int, deadline: float, reuse_local: bool = False,
    ) -> dict[str, Any]:
        """Compatibility for synchronous callers already on a bounded worker."""
        receipt = receipt_data if isinstance(receipt_data, dict) else {"file": receipt_data}
        stage = self._stage(
            original, receipt, kind, tuple(allowed_roots), min(maximum_bytes, MAX_QQ_ATTACHMENT_BYTES),
            deadline, lambda: False, reuse_local, None,
        )
        try:
            _check_deadline(deadline, lambda: False)
            if stage.staging is not None:
                stage.staging.replace(stage.data["url"])
            return stage.data
        finally:
            stage.discard()

    async def export_reported_image(
        self, original: dict[str, Any], *, maximum_bytes: int, deadline: float,
    ) -> dict[str, Any]:
        value = original.get("url")
        if not is_reported_image_url(value):
            raise NapCatAttachmentError("unsafe_source", "QQ image does not use a permitted CDN URL.")
        return await self._export(
            original, {"url": value}, kind="image", allowed_roots=(), maximum_bytes=maximum_bytes,
            deadline=deadline, reuse_local=False, allowed_hosts=_QQ_IMAGE_HOSTS,
        )

    async def _export(
        self, original: dict[str, Any], receipt: dict[str, Any], *, kind: str,
        allowed_roots: Iterable[str], maximum_bytes: int, deadline: float,
        reuse_local: bool, allowed_hosts: frozenset[str] | None,
    ) -> dict[str, Any]:
        if kind not in {"file", "image", "video"}:
            raise ValueError("Unsupported QQ attachment kind.")
        maximum_bytes = min(maximum_bytes, MAX_QQ_ATTACHMENT_BYTES)
        if maximum_bytes <= 0:
            raise NapCatAttachmentError("over_attachment_limit", "QQ attachment budget is exhausted.")
        cancel = threading.Event()
        reference_url = _receipt_url(receipt)
        if time.monotonic() >= deadline:
            raise NapCatAttachmentError("deadline", "QQ attachment transfer exceeded its time bound.",
                                        reference_url=reference_url)
        inputs = [(original, receipt)]

        def work() -> _StagedAttachment | tuple[str, str]:
            # BoundedBlockingCall retains its last work item while idle. Do
            # not let its closure or an exception retain an inline receipt.
            source, result = inputs.pop()
            try:
                return self._stage(
                    source, result, kind, roots, maximum_bytes, deadline, cancel.is_set, reuse_local, allowed_hosts,
                )
            except NapCatAttachmentError as exc:
                return exc.code, str(exc)
            except OSError:
                return "export_unavailable", "QQ attachment could not be saved or opened."

        roots = tuple(allowed_roots)
        try:
            pending = self._worker.submit(work)
        except BlockingCallBusy as exc:
            raise NapCatAttachmentError("export_busy", "A previous QQ attachment transfer has not finished.",
                                        reference_url=reference_url) from exc
        wrapped = asyncio.wrap_future(pending)
        try:
            staged = await asyncio.wait_for(asyncio.shield(wrapped), timeout=max(0, deadline - time.monotonic()))
            _check_deadline(deadline, cancel.is_set)
            if isinstance(staged, tuple):
                raise NapCatAttachmentError(*staged)
            if staged.staging is not None:
                staged.staging.replace(staged.data["url"])
            return staged.data
        except BaseException as exc:
            cancel.set()
            # The worker may still be waiting on DNS, a socket, or disk. It
            # cannot publish; even a late successful stage is only discarded.
            def discard_late(completed):
                if not completed.cancelled() and completed.exception() is None:
                    stage = completed.result()
                    if isinstance(stage, _StagedAttachment):
                        stage.discard()

            pending.add_done_callback(discard_late)
            wrapped.add_done_callback(lambda completed: None if completed.cancelled() else completed.exception())
            if isinstance(exc, TimeoutError):
                raise NapCatAttachmentError("deadline", "QQ attachment transfer exceeded its time bound.",
                                            reference_url=reference_url) from exc
            if isinstance(exc, NapCatAttachmentError) and exc.code in {"deadline", "export_unavailable"}:
                exc.reference_url = reference_url
            raise

    def _stage(
        self, original: dict[str, Any], receipt: dict[str, Any], kind: str,
        allowed_roots: tuple[str, ...], maximum: int, deadline: float, cancelled: Callable[[], bool],
        reuse_local: bool, allowed_hosts: frozenset[str] | None,
    ) -> _StagedAttachment:
        declared, reported = attachment_size(original), attachment_size(receipt)
        for size in (declared, reported):
            if size is not None:
                _check_size(size, maximum, declared)
        expected = declared if declared is not None else reported
        if self._artifact_dir is None:
            raise NapCatAttachmentError("export_unavailable", "QQ attachment artifact root is unavailable.")
        root = self._artifact_dir.resolve()
        root.mkdir(parents=True, exist_ok=True)
        if not root.is_dir():
            raise NapCatAttachmentError("export_unavailable", "QQ attachment artifact root is unavailable.")
        token = uuid4().hex
        staging = root / f".qq-{kind}-{token}.part"
        paths = (receipt.get("file"), receipt.get("file_path"), receipt.get("url"))
        local_error: Exception | None = None
        local = None
        for value in paths:
            if not isinstance(value, str) or not 1 <= len(value) <= 4096 or "://" in value:
                continue
            _check_deadline(deadline, cancelled)
            try:
                local = _local_export(value, (root, *map(Path, allowed_roots)))
                break
            except (NapCatAttachmentError, OSError) as exc:
                local_error = exc
        url = _receipt_url(receipt)
        filename = _filename(
            original.get("file_name"), original.get("name"), receipt.get("file_name"), original.get("file"),
        )
        owned = False
        document_digest = None
        try:
            _check_deadline(deadline, cancelled)
            if local is not None:
                source, before = local
                _check_size(before.st_size, maximum, expected)
                with source.open("rb") as reader:
                    opened = os.fstat(reader.fileno())
                    if _file_identity(before) != _file_identity(opened):
                        raise NapCatAttachmentError("size_mismatch", "QQ attachment source changed before reading.")
                    local_name = filename or source.name
                    copy_small_document = kind == "file" and small_chat_document(
                        local_name, conversation_filename_mime(local_name), opened.st_size)
                    if not reuse_local or copy_small_document:
                        with staging.open("xb") as writer:
                            owned = True
                            size = _write_chunks(writer, iter(lambda: reader.read(_CHUNK_BYTES), b""),
                                                 maximum, expected, deadline, cancelled)
                    else:
                        size = opened.st_size
                    if _file_identity(opened) != _file_identity(os.fstat(reader.fileno())) or (
                        _file_identity(opened) != _file_identity(source.lstat())
                    ):
                        raise NapCatAttachmentError("size_mismatch", "QQ attachment source changed during reading.")
                filename = filename or source.name
                path = staging if owned else source
            elif url is not None:
                try:
                    download_public(
                        url, staging, cancelled=cancelled, maximum=maximum, deadline=deadline,
                        identity_only=True, allowed_hosts=allowed_hosts, expected_bytes=expected,
                    )
                except MediaToolError as exc:
                    code = {
                        "source_size_limit": "over_attachment_limit", "source_changed": "size_mismatch",
                        "source_deadline": "deadline", "cancelled": "deadline", "source_url_denied": "unsafe_source",
                    }.get(exc.code, "export_unavailable")
                    raise NapCatAttachmentError(code, "NapCat HTTP attachment could not be saved.") from exc
                owned = True
                path, size = staging, staging.stat().st_size
            elif isinstance(receipt.get("base64"), str):
                inline_maximum = min(maximum, MAX_QQ_INLINE_ATTACHMENT_BYTES)
                if expected is not None:
                    _check_size(expected, inline_maximum, None)
                with staging.open("xb") as writer:
                    owned = True
                    size = _write_chunks(
                        writer, _decode_chunks(receipt["base64"], inline_maximum, allow_empty=kind == "file"),
                        inline_maximum, expected, deadline, cancelled,
                    )
                path = staging
            else:
                if local_error is not None:
                    raise local_error
                code = "unsafe_source" if any(isinstance(value, str) and "://" in value for value in paths) else "export_unavailable"
                raise NapCatAttachmentError(code, "NapCat did not return a safe attachment export.")
            _check_size(size, maximum, expected)
            if kind == "image":
                with path.open("rb") as reader:
                    mime, suffix = _image_type(reader.read(16))
            else:
                mime = conversation_filename_mime(filename or "") or "application/octet-stream"
                suffix = Path(filename or "").suffix.lower()
                if owned and reuse_local and kind == "file" and small_chat_document(filename, mime, size):
                    from ..sequence_protocol.package_archive import read_owned_file

                    raw = read_owned_file(path, max_bytes=CHAT_TEXT_BYTES)
                    if decode_chat_document(raw, size) is not None:
                        document_digest = sha256(raw).hexdigest()
                if not (2 <= len(suffix) <= 16 and suffix.isascii() and suffix[1:].isalnum()):
                    suffix = ".bin"
            target = root / f"qq-{kind}-{token}{suffix}" if owned else path
            _check_deadline(deadline, cancelled)
            return _StagedAttachment({
                "file_id": attachment_token(original),
                "file_name": filename or f"attachment{suffix}",
                "url": str(target),
                "mime_type": mime,
                "size_bytes": size,
                "beichen_materialized": True,
                **({QQ_SMALL_DOCUMENT: document_digest} if document_digest is not None else {}),
            }, staging if owned else None)
        except BaseException:
            if owned:
                staging.unlink(missing_ok=True)
            raise


def _file_identity(info: os.stat_result) -> tuple[int, int, int, int]:
    return info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns


def _write_chunks(writer, chunks: Iterable[bytes], maximum: int, expected: int | None,
                  deadline: float, cancelled: Callable[[], bool]) -> int:
    size = 0
    for chunk in chunks:
        _check_deadline(deadline, cancelled)
        size += len(chunk)
        _check_size(size, maximum, None)
        if expected is not None and size > expected:
            _check_size(size, maximum, expected)
        writer.write(chunk)
    _check_size(size, maximum, expected)
    return size
