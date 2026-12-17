"""Beichen-only projection of already-authorized media onto an admitted model route."""

from __future__ import annotations

import base64
import hashlib
import io
import json
import time
from pathlib import Path, PureWindowsPath
from urllib.parse import urlsplit

from core.llm_core import ContentPart, LLMRoute, MediaSourceType, Operation
from core.llm_core.artifacts import ArtifactError
from core.llm_core.remote_call.providers.glm.adapter import GLMAdapter

from ..capture_evidence import (
    COMPUTER_USE_HANDOFF, COMPUTER_USE_PIXEL_SIZE, DESKTOP_CAPTURE_HANDOFF_MARKERS,
    DESKTOP_PAGE_HANDOFF, PAGE_CAPTURE_ONCE_MARKER, current_desktop_capture,
    desktop_capture_path, retired_vision_tool_handoff,
    trusted_desktop_capture_scope,
)
from ..connectors.napcat import NAPCAT_CONNECTOR_ID
from ..connectors.napcat_attachment import QQ_CURRENT_CDN_IMAGE
from ..confirmation_policy import same_interaction_actor, same_interaction_session
from ..connectors.napcat_reply import QQ_REPLY_IMAGE_PROOF, ReplyScope, current_reply_image_ids
from ..contracts import (
    AttachmentContentPart, AttachmentReference, InteractionKind, InteractionResponsePayload, MessagePayload,
)
from ..conversation_context import native_dialogue_scope
from ..contracts.capability import (
    HISTORY_ATTACHMENT_CAPABILITY, HISTORY_ORIGINAL_DIGEST, HISTORY_ORIGINAL_PROVIDER, TOOL_MODEL_ATTACHMENT_MARKER,
    NOTE_PAGE_CAPABILITY, NOTE_PAGE_IMAGE_DIGEST,
)
from .computer_use import COMPUTER_USE_CAPTION_READY, admitted_frame_guidance
from .content_adapter import is_native_event, tool_model_attachment_unavailable


# These existing serializers accept inline images. A capability alone cannot
# promise that e.g. OpenAI-compatible Chat Completions can serialize audio/video.
_INLINE_IMAGE_ADAPTERS = frozenset({"openai", "volcengine", "qwen", "glm", "deepseek", "ollama"})
_IMAGE_FORMATS = {"image/png": "PNG", "image/jpeg": "JPEG"}
_GLM_VIDEO_URL_FORMATS = {"video/mp4": ".mp4", "video/x-matroska": ".mkv", "video/quicktime": ".mov"}
_GLM_VIDEO_URL_MAX_BYTES = 200_000_000
_MAX_IMAGE_PIXELS = 16 * 1024 * 1024


def _current_attachment_event(event, run) -> bool:
    root = run.root_event
    if event is None or event.source.module_id != root.source.module_id:
        return False
    if isinstance(event.payload, MessagePayload):
        return (event.session == root.session and event.actor == root.actor
                and event.source.adapter == root.source.adapter and event.source.instance_id == root.source.instance_id)
    # A typed answer inherits execution from its Run. Only the active input
    # trigger supplies new originals, never an older answer in the transcript.
    if (event is not run.trigger_event or not isinstance(event.payload, InteractionResponsePayload)
            or event.payload.interaction_kind != InteractionKind.INPUT or event.payload.run_id != run.run_state.run_id
            or not same_interaction_session(root, event) or not same_interaction_actor(root, event)):
        return False
    if is_native_event(root):
        scope = native_dialogue_scope(root)
        return scope is not None and scope == native_dialogue_scope(event)
    return root.source.adapter == NAPCAT_CONNECTOR_ID and ReplyScope.for_interaction(root, event) is not None


def _current_attachment_source(part, run, source, *, current_event=None) -> AttachmentReference | None:
    # A saved model message is not a new source grant. Do not reload a locator
    # from it unless it still matches this Run's admitted root or trigger.
    root = run.root_event
    for event in ((current_event,) if current_event is not None else (root, run.trigger_event)):
        if not _current_attachment_event(event, run):
            continue
        for candidate in event.payload.content:
            if not isinstance(candidate, AttachmentContentPart):
                continue
            attachment = candidate.attachment
            if (attachment.attachment_id != part.media.asset_id
                    or attachment.media_type.value != part.type
                    or attachment.mime_type != source.mime_type
                    or len(attachment.locators) != 1):
                continue
            locator = attachment.locators[0]
            if locator.kind.value == source.kind.value and locator.value == source.value:
                return attachment
    return None


def _glm_video_url(part, source, version, model, run, operation) -> tuple[ContentPart | None, str]:
    # The existing GLM video_url encoder accepts an authorized remote URL.
    # A local data URI is not a documented video input and must not become a
    # new upload or provider-file operation just to fit this wire format.
    if operation != Operation.CHAT or not isinstance(version.adapter, GLMAdapter):
        return None, "adapter_has_no_verified_video_encoder"
    if source.kind != MediaSourceType.URL:
        return None, "video_requires_authorized_remote_url"
    attachment = _current_attachment_source(part, run, source)
    if attachment is None:
        return None, "current_attachment_authority_unavailable"
    if model.provider_model.lower() in {"glm-4v-plus", "glm-4v-plus-0111"}:
        # These routes have additional duration/position restrictions that an
        # already admitted URL alone cannot establish without fetching it.
        return None, "video_model_limits_not_verified"
    if attachment.size_bytes is None or not 0 < attachment.size_bytes <= _GLM_VIDEO_URL_MAX_BYTES:
        return None, "video_url_size_not_admitted"
    from ..multimedia_toolkit.runtime import MediaToolError
    from ..multimedia_toolkit.sources import _validate_static_public_url

    try:
        _validate_static_public_url(source.value)
        path = urlsplit(source.value).path
    except (MediaToolError, ValueError):
        return None, "original_source_not_admitted"
    if _GLM_VIDEO_URL_FORMATS.get(source.mime_type) != Path(path).suffix.lower():
        return None, "video_format_not_admitted"
    return part, ""


def _inline_image(part, source, artifacts, *, expected_bytes: int | None, frame_digest: str | None = None,
                  note_page_digest: str | None = None, capture_path: Path | None = None) -> tuple[ContentPart | None, str]:
    maximum = artifacts.settings.max_inline_bytes
    if source.kind == MediaSourceType.BASE64 and len(source.value) > 4 * ((maximum + 2) // 3):
        return None, "model_inline_limit"
    try:
        if source.kind == MediaSourceType.LOCAL_PATH:
            # A native capture is a loan of one exact PNG outside the profile,
            # never an extra directory in the general attachment allowlist.
            path = capture_path or artifacts.validate_local_path(source.value)
            if path.stat().st_size > maximum:
                return None, "model_inline_limit"
            from ..sequence_protocol.package_archive import read_owned_file

            if capture_path is None and path != Path(source.value):
                return None, "local_original_changed"
            data = read_owned_file(path, max_bytes=maximum)
        else:
            data = base64.b64decode(source.value, validate=True)
    except (ArtifactError, OSError, ValueError):
        return None, "local_original_unavailable"
    if len(data) > maximum:
        return None, "model_inline_limit"
    if expected_bytes is not None and len(data) != expected_bytes:
        return None, "local_original_changed"
    if frame_digest is not None and hashlib.sha256(data).hexdigest() != frame_digest:
        return None, "computer_use_frame_changed"
    if note_page_digest is not None and hashlib.sha256(data).hexdigest() != note_page_digest:
        return None, "local_original_changed"
    expected = _IMAGE_FORMATS[source.mime_type]
    try:
        from PIL import Image
    except ImportError:
        return None, "local_image_validation_unavailable"
    try:
        with Image.open(io.BytesIO(data), formats=[expected]) as image:
            pixel_size = image.size
            if image.width * image.height > _MAX_IMAGE_PIXELS:
                return None, "image_size_limit"
            image.load()
    except (Image.DecompressionBombError, OSError, SyntaxError, ValueError):
        return None, "invalid_image_original"

    if frame_digest is None and part.media.metadata.get(PAGE_CAPTURE_ONCE_MARKER) is True:
        # The existing browser/document capture verifier owns this handoff.
        return part, ""
    pinned = source.model_copy(update={"kind": MediaSourceType.BASE64,
                                      "value": base64.b64encode(data).decode("ascii")})
    updates = {"sources": [pinned]}
    if frame_digest is not None and COMPUTER_USE_HANDOFF in part.media.metadata:
        updates["metadata"] = {**part.media.metadata, COMPUTER_USE_PIXEL_SIZE: pixel_size}
    return part.model_copy(update={"media": part.media.model_copy(update=updates)}), ""


def admitted_media_part(part, *, run, run_id, route: LLMRoute, operation: Operation,
                        history_attachment_reader=None) -> tuple[ContentPart | None, str]:
    if tool_model_attachment_unavailable(part, run_id=run_id):
        return None, "tool_frame_expired_or_other_run"
    if part.type == "audio":
        # GLM currently emits input_audio.url, not the documented data/format.
        return None, "audio_chat_wire_not_verified"
    if part.type not in {"image", "video"} or part.media is None:
        return None, "original_format_not_admitted"
    if retired_vision_tool_handoff(part.media.metadata):
        return None, "retired_vision_tool_capture"
    model_snapshot = run.model_snapshot if run is not None else None
    routes = model_snapshot.routes if model_snapshot is not None else None
    version = routes._routes.get((route.channel_id, route.model_id, operation)) if routes is not None else None
    if version is None:
        return None, "model_route_not_admitted"
    model = next((model for model in version.channel.models if model.model_id == route.model_id), None)
    if model is None:
        return None, "model_route_not_admitted"
    if part.type == "video" and "video_input" not in model.capabilities:
        return None, "video_input_not_declared"
    if len(part.media.sources) != 1:
        return None, "original_source_not_admitted"
    source = part.media.sources[0]
    if part.type == "video":
        return _glm_video_url(part, source, version, model, run, operation)
    if version.channel.adapter not in _INLINE_IMAGE_ADAPTERS:
        return None, "adapter_has_no_verified_image_encoder"
    if source.mime_type not in _IMAGE_FORMATS:
        return None, "image_format_not_admitted"
    if source.provider == HISTORY_ORIGINAL_PROVIDER:
        binding = part.media.metadata.get(TOOL_MODEL_ATTACHMENT_MARKER)
        if (source.kind != MediaSourceType.PROVIDER_FILE or not isinstance(binding, dict)
                or binding.get("capability_id") != HISTORY_ATTACHMENT_CAPABILITY or history_attachment_reader is None):
            return None, "history_original_not_admitted"
        raw = history_attachment_reader(
            source.value, part.media.asset_id, caller=run.trigger_event or run.root_event,
            mime=source.mime_type, maximum=version.adapter.artifacts.settings.max_inline_bytes,
        )
        if raw is None or hashlib.sha256(raw).hexdigest() != binding.get(HISTORY_ORIGINAL_DIGEST):
            return None, "history_original_unavailable"
        if tool_model_attachment_unavailable(part, run_id=run_id):
            return None, "history_original_selection_expired"
        pinned = source.model_copy(update={"kind": MediaSourceType.BASE64, "provider": None,
                                          "value": base64.b64encode(raw).decode("ascii")})
        return _inline_image(part, pinned, version.adapter.artifacts, expected_bytes=len(raw))
    binding = part.media.metadata.get(TOOL_MODEL_ATTACHMENT_MARKER)
    if isinstance(binding, dict) and binding.get("capability_id") == NOTE_PAGE_CAPABILITY:
        digest, size = binding.get(NOTE_PAGE_IMAGE_DIGEST), binding.get("size_bytes")
        if (source.kind != MediaSourceType.LOCAL_PATH or source.mime_type != "image/png"
                or not isinstance(digest, str) or type(size) is not int or size < 1):
            return None, "note_page_not_admitted"
        admitted, reason = _inline_image(part, source, version.adapter.artifacts, expected_bytes=size,
                                         note_page_digest=digest)
        if tool_model_attachment_unavailable(part, run_id=run_id):
            return None, "note_page_expired"
        return admitted, reason
    native = is_native_event(run.root_event)
    expected_bytes = None
    qq_markers = [key for key in (QQ_REPLY_IMAGE_PROOF, QQ_CURRENT_CDN_IMAGE) if key in part.media.metadata]
    if qq_markers:
        event = run.trigger_event or run.root_event
        marker = qq_markers[0]
        if (len(qq_markers) != 1 or source.kind != MediaSourceType.LOCAL_PATH
                or (event.execution is None and not isinstance(event.payload, InteractionResponsePayload))
                or event.source.adapter != NAPCAT_CONNECTOR_ID or event.source.module_id != NAPCAT_CONNECTOR_ID
                or part.media.metadata[marker] != str(event.event_id)):
            return None, "current_attachment_authority_unavailable"
        attachment = _current_attachment_source(part, run, source, current_event=event)
        if attachment is None:
            return None, "current_attachment_authority_unavailable"
        if marker == QQ_REPLY_IMAGE_PROOF:
            verified = part.media.asset_id in current_reply_image_ids(event)
        else:
            verified = attachment.metadata.get(QQ_CURRENT_CDN_IMAGE) is True
        if not verified:
            return None, "current_attachment_authority_unavailable"
        expected_bytes = attachment.size_bytes
    elif native or TOOL_MODEL_ATTACHMENT_MARKER in part.media.metadata:
        if source.kind not in {MediaSourceType.LOCAL_PATH, MediaSourceType.BASE64}:
            return None, "original_source_not_admitted"
        if (TOOL_MODEL_ATTACHMENT_MARKER not in part.media.metadata
                and part.media.metadata.get(PAGE_CAPTURE_ONCE_MARKER) is not True):
            attachment = _current_attachment_source(part, run, source)
            if attachment is None:
                return None, "current_attachment_authority_unavailable"
            expected_bytes = attachment.size_bytes
    elif source.kind == MediaSourceType.URL and version.channel.adapter != "ollama":
        # No local-owner grant is added to the already-projected connector URL.
        return part, ""
    elif source.kind not in {MediaSourceType.LOCAL_PATH, MediaSourceType.BASE64}:
        return None, "original_source_not_admitted"
    frame_digest = None
    capture_path = None
    markers = [marker for marker in DESKTOP_CAPTURE_HANDOFF_MARKERS if marker in part.media.metadata]
    if markers:
        handoff = part.media.metadata[markers[0]]
        stale_reason = ("desktop_page_expired_or_other_scope" if markers == [DESKTOP_PAGE_HANDOFF]
                        else "computer_use_frame_expired_or_other_scope" if markers == [COMPUTER_USE_HANDOFF]
                        else "computer_use_capture_expired_or_other_scope")
        scope = trusted_desktop_capture_scope(run.root_event.source.metadata.get("beichen_trusted_host_scope"))
        if (len(markers) != 1 or part.media.metadata.get(PAGE_CAPTURE_ONCE_MARKER) is not True
                or scope is None or source.kind != MediaSourceType.LOCAL_PATH
                or not source.temporary or source.mime_type != "image/png"
                or not current_desktop_capture(handoff, scope=scope, run_id=str(run_id),
                                               now_ms=time.time_ns() // 1_000_000)):
            return None, stale_reason
        expected_bytes = handoff.get("size_bytes")
        capture_path = desktop_capture_path(artifact_dir=version.adapter.artifacts.artifact_dir, scope=scope,
                                            handoff=handoff, source=source.value)
        frame_digest = handoff["digest"]
    projection = _inline_image(part, source, version.adapter.artifacts, expected_bytes=expected_bytes,
                               frame_digest=frame_digest, capture_path=capture_path)
    if frame_digest is not None and time.time_ns() // 1_000_000 >= handoff["expires_at"]:
        # Reading/decoding a large frame can outlast a lease admitted above.
        return None, stale_reason
    return projection


def restricted_media_reference(part: ContentPart, reason: str) -> ContentPart:
    media = part.media
    visible_id = media is not None and not any(marker in media.metadata for marker in DESKTOP_CAPTURE_HANDOFF_MARKERS)
    return ContentPart(type="text", text="[BEICHEN_MEDIA_REFERENCE]" + json.dumps({
        "status": "reference_only",
        "reason": reason,
        "media_type": part.type,
        "attachment_id": media.asset_id if visible_id else None,
        "filename": PureWindowsPath(media.filename).name if visible_id and media.filename else None,
        "notice": "This original was not sent to this model. Do not treat this reference as observed content.",
    }, ensure_ascii=False, separators=(",", ":")))


def project_chat_media(messages, *, run, route: LLMRoute, history_attachment_reader=None):
    projected = []
    changed = False
    admitted_types = set()
    for message in messages:
        if all(part.type == "text" for part in message.content):
            projected.append(message)
            continue
        parts = []
        for part in message.content:
            if part.type == "text":
                parts.append(part)
                continue
            if part.media is not None and part.media.metadata.get(COMPUTER_USE_CAPTION_READY) is True:
                handoff = part.media.metadata.get(COMPUTER_USE_HANDOFF)
                scope = trusted_desktop_capture_scope(run.root_event.source.metadata.get("beichen_trusted_host_scope"))
                fresh = current_desktop_capture(handoff, scope=scope, run_id=str(run.run_state.run_id),
                                                     now_ms=time.time_ns() // 1_000_000)
                guidance = admitted_frame_guidance(part) if fresh else None
                parts.append(guidance or restricted_media_reference(part, "computer_use_frame_expired_or_other_scope"))
                continue
            candidate, reason = admitted_media_part(part, run=run, run_id=run.run_state.run_id,
                                                   route=route, operation=Operation.CHAT,
                                                   history_attachment_reader=history_attachment_reader)
            if candidate is not None:
                admitted_types.add(candidate.type)
                if guidance := admitted_frame_guidance(candidate):
                    parts.append(guidance)
            parts.append(candidate if candidate is not None else restricted_media_reference(part, reason))
        projected.append(message.model_copy(update={"content": parts}))
        changed = True
    if {"image", "video"} <= admitted_types:
        # GLM video URLs are the only admitted video wire here. The documented
        # GLM request uses images or video, so keep images and reference video.
        for index, message in enumerate(projected):
            if any(part.type == "video" for part in message.content):
                parts = [
                    restricted_media_reference(part, "glm_video_and_image_inputs_cannot_mix")
                    if part.type == "video" else part for part in message.content
                ]
                projected[index] = message.model_copy(update={"content": parts})
    return projected if changed else messages
