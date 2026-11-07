from __future__ import annotations

import math
import shutil
import threading
import time
from pathlib import Path
from typing import Any, Callable
from uuid import uuid4

from core.llm_core import (
    LLMInput,
    LLMParameters,
    LLMRequest,
    LLMRoute,
    MediaAsset,
    MediaSource,
    MediaSourceType,
    Operation,
)

from .contracts import new_run_id
from .llm_gateway import LLMCoreGateway
from .model_roles import ModelRoleSettings, ModelRoleStatus


class SpeechServiceError(RuntimeError):
    def __init__(self, code: str, *, retryable: bool = False) -> None:
        super().__init__(code)
        self.code = code
        self.retryable = retryable


class BeichenSpeechService:
    """Single speech boundary used by native YiChen and connector adapters."""

    def __init__(
        self,
        *,
        gateway: LLMCoreGateway,
        runtime: Any,
        data_root: str | Path,
        timeout_seconds: float | None = None,
        sovits_cpu_timeout_seconds: float | None = None,
        role_settings: ModelRoleSettings | None = None,
        role_status: ModelRoleStatus | None = None,
    ) -> None:
        self._gateway = gateway
        self._runtime = runtime
        self._data_root = Path(data_root).resolve()
        self._inbox = self._data_root / "uploads" / "speech"
        self._inbox.mkdir(parents=True, exist_ok=True)
        self._timeout_seconds = max(5.0, min(45.0 if timeout_seconds is None else timeout_seconds, 120.0))
        # An explicit service limit remains a ceiling on the host's CPU-only policy.
        self._timeout_is_explicit = timeout_seconds is not None
        self._sovits_cpu_timeout_seconds = (None if sovits_cpu_timeout_seconds is None else
                                            max(5.0, min(sovits_cpu_timeout_seconds, 120.0)))
        self._role_settings = role_settings
        self._role_status = role_status
        self._invoke_locks = {"stt": threading.Lock(), "tts": threading.Lock()}

    def transcribe_file(
        self,
        source: str | Path,
        *,
        channel_id: str | None = None,
        model_id: str | None = None,
        trusted_inside_data_root: bool = False,
        cancellation_check: Callable[[], bool] | None = None,
    ) -> str:
        channel_id, model_id = self._resolve_route("stt", channel_id, model_id)
        try:
            source_path = Path(source).resolve(strict=True)
            if (
                not source_path.is_file()
                or source_path.stat().st_size > 8 * 1024 * 1024
            ):
                raise SpeechServiceError("speech.audio_invalid")
        except SpeechServiceError:
            raise
        except (OSError, RuntimeError, ValueError) as exc:
            raise SpeechServiceError("speech.audio_invalid") from exc
        if trusted_inside_data_root and not (
            source_path == self._data_root or self._data_root in source_path.parents
        ):
            raise SpeechServiceError("speech.audio_outside_data_root")
        target = self._inbox / f"stt-{uuid4().hex}.wav"
        try:
            shutil.copyfile(source_path, target)
        except OSError as exc:
            raise SpeechServiceError(
                "speech.audio_unavailable", retryable=True
            ) from exc
        try:
            media = MediaAsset(
                media_type="audio",
                filename=target.name,
                sources=[
                    MediaSource(
                        kind=MediaSourceType.LOCAL_PATH,
                        value=str(target),
                        mime_type="audio/wav",
                        temporary=True,
                    )
                ],
            )
            result = self._invoke(
                LLMRequest(
                    route=LLMRoute(channel_id=channel_id, model_id=model_id),
                    operation=Operation.SPEECH_TO_TEXT,
                    input=LLMInput(media=media),
                    metadata={"source": "beichen_speech_service"},
                ),
                role="stt",
                cancellation_check=cancellation_check,
            )
            text = result.terminal_event.data.get("text")
            if not isinstance(text, str):
                raise SpeechServiceError("speech.transcription_invalid")
            return text.strip()
        finally:
            target.unlink(missing_ok=True)

    def synthesize(
        self,
        text: str,
        *,
        channel_id: str | None = None,
        model_id: str | None = None,
        voice: str | None = None,
        audio_format: str = "wav",
        timeout_seconds: float | None = None,
        cancellation_check: Callable[[], bool] | None = None,
    ) -> MediaAsset:
        channel_id, model_id = self._resolve_route("tts", channel_id, model_id)
        normalized = text.strip()
        if (not normalized or len(normalized) > 4000 or audio_format != "wav"
                or timeout_seconds is not None and (type(timeout_seconds) not in {int, float}
                    or not math.isfinite(timeout_seconds) or timeout_seconds <= 0)):
            raise SpeechServiceError("speech.synthesis_input_invalid")
        resolved_voice = self._resolve_voice(voice, channel_id, model_id)
        result = self._invoke(
            LLMRequest(
                route=LLMRoute(channel_id=channel_id, model_id=model_id),
                operation=Operation.TEXT_TO_SPEECH,
                input=LLMInput(text=normalized),
                parameters=LLMParameters(voice=resolved_voice, audio_format="wav"),
                metadata={"source": "beichen_speech_service"},
            ),
            role="tts",
            cancellation_check=cancellation_check,
            timeout_seconds=timeout_seconds,
        )
        artifacts = result.terminal_event.artifacts
        if len(artifacts) != 1 or artifacts[0].media_type != "audio":
            raise SpeechServiceError("speech.synthesis_output_invalid")
        return artifacts[0]

    def _resolve_voice(
        self,
        voice: str | None,
        _channel_id: str,
        _model_id: str,
    ) -> str | None:
        explicit = voice.strip() if isinstance(voice, str) else ""
        if explicit:
            return self._validate_voice(explicit)
        # 音色由渠道自己控制：channel.options.voice 或模型 default_parameters.voice
        # 由各渠道适配器在调用时解析，这里不再从角色绑定中读取。
        return None

    @staticmethod
    def _validate_voice(voice: str) -> str:
        if len(voice) > 128 or any(
            ord(character) < 32 or ord(character) == 127 for character in voice
        ):
            raise SpeechServiceError("speech.voice_invalid")
        return voice

    def health(self) -> dict[str, Any]:
        snapshot = self._runtime.health_snapshot()
        stt = self._route_health("stt", snapshot)
        tts = self._route_health("tts", snapshot)
        active = next(
            (route for route in (stt, tts) if route["status"] == "ready"),
            None,
        ) or next(
            (
                route
                for route in (stt, tts)
                if route["status"] not in {"unconfigured", "disabled"}
            ),
            None,
        )
        if active is not None:
            status = str(active["status"])
            details = dict(active["details"])
        elif any(route["status"] == "disabled" for route in (stt, tts)):
            status = "disabled"
            details = {}
        else:
            status = "unconfigured"
            details = {}
        return {
            "status": status,
            "channel_id": stt["channel_id"],
            "stt_model_id": stt["model_id"],
            "tts_channel_id": tts["channel_id"],
            "tts_model_id": tts["model_id"],
            "stt_status": stt["status"],
            "tts_status": tts["status"],
            "details": details,
        }

    def _invocation_timeout_seconds(self, request: LLMRequest, role: str) -> float:
        budget = self._timeout_seconds
        if (self._sovits_cpu_timeout_seconds is None or role != "tts"
                or request.operation != Operation.TEXT_TO_SPEECH):
            return budget
        configured = getattr(self._runtime, "channels_config", None)
        channel = next((item for item in (getattr(configured, "channels", ()) or ())
                        if item.channel_id == request.route.channel_id), None)
        if (channel is None or not channel.enabled or channel.adapter != "gpt_sovits_minimal"
                or not any(model.model_id == request.route.model_id and Operation.TEXT_TO_SPEECH in model.operations
                           for model in channel.models)):
            return budget
        from core.llm_core.local_deploy.sovits_contract import effective_options
        try:
            _, options, _ = effective_options(channel, request)
        except (ValueError, TypeError):
            return budget
        if options.mode != "cpu_fp32":
            return budget
        return min(budget, self._sovits_cpu_timeout_seconds) if self._timeout_is_explicit else self._sovits_cpu_timeout_seconds

    def _invoke(
        self,
        request: LLMRequest,
        *,
        role: str,
        cancellation_check: Callable[[], bool] | None,
        timeout_seconds: float | None = None,
    ):
        started = time.monotonic()
        budget = self._invocation_timeout_seconds(request, role)
        if timeout_seconds is not None:
            budget = min(budget, timeout_seconds)
        deadline = started + budget
        status_token = (
            self._role_status.begin(
                role,
                request.operation.value,
                request.route.channel_id,
                request.route.model_id,
            )
            if self._role_status is not None
            else None
        )

        def remaining_seconds() -> float:
            if cancellation_check is not None and cancellation_check():
                raise SpeechServiceError("speech.inference_cancelled")
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError
            return remaining

        handle = None
        acquired = False
        invoke_lock = self._invoke_locks[role]
        try:
            # Queueing and submission consume the same budget as inference.
            while not acquired:
                remaining = remaining_seconds()
                acquired = invoke_lock.acquire(timeout=min(0.1, remaining))
            remaining_seconds()
            handle = self._gateway.submit(request, run_id=new_run_id())
            while True:
                remaining = remaining_seconds()
                try:
                    result = handle.wait(
                        timeout=(
                            remaining
                            if cancellation_check is None
                            else min(0.1, remaining)
                        )
                    )
                    break
                except TimeoutError:
                    continue
        except TimeoutError as exc:
            if handle is not None:
                handle.abandon(
                    code="speech.inference_timed_out",
                    message="Local speech inference exceeded its deadline.",
                )
            if status_token is not None:
                self._role_status.finish(
                    status_token,
                    succeeded=False,
                    error_code="speech.inference_timed_out",
                )
            raise SpeechServiceError(
                "speech.inference_timed_out", retryable=True
            ) from exc
        except SpeechServiceError as exc:
            if handle is not None and exc.code == "speech.inference_cancelled":
                handle.abandon(
                    code=exc.code,
                    message="Speech inference was cancelled.",
                )
            if status_token is not None:
                self._role_status.finish(
                    status_token, succeeded=False, error_code=exc.code
                )
            raise
        except Exception as exc:
            if status_token is not None:
                self._role_status.finish(
                    status_token,
                    succeeded=False,
                    error_code="speech.inference_failed",
                )
            raise SpeechServiceError(
                "speech.inference_failed", retryable=True
            ) from exc
        finally:
            if acquired:
                invoke_lock.release()
        if str(result.outcome) != "completed":
            event_error = result.terminal_event.error
            code = (
                event_error.code
                if event_error is not None
                else "speech.inference_failed"
            )
            retryable = event_error.retryable if event_error is not None else True
            if status_token is not None:
                self._role_status.finish(status_token, succeeded=False, error_code=code)
            raise SpeechServiceError(code, retryable=retryable)
        if status_token is not None:
            self._role_status.finish(status_token, succeeded=True)
        return result

    def _resolve_route(
        self,
        role: str,
        channel_id: str | None,
        model_id: str | None,
    ) -> tuple[str, str]:
        explicit_channel = channel_id.strip() if isinstance(channel_id, str) else ""
        explicit_model = model_id.strip() if isinstance(model_id, str) else ""
        binding = (
            self._role_settings.binding(role)
            if self._role_settings is not None
            else None
        )
        if binding is not None and not binding.get("enabled", True):
            raise SpeechServiceError(f"speech.{role}_disabled")
        if explicit_channel and explicit_model:
            return explicit_channel, explicit_model
        if explicit_channel or explicit_model:
            raise SpeechServiceError(f"speech.{role}_unconfigured")
        if binding is None:
            raise SpeechServiceError(f"speech.{role}_unconfigured")
        return str(binding["channel_id"]), str(binding["model_id"])

    def _route_health(
        self,
        role: str,
        snapshot: dict[str, Any],
    ) -> dict[str, Any]:
        binding = (
            self._role_settings.binding(role)
            if self._role_settings is not None
            else None
        )
        if binding is None:
            return {
                "status": "unconfigured",
                "channel_id": None,
                "model_id": None,
                "details": {},
            }
        channel_id = str(binding["channel_id"])
        model_id = str(binding["model_id"])
        if not binding.get("enabled", True):
            return {
                "status": "disabled",
                "channel_id": channel_id,
                "model_id": model_id,
                "details": {},
            }
        channel = snapshot.get("channels", {}).get(channel_id, {})
        status = str(channel.get("status", "unavailable"))
        if status in {"healthy", "ready"}:
            status = "ready"
        model = channel.get("models", {}).get(model_id, {})
        if model.get("available") is False:
            status = "unavailable"
        return {
            "status": status,
            "channel_id": channel_id,
            "model_id": model_id,
            "details": channel,
        }
