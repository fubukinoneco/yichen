from __future__ import annotations

from pathlib import Path
from typing import Any

from core.llm_core import MediaSourceType

from ..contracts import CapabilityDefinition, CapabilitySideEffect, new_attachment_id
from ..speech import BeichenSpeechService
from .provider import CapabilityRegistration, ToolExecutionContext


class _SynthesizeSpeechHandler:
    def __init__(self, service: BeichenSpeechService) -> None:
        self._service = service

    def execute(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> dict[str, Any]:
        requested_voice = arguments.get("voice")
        voice = (
            str(requested_voice).strip()
            if isinstance(requested_voice, str) and requested_voice.strip()
            else None
        )
        media = self._service.synthesize(
            str(arguments["text"]),
            voice=voice,
            timeout_seconds=60.0,
            cancellation_check=context.is_cancelled,
        )
        locators: list[dict[str, Any]] = []
        mime_type: str | None = None
        size_bytes: int | None = None
        for source in media.sources:
            mime_type = mime_type or source.mime_type
            kind = {
                MediaSourceType.LOCAL_PATH: "local_path",
                MediaSourceType.URL: "url",
                MediaSourceType.BASE64: "base64",
                MediaSourceType.PROVIDER_FILE: "provider",
            }.get(source.kind)
            if kind is None:
                continue
            locator: dict[str, Any] = {
                "kind": kind,
                "value": source.value,
                "temporary": source.temporary,
            }
            if kind == "provider":
                locator["provider"] = source.provider
            locators.append(locator)
            if kind == "local_path":
                try:
                    size_bytes = Path(source.value).stat().st_size
                except OSError:
                    pass
        if not locators:
            raise ValueError("speech.synthesis_output_unavailable")
        attachment = {
            # LLM Core asset IDs and Beichen attachment IDs are separate
            # namespaces. Never leak one contract identifier into the other.
            "attachment_id": new_attachment_id(),
            "media_type": "audio",
            "filename": media.filename,
            "mime_type": mime_type or "audio/wav",
            "size_bytes": size_bytes,
            "locators": locators,
            "metadata": media.metadata,
        }
        return {
            "status": "completed",
            "format": "wav",
            "voice": voice or "configured",
            "_response_attachments": [attachment],
        }


class SpeechCapabilityProvider:
    provider_id = "beichen.speech"

    def __init__(self, service: BeichenSpeechService) -> None:
        self._service = service

    def load(self) -> tuple[CapabilityRegistration, ...]:
        return (
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.speech.synthesize",
                    llm_name="beichen_speech_synthesize",
                    description=(
                        "合成简短中文语音，并将 WAV 音频附在当前回复中。"
                        "仅在用户明确要求发送语音或朗读时使用。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "text": {
                                "type": "string",
                                "minLength": 1,
                                "maxLength": 4000,
                            },
                            "voice": {
                                "type": "string",
                                "minLength": 1,
                                "maxLength": 128,
                            },
                        },
                        "required": ["text"],
                        "additionalProperties": False,
                    },
                    output_schema={
                        "type": "object",
                        "properties": {
                            "status": {"type": "string", "const": "completed"},
                            "format": {"type": "string", "const": "wav"},
                            "voice": {"type": "string"},
                        },
                        "required": ["status", "format", "voice"],
                        "additionalProperties": False,
                    },
                    foundational=True,
                    side_effect=CapabilitySideEffect.PROCESS,
                    timeout_seconds=60.0,
                ),
                handler=_SynthesizeSpeechHandler(self._service),
            ),
        )
