"""Furnace routing policy for images already admitted by a conversation owner."""

from __future__ import annotations

from collections.abc import Iterable, Mapping
from dataclasses import dataclass
from typing import Any

from .contracts import ChatMessage, ContentPart, LLMInput, LLMRequest, LLMRoute, Operation


DEFAULT_VISION_CAPTION_PROMPT = "请直接简短描述这张图片"
IMAGE_CAPTION_INTRO = "图片已由视觉模型转述："
CAPTION_MARKER_PREFIX = "<image_caption>"
CAPTION_MARKER_SUFFIX = "</image_caption>"


@dataclass(frozen=True, slots=True)
class ChatImagePolicy:
    enabled: bool
    channel_id: str | None
    model_id: str | None
    prompt: str

    @classmethod
    def from_role(cls, vision: Mapping[str, Any] | None, *,
                  default_prompt: str = DEFAULT_VISION_CAPTION_PROMPT) -> ChatImagePolicy:
        if vision is None or vision.get("enabled", False) is False:
            return cls(False, None, None, default_prompt)
        if vision.get("enabled") is not True:
            raise ValueError("invalid vision role state")
        channel, model = vision.get("channel_id"), vision.get("model_id")
        prompt = vision.get("caption_prompt") or default_prompt
        if not isinstance(prompt, str):
            raise ValueError("invalid vision role prompt")
        # Keep enabled distinct from routable: an unavailable selection must
        # never turn into permission to send the original to the chat model.
        return cls(True, channel if isinstance(channel, str) and channel else None,
                   model if isinstance(model, str) and model else None, prompt)

    @property
    def route(self) -> LLMRoute | None:
        if self.enabled and self.channel_id is not None and self.model_id is not None:
            return LLMRoute(channel_id=self.channel_id, model_id=self.model_id)
        return None

    def registered_in(self, routes: Iterable[Mapping[str, Any]]) -> bool:
        return self.route is not None and any(
            (row.get("channel_id"), row.get("model_id")) == (self.channel_id, self.model_id)
            and Operation.IMAGE_UNDERSTANDING.value in (row.get("operations") or ())
            for row in routes
        )


def caption_request(route: LLMRoute, image: ContentPart, prompt: str, *,
                    metadata: dict[str, Any] | None = None) -> LLMRequest:
    if image.type != "image":
        raise ValueError("vision caption requires an admitted image")
    return LLMRequest(route=route, operation=Operation.IMAGE_UNDERSTANDING,
                      input=LLMInput(messages=[ChatMessage(role="user", content=[
                          ContentPart(type="text", text=prompt), image])]), metadata=metadata or {})


def caption_text(text: str, *, intro: str = IMAGE_CAPTION_INTRO) -> str:
    # A model can quote text from an image, including our literal delimiters.
    body = text.replace(CAPTION_MARKER_PREFIX, "&lt;image_caption&gt;").replace(
        CAPTION_MARKER_SUFFIX, "&lt;/image_caption&gt;")
    return f"{intro}{CAPTION_MARKER_PREFIX}{body}{CAPTION_MARKER_SUFFIX}"


def admitted_chat_images(request: LLMRequest) -> LLMRequest:
    """Only a trusted owner calls this, after validating its own image grants."""
    if request.operation == Operation.CHAT and any(
        part.type == "image" for message in request.input.messages or () for part in message.content
    ):
        return request.model_copy(update={"metadata": {**request.metadata, "beichen_allow_unadvertised_images": True}})
    return request
