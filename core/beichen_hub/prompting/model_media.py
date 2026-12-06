"""Beichen-only projection of already-authorized media onto an admitted model route."""

from __future__ import annotations

import base64
import io
import json
from pathlib import Path, PureWindowsPath
from urllib.parse import urlsplit

from core.llm_core import ContentPart, LLMRoute, MediaSourceType, Operation
from core.llm_core.artifacts import ArtifactError
from core.llm_core.remote_call.providers.glm.adapter import GLMAdapter

from ..capture_evidence import PAGE_CAPTURE_ONCE_MARKER
from ..contracts import AttachmentContentPart, AttachmentReference, MessagePayload
from ..contracts.capability import TOOL_MODEL_ATTACHMENT_MARKER
from .content_adapter import is_native_event, tool_model_attachment_unavailable


# These existing serializers accept inline images. A capability alone cannot
# promise that e.g. OpenAI-compatible Chat Completions can serialize audio/video.
_INLINE_IMAGE_ADAPTERS = frozenset({"openai", "volcengine", "qwen", "glm", "deepseek", "ollama"})
_IMAGE_FORMATS = {"image/png": "PNG", "image/jpeg": "JPEG"}
_GLM_VIDEO_URL_FORMATS = {"video/mp4": ".mp4", "video/x-matroska": ".mkv", "video/quicktime": ".mov"}
_GLM_VIDEO_URL_MAX_BYTES = 200_000_000
_MAX_IMAGE_PIXELS = 16 * 1024 * 1024


def _current_attachment_source(part, run, source) -> AttachmentReference | None:
    # A saved model message is not a new source grant. Do not reload a locator
    # from it unless it still matches this Run's admitted root or trigger.
    root = run.root_event
    for event in (root, run.trigger_event):
        if (event is None or not isinstance(event.payload, MessagePayload)
                or event.session != root.session or event.actor != root.actor
                or (event.source.adapter, event.source.instance_id, event.source.module_id)
                    != (root.source.adapter, root.source.instance_id, root.source.module_id)):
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


def _inline_image(part, source, artifacts, *, expected_bytes: int | None) -> tuple[ContentPart | None, str]:
    maximum = artifacts.settings.max_inline_bytes
    if source.kind == MediaSourceType.BASE64 and len(source.value) > 4 * ((maximum + 2) // 3):
        return None, "model_inline_limit"
    try:
        if source.kind == MediaSourceType.LOCAL_PATH:
            path = artifacts.validate_local_path(source.value)
            if path.stat().st_size > maximum:
                return None, "model_inline_limit"
            from ..sequence_protocol.package_archive import read_owned_file

            if path != Path(source.value):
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
    expected = _IMAGE_FORMATS[source.mime_type]
    try:
        from PIL import Image
    except ImportError:
        return None, "local_image_validation_unavailable"
    try:
        with Image.open(io.BytesIO(data), formats=[expected]) as image:
            if image.width * image.height > _MAX_IMAGE_PIXELS:
                return None, "image_size_limit"
            image.load()
    except (Image.DecompressionBombError, OSError, SyntaxError, ValueError):
        return None, "invalid_image_original"

    if part.media.metadata.get(PAGE_CAPTURE_ONCE_MARKER) is True:
        # The existing browser/document capture verifier owns this handoff.
        return part, ""
    pinned = source.model_copy(update={"kind": MediaSourceType.BASE64,
                                      "value": base64.b64encode(data).decode("ascii")})
    return part.model_copy(update={"media": part.media.model_copy(update={"sources": [pinned]})}), ""


def admitted_media_part(part, *, run, run_id, route: LLMRoute, operation: Operation) -> tuple[ContentPart | None, str]:
    if tool_model_attachment_unavailable(part, run_id=run_id):
        return None, "tool_frame_expired_or_other_run"
    if part.type == "audio":
        # GLM currently emits input_audio.url, not the documented data/format.
        return None, "audio_chat_wire_not_verified"
    if part.type not in {"image", "video"} or part.media is None:
        return None, "original_format_not_admitted"
    model_snapshot = run.model_snapshot if run is not None else None
    routes = model_snapshot.routes if model_snapshot is not None else None
    version = routes._routes.get((route.channel_id, route.model_id, operation)) if routes is not None else None
    if version is None:
        return None, "model_route_not_admitted"
    model = next((model for model in version.channel.models if model.model_id == route.model_id), None)
    capability = "vision_input" if part.type == "image" else "video_input"
    if model is None or capability not in model.capabilities:
        return None, f"{capability}_not_declared"
    if len(part.media.sources) != 1:
        return None, "original_source_not_admitted"
    source = part.media.sources[0]
    if part.type == "video":
        return _glm_video_url(part, source, version, model, run, operation)
    if version.channel.adapter not in _INLINE_IMAGE_ADAPTERS:
        return None, "adapter_has_no_verified_image_encoder"
    if source.mime_type not in _IMAGE_FORMATS:
        return None, "image_format_not_admitted"
    native = is_native_event(run.root_event)
    expected_bytes = None
    if native or TOOL_MODEL_ATTACHMENT_MARKER in part.media.metadata:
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
    if version.channel.adapter == "glm" and model.provider_model.lower() == "glm-4v-flash":
        return None, "model_does_not_accept_inline_images"
    return _inline_image(part, source, version.adapter.artifacts, expected_bytes=expected_bytes)


def restricted_media_reference(part: ContentPart, reason: str) -> ContentPart:
    media = part.media
    return ContentPart(type="text", text="[BEICHEN_MEDIA_REFERENCE]" + json.dumps({
        "status": "reference_only",
        "reason": reason,
        "media_type": part.type,
        "attachment_id": media.asset_id if media is not None else None,
        "filename": PureWindowsPath(media.filename).name if media is not None and media.filename else None,
        "notice": "This original was not sent to this model. Do not treat this reference as observed content.",
    }, ensure_ascii=False, separators=(",", ":")))


def project_chat_media(messages, *, run, route: LLMRoute):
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
            candidate, reason = admitted_media_part(part, run=run, run_id=run.run_state.run_id,
                                                   route=route, operation=Operation.CHAT)
            if candidate is not None:
                admitted_types.add(candidate.type)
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
