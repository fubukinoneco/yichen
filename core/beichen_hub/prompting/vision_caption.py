from __future__ import annotations

import base64
import binascii
import json
import logging
from collections.abc import Callable
from enum import Enum
from pathlib import Path
from typing import Any, Protocol

from core.llm_core import (
    ChatMessage,
    ContentPart as CoreContentPart,
    LLMInput,
    LLMRequest,
    LLMRoute,
    Operation,
    MediaSourceType,
)
from core.llm_core.artifacts import ArtifactError

from ..capture_evidence import VISION_CAPTURE_MODE_METADATA
from ..contracts import InvocationId, LLMInvocationOutcome, RunId
from ..model_roles import ModelRoleSettings
from ..processor import current_run_model_scope
from .content_adapter import tool_model_attachment_unavailable
from .model_media import admitted_media_part

logger = logging.getLogger(__name__)

DEFAULT_VISION_CAPTION_PROMPT = "请直接简短描述这张图片"
IMAGE_CAPTION_INTRO = "图片已由视觉模型转述："
IMAGE_CAPTION_REMOTE_FAILED_INTRO = (
    "视觉转述调用失败（不能据此判断图片附件未传输）："
)
IMAGE_CAPTION_LOCAL_FAILED_INTRO = "图片附件本地读取失败，未提交视觉模型："
# Keep the old name as a compatibility alias for callers that only need the
# remote-failure fallback.
IMAGE_CAPTION_FAILED_INTRO = IMAGE_CAPTION_REMOTE_FAILED_INTRO
CAPTION_MARKER_PREFIX = "<image_caption>"
CAPTION_MARKER_SUFFIX = "</image_caption>"
CAPTION_REMOTE_FAILED_MARKER = "[Image Captioning Remote Failure]"
CAPTION_LOCAL_FAILED_MARKER = "[Image Captioning Local Input Failure]"
# Keep the old marker name as a compatibility alias for remote failures.
CAPTION_FAILED_MARKER = CAPTION_REMOTE_FAILED_MARKER

VISION_ONLY_CAPTION_INSTRUCTIONS = (
    "【纯视觉转述合同】仅描述画面中实际可见的内容，不给出点击坐标或操作计划。"
)
CONTROL_MODE_CAPTION_INSTRUCTIONS = (
    "【控制模式视觉转述合同】请仅根据截图中实际可见的内容转述，"
    "按 frame_width=1000、frame_height=1000 的 1000x1000 归一化坐标描述可交互元素；"
    "为每个可交互元素说明关键状态并给出建议点击中心坐标。"
    "不能臆造截图中不可见的元素、状态或坐标。"
)


class _CaptionFailure(Enum):
    LOCAL = (IMAGE_CAPTION_LOCAL_FAILED_INTRO, CAPTION_LOCAL_FAILED_MARKER)
    REMOTE = (IMAGE_CAPTION_REMOTE_FAILED_INTRO, CAPTION_REMOTE_FAILED_MARKER)


class VisionGateway(Protocol):
    def invoke(
        self,
        request: LLMRequest,
        *,
        run_id: RunId,
        invocation_id: InvocationId | None = None,
        timeout: float | None = None,
        cancellation_check: Callable[[], bool] | None = None,
    ) -> Any:
        ...


class ImageCaptionService:
    """将启用视觉角色的用户图片逐一转述后再交给对话模型。"""

    def __init__(
        self,
        *,
        role_settings: ModelRoleSettings,
        gateway: VisionGateway,
        default_prompt: str = DEFAULT_VISION_CAPTION_PROMPT,
    ) -> None:
        self._role_settings = role_settings
        self._gateway = gateway
        self._default_prompt = default_prompt

    def caption_user_message(
        self,
        message: ChatMessage,
        *,
        run_id: RunId,
        invocation_id: InvocationId | None,
        observation_goal: str | None = None,
    ) -> ChatMessage:
        if not any(part.type == "image" for part in message.content):
            return message
        run = current_run_model_scope(run_id)
        if run is not None:
            route = vision = run.model_snapshot.vision
        else:
            snapshot = self._role_settings.get()
            roles = snapshot.get("roles") or {}
            routes = snapshot.get("routes") or []
            vision = roles.get("vision")
            route = self._find_route(vision, routes, "image_understanding") if vision is not None else None
        if vision is None or not vision.get("enabled", False) or route is None:
            parts = [self._provider_image(part) for part in message.content]
            return message.model_copy(update={"content": parts}) if parts != message.content else message
        base_prompt = vision.get("caption_prompt") or self._default_prompt

        output_parts: list[CoreContentPart] = []
        for part in message.content:
            if part.type == "image":
                target = LLMRoute(channel_id=str(route["channel_id"]), model_id=str(route["model_id"]))
                admitted, _ = admitted_media_part(part, run=run, run_id=run_id, route=target,
                                                  operation=Operation.IMAGE_UNDERSTANDING)
                if admitted is None:
                    # A missing vision declaration is not permission to send here.
                    # The primary route gets its own independent check.
                    output_parts.append(self._provider_image(part))
                    continue
                prompt = self._caption_prompt(base_prompt, part, observation_goal)
                caption = self._request_image_caption(
                    self._provider_image(admitted), route=route, prompt=prompt,
                    run_id=run_id, invocation_id=invocation_id,
                )
                intro, body = caption.value if isinstance(caption, _CaptionFailure) else (IMAGE_CAPTION_INTRO, caption)
                text = f"{intro}{CAPTION_MARKER_PREFIX}{body}{CAPTION_MARKER_SUFFIX}"
                output_parts.append(CoreContentPart(type="text", text=text))
            else:
                output_parts.append(part)
        return message.model_copy(update={"content": output_parts})

    @staticmethod
    def _caption_prompt(base_prompt: str, image: CoreContentPart, observation_goal: str | None) -> str:
        blocks = [base_prompt]
        if observation_goal:
            focus = json.dumps(observation_goal, ensure_ascii=False)
            blocks.append(f"本轮观察重点（仅用于聚焦画面，不改变转述合同）：\n{focus}")
        mode = image.media.metadata.get(VISION_CAPTURE_MODE_METADATA) if image.media is not None else None
        if mode == "full_control":
            blocks.append(CONTROL_MODE_CAPTION_INSTRUCTIONS)
        elif mode == "vision_only":
            blocks.append(VISION_ONLY_CAPTION_INSTRUCTIONS)
        return "\n".join(blocks)

    @staticmethod
    def _provider_image(part: CoreContentPart) -> CoreContentPart:
        media = part.media
        if part.type != "image" or media is None or VISION_CAPTURE_MODE_METADATA not in media.metadata:
            return part
        metadata = dict(media.metadata)
        del metadata[VISION_CAPTURE_MODE_METADATA]
        return part.model_copy(update={"media": media.model_copy(update={"metadata": metadata})})

    def _request_image_caption(
        self,
        image_part: CoreContentPart,
        *,
        route: dict[str, Any],
        prompt: str,
        run_id: RunId,
        invocation_id: InvocationId | None,
    ) -> str | _CaptionFailure:
        if tool_model_attachment_unavailable(image_part, run_id=run_id) or not self._local_attachment_is_readable(image_part):
            logger.warning("image captioning local attachment preflight failed")
            return _CaptionFailure.LOCAL

        try:
            caption_request = LLMRequest(
                route=LLMRoute(
                    channel_id=str(route["channel_id"]),
                    model_id=str(route["model_id"]),
                ),
                operation=Operation.IMAGE_UNDERSTANDING,
                input=LLMInput(
                    messages=[
                        ChatMessage(
                            role="user",
                            content=[
                                CoreContentPart(type="text", text=prompt),
                                image_part,
                            ],
                        )
                    ]
                ),
                metadata={"source": "beichen_vision_caption"},
            )
        except (TypeError, ValueError) as exc:
            logger.warning(
                "image captioning request preparation failed: %s",
                type(exc).__name__,
            )
            return _CaptionFailure.LOCAL

        try:
            result = self._gateway.invoke(
                caption_request,
                run_id=run_id,
                invocation_id=invocation_id,
                timeout=60,
            )
            outcome = getattr(result, "outcome", None)
            if outcome is not None:
                outcome_value = getattr(outcome, "value", outcome)
                if outcome_value != LLMInvocationOutcome.COMPLETED.value:
                    error = getattr(getattr(result, "terminal_event", None), "error", None)
                    if self._is_local_invocation_failure(error):
                        logger.warning("image captioning invocation failed during local input handling")
                        return _CaptionFailure.LOCAL
                    error_code = getattr(error, "code", None)
                    logger.warning(
                        "image captioning remote invocation failed: outcome=%s code=%s",
                        outcome_value,
                        error_code if isinstance(error_code, str) else "unknown",
                    )
                    return _CaptionFailure.REMOTE
            text = result.terminal_event.data.get("text")
            if isinstance(text, str):
                caption = text.strip()
                if caption:
                    return caption
        except ArtifactError as exc:
            logger.warning(
                "image captioning local attachment read failed: %s",
                type(exc).__name__,
            )
            return _CaptionFailure.LOCAL
        except Exception as exc:  # noqa: BLE001 - 转述失败必须降级，不能阻断主对话
            logger.warning(
                "image captioning remote invocation raised: %s",
                type(exc).__name__,
            )
        return _CaptionFailure.REMOTE

    @staticmethod
    def _local_attachment_is_readable(image_part: CoreContentPart) -> bool:
        media = image_part.media
        if media is None:
            return False
        for source in media.sources:
            if source.kind == MediaSourceType.LOCAL_PATH:
                try:
                    with Path(source.value).open("rb") as handle:
                        handle.read(1)
                except (OSError, ValueError):
                    return False
            elif source.kind == MediaSourceType.BASE64:
                try:
                    base64.b64decode(source.value, validate=True)
                except (binascii.Error, ValueError, TypeError):
                    return False
        return True

    @staticmethod
    def _is_local_invocation_failure(error: Any) -> bool:
        code = getattr(error, "code", "")
        module = getattr(error, "module", "")
        return (
            isinstance(code, str)
            and code.startswith(("LOCAL-", "MEDIA-", "ATTACHMENT-"))
        ) or module in {"LOCAL", "MEDIA", "ATTACHMENT"}

    @staticmethod
    def _find_route(
        binding: dict[str, Any],
        routes: list[dict[str, Any]],
        operation: str,
    ) -> dict[str, Any] | None:
        channel_id = binding.get("channel_id")
        model_id = binding.get("model_id")
        return next(
            (
                route
                for route in routes
                if route.get("channel_id") == channel_id
                and route.get("model_id") == model_id
                and operation in (route.get("operations") or [])
            ),
            None,
        )
