from __future__ import annotations

import hashlib
import json
import os
import re
import stat
from io import BytesIO
from pathlib import Path
from typing import Annotated, Literal
from urllib.parse import urlsplit

from pydantic import BaseModel, ConfigDict, Field

from .contracts.common import ToolCallId
from .contracts.content import AttachmentLocatorKind, AttachmentMediaType, AttachmentReference


BROWSER_CAPTURE_MAX_BYTES = 8 * 1024 * 1024
BROWSER_CAPTURE_HANDOFF_TTL_MS = 5 * 60 * 1_000
LOCAL_DOCUMENT_CAPTURE_MAX_BYTES = 1_048_576
LOCAL_DOCUMENT_CAPTURE_TTL_MS = 60_000
PAGE_CAPTURE_ONCE_MARKER = "beichen_one_time_page_capture"
COMPUTER_USE_HANDOFF = "beichen_computer_use_frame_handoff"
COMPUTER_USE_READ_ONLY_HANDOFF = "beichen_computer_use_read_only_capture_handoff"
COMPUTER_USE_READ_ONLY_ATTACHMENT_MARKER = "yichen_computer_use_read_only_capture"
COMPUTER_USE_HANDOFF_MARKERS = (COMPUTER_USE_HANDOFF, COMPUTER_USE_READ_ONLY_HANDOFF)
DESKTOP_PAGE_HANDOFF = "beichen_desktop_page_handoff"
DESKTOP_CAPTURE_HANDOFF_MARKERS = (*COMPUTER_USE_HANDOFF_MARKERS, DESKTOP_PAGE_HANDOFF)
COMPUTER_USE_PIXEL_SIZE = "beichen_computer_use_delivered_size"
VISION_CAPTURE_MODE_METADATA = "beichen_vision_capture_mode"
VISION_CAPTURE_MODES = frozenset({"vision_only", "full_control"})
VISION_OBSERVER_SCOPE_KEY = "vision_observer"


def retired_vision_tool_handoff(metadata: dict) -> bool:
    return metadata.get(PAGE_CAPTURE_ONCE_MARKER) is True and VISION_CAPTURE_MODE_METADATA in metadata


def computer_use_attachment_id(frame: object) -> str | None:
    if not isinstance(frame, str) or re.fullmatch(r"frame:[0-9a-f]{32}", frame) is None:
        return None
    return "att_" + frame[6:]


def valid_computer_use_read_only_target(target: object) -> bool:
    if not isinstance(target, dict) or not isinstance(kind := target.get("kind"), str):
        return False
    key = {"window": "application", "display": "display"}.get(kind)
    return key is not None and set(target) == {"kind", key} and isinstance(target[key], str) and bool(target[key])


def computer_use_read_only_view(view: object) -> bool:
    return isinstance(view, str) and re.fullmatch(r"cu-observe-[0-9a-f]{32}", view) is not None


def desktop_capture_scope_digest(scope: tuple[str, str, int] | tuple[str, int]) -> str:
    return hashlib.sha256(json.dumps(scope, separators=(",", ":")).encode("utf-8")).hexdigest()


def current_desktop_capture(handoff, *, scope, run_id, now_ms) -> bool:
    return (
        isinstance(handoff, dict) and scope is not None and bool(run_id)
        and handoff.get("run") == run_id
        and handoff.get("scope") == desktop_capture_scope_digest(scope)
        and type(handoff.get("captured_at")) is int and type(handoff.get("expires_at")) is int
        and 0 < handoff["captured_at"] <= now_ms < handoff["expires_at"]
        and re.fullmatch(r"[0-9a-f]{64}", str(handoff.get("digest", ""))) is not None
    )


def desktop_capture_path(*, artifact_dir: Path, scope: tuple[str, str, int],
                         handoff: dict, source: str) -> Path | None:
    """Resolve only the file named by DesktopPageCaptureState's consumed receipt."""
    owner, _, generation = scope
    profile = artifact_dir.parent
    if (artifact_dir.name != "artifacts" or profile.name != owner
            or not re.fullmatch(r"[a-f0-9]{64}", owner)):
        return None
    prefix = f"page-capture-{handoff['digest'][:16]}-"
    reference = handoff.get("artifact_ref")
    if not isinstance(reference, str) or not reference.startswith(prefix):
        return None
    nonce = reference[len(prefix):]
    if not re.fullmatch(r"[a-fA-F0-9]{32}", nonce):
        return None
    expected = profile.parent / "page-captures" / owner / str(generation) / f"pending-{nonce}.png"
    # The packaged Windows host canonicalizes both the sidecar root and the
    # capture. Compare like spellings but open only the host-derived path.
    return expected if _normal_local_path(source) == _normal_local_path(str(expected)) else None


def trusted_desktop_capture_scope(
    value: object, *, allow_vision_observer: bool = False,
) -> tuple[str, str, int] | None:
    if not isinstance(value, dict) or value.keys() - {"host_command_operator", VISION_OBSERVER_SCOPE_KEY} != {
        "owner_id",
        "principal_id",
        "workspace_id",
        "desktop_session_id",
        "desktop_worker_generation",
    }:
        return None
    # The native desktop alone may stamp a fresh operator action. Other
    # consumers continue to interpret only the original owner/workspace scope.
    if "host_command_operator" in value and value["host_command_operator"] is not True:
        return None
    if VISION_OBSERVER_SCOPE_KEY in value and (
        not allow_vision_observer or value[VISION_OBSERVER_SCOPE_KEY] is not True or "host_command_operator" in value
    ):
        return None
    if any(
        not isinstance(value.get(field), str) or not value[field]
        for field in ("owner_id", "principal_id", "workspace_id", "desktop_session_id")
    ):
        return None
    generation = value.get("desktop_worker_generation")
    if type(generation) is not int or generation < 1:
        return None
    return value["owner_id"], value["workspace_id"], generation


_PositiveSafeInteger = Annotated[int, Field(gt=0, le=(1 << 53) - 1)]
_Hex16 = Annotated[str, Field(pattern=r"^[0-9a-f]{16}$")]
_Hex32 = Annotated[str, Field(pattern=r"^[0-9a-f]{32}$")]
_Digest = Annotated[str, Field(pattern=r"^[0-9a-f]{64}$")]
_Ref = Annotated[str, Field(pattern=r"^[A-Za-z0-9@._-]{1,128}$")]
_ArtifactRef = Annotated[str, Field(pattern=r"^browser-artifact-[0-9a-f]{64}$")]
_PublicUrl = Annotated[str, Field(pattern=r"^https?://[!-~]+$", max_length=8192)]


class _StrictReceipt(BaseModel):
    model_config = ConfigDict(strict=True, extra="forbid")


class LocalDocumentCapture(_StrictReceipt):
    artifact_ref: Annotated[str, Field(pattern=r"^local-document-capture-[a-f0-9]{16}-[a-f0-9]{32}$")]
    capture_id: _Hex32
    intent_id: _Hex32
    observation_id: _Hex32
    content_digest: _Digest
    size_bytes: Annotated[int, Field(ge=33, le=LOCAL_DOCUMENT_CAPTURE_MAX_BYTES)]
    mime_type: Literal["image/png"]
    captured_at_unix_ms: _PositiveSafeInteger
    expires_at_unix_ms: _PositiveSafeInteger
    generation: _PositiveSafeInteger


class LocalDocumentAttachment(LocalDocumentCapture):
    yichen_local_document_capture: Literal[True]
    owner_person_id: _Ref
    workspace_id: _Ref


def local_document_capture(
    artifact: object,
    attachment: AttachmentReference,
    *,
    call_id: str,
    owner: tuple[str, str, int],
    now_unix_ms: int,
) -> LocalDocumentCapture:
    receipt = LocalDocumentCapture.model_validate(artifact)
    metadata = LocalDocumentAttachment.model_validate(attachment.metadata)
    if (
        receipt.capture_id != hashlib.sha256(call_id.encode()).hexdigest()[:32]
        or receipt.artifact_ref != f"local-document-capture-{receipt.content_digest[:16]}-{receipt.capture_id}"
        or (metadata.owner_person_id, metadata.workspace_id, metadata.generation) != owner
        or metadata.model_dump(exclude={"yichen_local_document_capture", "owner_person_id", "workspace_id"})
        != receipt.model_dump()
        or not receipt.captured_at_unix_ms <= now_unix_ms < receipt.expires_at_unix_ms
        or receipt.expires_at_unix_ms - receipt.captured_at_unix_ms != LOCAL_DOCUMENT_CAPTURE_TTL_MS
        or attachment.size_bytes != receipt.size_bytes
        or attachment.media_type is not AttachmentMediaType.IMAGE
        or attachment.mime_type != receipt.mime_type
        or attachment.filename != "local-document.png"
        or re.fullmatch(r"att_[a-f0-9]{32}", attachment.attachment_id) is None
        or len(attachment.locators) != 1
        or attachment.locators[0].kind is not AttachmentLocatorKind.LOCAL_PATH
        or not attachment.locators[0].temporary
    ):
        raise ValueError("local document capture does not match its native receipt")
    return receipt


class _PageRef(_StrictReceipt):
    page_ref: _Ref
    generation: _PositiveSafeInteger


class _LeaseRef(_StrictReceipt):
    lease_ref: _Ref
    generation: _PositiveSafeInteger


class _Provenance(_StrictReceipt):
    # Field order matches the native v2 artifact-reference serialization.
    operation: _Hex32
    page: _PageRef
    document_generation: _PositiveSafeInteger
    final_url: _PublicUrl
    document_digest: _Digest
    produced_at_unix_ms: _PositiveSafeInteger


class _Artifact(_StrictReceipt):
    artifact_ref: _ArtifactRef
    kind: Literal["capture"]
    content_digest: _Digest
    byte_length: Annotated[int, Field(gt=0, le=BROWSER_CAPTURE_MAX_BYTES)]
    provenance: _Provenance


class _PixelSize(_StrictReceipt):
    width_px: Annotated[int, Field(gt=0, le=32_768)]
    height_px: Annotated[int, Field(gt=0, le=32_768)]


class _Viewport(_StrictReceipt):
    width_px: Annotated[int, Field(gt=0, le=16_384)]
    height_px: Annotated[int, Field(gt=0, le=16_384)]


class _VisualState(_StrictReceipt):
    viewport: _Viewport
    device_scale_milli: Annotated[int, Field(gt=0, le=8_000)]
    zoom_percent: Annotated[int, Field(ge=25, le=500)]
    scroll_x_px: Annotated[int, Field(ge=-10_000_000, le=10_000_000)]
    scroll_y_px: Annotated[int, Field(ge=-10_000_000, le=10_000_000)]


class _Access(_StrictReceipt):
    authentication_state: Literal["authenticated", "anonymous", "user_action_required", "unknown"]
    site_policy_state: Literal["not_evaluated", "allowed", "observe_only", "user_action_required", "denied"]


class _Page(_StrictReceipt):
    page: _PageRef
    document_generation: _PositiveSafeInteger
    current_url: _PublicUrl
    title: Annotated[str, Field(max_length=1024)]
    load_state: Literal["ready"]
    ready: bool
    access: _Access
    updated_at_unix_ms: _PositiveSafeInteger


class _ResultContext(_StrictReceipt):
    schema_version: Annotated[int, Field(ge=2, le=2)]
    disposition: Literal["succeeded"]
    outcome_known: bool
    receipt_ref: Annotated[str, Field(pattern=r"^browser-receipt-[0-9a-f]{32}$")]
    artifact_refs: Annotated[list[_ArtifactRef], Field(min_length=1, max_length=1)]


class BrowserCaptureReceipt(_StrictReceipt):
    context: _ResultContext
    page: _Page
    visual_state: _VisualState
    image_size: _PixelSize
    artifact: _Artifact

    def validate_request(self, arguments: object) -> None:
        if (
            not isinstance(arguments, dict)
            or set(arguments) != {"lease", "page", "area"}
            or arguments["area"] != {"kind": "viewport"}
            or _PageRef.model_validate(arguments["page"]) != self.page.page
        ):
            raise ValueError("browser capture does not bind the requested viewport and page")
        _LeaseRef.model_validate(arguments["lease"])


class BrowserCaptureAttachmentMetadata(_StrictReceipt):
    yichen_browser_service: bool
    artifact_ref: _ArtifactRef
    content_digest: _Digest
    provenance: _Provenance
    owner_person_id: _Digest
    workspace_id: Annotated[str, Field(pattern=r"^[A-Za-z0-9@._-]{1,192}$")]
    expires_at_unix_ms: _PositiveSafeInteger
    # Only the Python gateway adds this binding, from the trusted run scope.
    desktop_worker_generation: _PositiveSafeInteger | None = None


class _ProtocolVersion(_StrictReceipt):
    major: Annotated[int, Field(ge=0, le=0)]
    minor: Annotated[int, Field(ge=1, le=1)]


class _Trace(_StrictReceipt):
    trace_id: _Hex32
    span_id: _Hex16
    parent_span_id: _Hex16 | None = None


class _Idempotency(_StrictReceipt):
    key: _Hex32
    origin: Literal["executed", "reused"]


class _Succeeded(_StrictReceipt):
    status: Literal["succeeded"]
    data: BrowserCaptureReceipt


class _CommandResponse(_StrictReceipt):
    protocol_version: _ProtocolVersion
    trace: _Trace
    command_id: ToolCallId
    outcome: _Succeeded
    idempotency: _Idempotency


class _CaptureCallResult(_StrictReceipt):
    status: Literal["succeeded"]
    tool_id: Literal["browser.service.browser_capture"]
    call_id: ToolCallId
    output: _CommandResponse
    error: None = None
    task_id: None = None
    confirmation: None = None
    result_bytes: Annotated[int, Field(gt=0, le=131_072)]


def browser_capture_receipt(result: object, *, call_id: str) -> BrowserCaptureReceipt:
    invocation = _CaptureCallResult.model_validate(result)
    operation = hashlib.sha256(call_id.encode("ascii")).hexdigest()[:32]
    if (
        invocation.call_id != call_id
        or invocation.output.command_id != call_id
        or invocation.output.idempotency.key != operation
    ):
        raise ValueError("invalid browser capture invocation binding")
    receipt = invocation.output.outcome.data
    artifact = receipt.artifact
    provenance = artifact.provenance
    canonical_reference = hashlib.sha256(json.dumps(
        [artifact.kind, artifact.content_digest, provenance.model_dump()],
        ensure_ascii=False, separators=(",", ":"),
    ).encode("utf-8")).hexdigest()
    url = urlsplit(receipt.page.current_url)
    if (
        receipt.context.outcome_known is not True
        or receipt.page.ready is not True
        or receipt.context.artifact_refs != [artifact.artifact_ref]
        or artifact.artifact_ref != f"browser-artifact-{canonical_reference}"
        or provenance.operation != operation
        or provenance.page != receipt.page.page
        or provenance.document_generation != receipt.page.document_generation
        or provenance.produced_at_unix_ms != receipt.page.updated_at_unix_ms
        or provenance.final_url != receipt.page.current_url
        or url.scheme not in {"http", "https"}
        or not url.hostname
        or url.username is not None
        or "?" in receipt.page.current_url
        or "#" in receipt.page.current_url
    ):
        raise ValueError("browser capture artifact does not bind the returned page")
    return receipt


def browser_capture_attachment_metadata(
    attachment: AttachmentReference,
    receipt: BrowserCaptureReceipt,
    *,
    now_unix_ms: int,
) -> BrowserCaptureAttachmentMetadata:
    metadata = BrowserCaptureAttachmentMetadata.model_validate(attachment.metadata)
    artifact = receipt.artifact
    produced_at = artifact.provenance.produced_at_unix_ms
    if (
        metadata.yichen_browser_service is not True
        or metadata.artifact_ref != artifact.artifact_ref
        or metadata.content_digest != artifact.content_digest
        or metadata.provenance != artifact.provenance
        or metadata.expires_at_unix_ms != produced_at + BROWSER_CAPTURE_HANDOFF_TTL_MS
        or not produced_at <= now_unix_ms < metadata.expires_at_unix_ms
        or attachment.media_type != AttachmentMediaType.IMAGE
        or attachment.mime_type != "image/png"
        or attachment.filename != f"browser-{artifact.artifact_ref}.png"
        or attachment.size_bytes != artifact.byte_length
        or len(attachment.locators) != 1
        or attachment.locators[0].kind != AttachmentLocatorKind.LOCAL_PATH
        or not attachment.locators[0].temporary
    ):
        raise ValueError("browser capture attachment does not match its typed receipt")
    return metadata


def verified_browser_capture_path(
    attachment: AttachmentReference,
    receipt: BrowserCaptureReceipt,
    upload_root: Path,
    *,
    model_max_bytes: int,
) -> Path | None:
    snapshot = _verified_png_upload(attachment, upload_root, length=receipt.artifact.byte_length,
        content_digest=receipt.artifact.content_digest, model_max_bytes=model_max_bytes,
        dimensions=(receipt.image_size.width_px, receipt.image_size.height_px))
    return None if snapshot is None else snapshot[0]


def verified_local_document_capture_bytes(
    attachment: AttachmentReference, receipt: LocalDocumentCapture, upload_root: Path, *, model_max_bytes: int,
) -> bytes | None:
    snapshot = _verified_png_upload(attachment, upload_root, length=receipt.size_bytes,
        content_digest=receipt.content_digest, model_max_bytes=min(model_max_bytes, LOCAL_DOCUMENT_CAPTURE_MAX_BYTES),
        dimensions=None)
    return None if snapshot is None else snapshot[1]


def _verified_png_upload(
    attachment: AttachmentReference,
    upload_root: Path,
    *,
    length: int,
    content_digest: str,
    model_max_bytes: int,
    dimensions: tuple[int, int] | None,
) -> tuple[Path, bytes] | None:
    from PIL import Image

    if length > model_max_bytes:
        return None
    path = _normal_local_path(attachment.locators[0].value)
    root = _normal_local_path(str(upload_root))
    if (
        not path.is_absolute()
        or path.parent != root
        or re.fullmatch(rf"{re.escape(attachment.attachment_id)}-[A-Za-z0-9_-]{{1,180}}\.png", path.name) is None
    ):
        return None
    try:
        directory = root.lstat()
        if (
            not stat.S_ISDIR(directory.st_mode)
            or getattr(directory, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
            or root.resolve(strict=True) != root
        ):
            return None
        entry = path.lstat()
        if (
            not stat.S_ISREG(entry.st_mode)
            or getattr(entry, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
            or entry.st_size != length
            or entry.st_nlink != 1
        ):
            return None
        with path.open("rb") as stream:
            if not os.path.samestat(entry, os.fstat(stream.fileno())):
                return None
            data = stream.read(length + 1)
        if len(data) != length or hashlib.sha256(data).hexdigest() != content_digest:
            return None
        with Image.open(BytesIO(data), formats=("PNG",)) as image:
            if image.is_animated or (image.size != dimensions if dimensions is not None else
                                     not all(1 <= side <= 2048 for side in image.size)):
                return None
            image.verify()
    except (OSError, RuntimeError, ValueError, SyntaxError, EOFError, Image.DecompressionBombError):
        return None
    return path, data


def _normal_local_path(value: str) -> Path:
    # Native canonical paths carry the Windows extended-length drive prefix.
    if os.name == "nt" and value.startswith("\\\\?\\"):
        if value[4:8].upper() == "UNC\\":
            return Path("\\\\" + value[8:])
        if len(value) >= 7 and value[5:7] == ":\\":
            return Path(value[4:])
    return Path(value)
