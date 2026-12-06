from __future__ import annotations

import io
import re
import threading
import time
import wave
from pathlib import Path
from typing import Any
from uuid import uuid4

from ..contracts import (
    ErrorInfo,
    LLMRequest,
    MediaAsset,
    MediaSource,
    MediaSourceType,
    Operation,
)
from ..remote_call.base import ProviderAdapter, ProviderError, ProviderResult


_SENSEVOICE_MARKUP = re.compile(r"<\|[^|>]+\|>")
_MAX_AUDIO_SECONDS = 180


class LocalSpeechAdapter(ProviderAdapter):
    """Lazy, CPU-only Chinese speech models hosted by Xinghe Forge."""

    provider_id = "local_speech"
    operations = frozenset({Operation.SPEECH_TO_TEXT, Operation.TEXT_TO_SPEECH})

    def __init__(self, channel, runtime, artifacts, *, model_asset_root: Path | None = None) -> None:
        super().__init__(channel, runtime, artifacts)
        options = channel.options
        configured_root = str(options.get("model_root") or "").strip()
        self._model_root = (
            Path(configured_root).expanduser().resolve()
            if configured_root
            else (
                model_asset_root / "models" if model_asset_root is not None
                else Path(__file__).with_name("models").resolve()
            )
        )
        self._stt_root = self._model_root / "sensevoice-zh-int8"
        self._tts_root = self._model_root / "vits-aishell3-zh-int8"
        self._num_threads = max(1, min(int(options.get("num_threads", 1)), 4))
        self._idle_unload_seconds = max(
            30.0, min(float(options.get("idle_unload_seconds", 300)), 3600.0)
        )
        self._lock = threading.RLock()
        self._inference_lock = threading.Lock()
        self._executing = False
        self._reset_requested = threading.Event()
        self._recognizer: Any | None = None
        self._tts: Any | None = None
        self._last_used_monotonic: float | None = None
        self._runtime_error: str | None = None
        self._idle_timer: threading.Timer | None = None
        self._idle_generation = 0

    def execute(
        self,
        request: LLMRequest,
        progress=None,
        resume_state=None,
    ) -> ProviderResult:
        del progress, resume_state
        if not self._inference_lock.acquire(blocking=False):
            raise self._error(
                "LOCAL-SPEECH-006",
                "a previous local speech inference is still running",
                retryable=True,
            )
        try:
            with self._lock:
                if self._reset_requested.is_set():
                    self._clear_models_locked()
                self._cancel_idle_timer_locked()
                self._unload_if_idle()
                self._executing = True
            try:
                if request.operation == Operation.SPEECH_TO_TEXT:
                    result = self._transcribe(request)
                elif request.operation == Operation.TEXT_TO_SPEECH:
                    result = self._synthesize(request)
                else:
                    raise self._error(
                        "LOCAL-SPEECH-005",
                        f"unsupported local speech operation: {request.operation}",
                    )
            finally:
                with self._lock:
                    self._executing = False
                    if self._reset_requested.is_set():
                        self._clear_models_locked()
                    else:
                        self._last_used_monotonic = time.monotonic()
                        self._schedule_idle_unload_locked()
            return result
        finally:
            self._inference_lock.release()

    def reconnect(self) -> None:
        self.close()

    def close(self) -> None:
        # Native inference cannot be interrupted safely. Retire its models when
        # it returns rather than making task cancellation wait for that return.
        with self._lock:
            self._reset_requested.set()
            if not self._executing:
                self._clear_models_locked()

    def _clear_models_locked(self) -> None:
        self._cancel_idle_timer_locked()
        self._recognizer = None
        self._tts = None
        self._last_used_monotonic = None
        self._reset_requested.clear()

    def health(self) -> dict[str, Any]:
        with self._lock:
            if not self._executing:
                self._unload_if_idle()
            runtime_available = self._runtime_available()
            stt_missing = self._missing_stt_files()
            tts_missing = self._missing_tts_files()
            if not runtime_available:
                status = "runtime_missing"
            elif stt_missing or tts_missing:
                status = "model_missing"
            else:
                status = "ready"
            return {
                "provider_id": self.provider_id,
                "channel_id": self.channel.channel_id,
                "status": status,
                "runtime": "sherpa-onnx",
                "runtime_error": self._runtime_error,
                "models": {
                    "sensevoice_zh_int8": {
                        "available": runtime_available and not stt_missing,
                        "loaded": self._recognizer is not None,
                        "missing_files": stt_missing,
                    },
                    "vits_aishell3_zh_int8": {
                        "available": runtime_available and not tts_missing,
                        "loaded": self._tts is not None,
                        "missing_files": tts_missing,
                        "speaker_count": 174,
                    },
                },
                "num_threads": self._num_threads,
                "inference_running": self._executing,
                "reset_pending": self._reset_requested.is_set(),
                "idle_unload_seconds": self._idle_unload_seconds,
            }

    def _transcribe(self, request: LLMRequest) -> ProviderResult:
        if request.input.media is None:
            raise self._error("LOCAL-SPEECH-003", "audio input is required")
        sherpa_onnx, np = self._ensure_runtime()
        self._require_files(self._missing_stt_files(), "sensevoice_zh_int8")
        try:
            audio, _, _ = self.artifacts.read_bytes(request.input.media)
            samples, sample_rate = _decode_pcm_wave(audio, np)
            if self._recognizer is None:
                self._recognizer = sherpa_onnx.OfflineRecognizer.from_sense_voice(
                    model=str(self._stt_root / "model.int8.onnx"),
                    tokens=str(self._stt_root / "tokens.txt"),
                    num_threads=self._num_threads,
                    language="zh",
                    use_itn=True,
                )
            stream = self._recognizer.create_stream()
            stream.accept_waveform(sample_rate, samples)
            self._recognizer.decode_stream(stream)
            text = _SENSEVOICE_MARKUP.sub("", str(stream.result.text)).strip()
            return ProviderResult(
                data={
                    "text": text,
                    "language": "zh-CN",
                    "model": "sensevoice_zh_int8",
                }
            )
        except ProviderError:
            raise
        except (ValueError, wave.Error) as exc:
            raise self._error("LOCAL-SPEECH-003", str(exc)) from exc
        except Exception as exc:
            raise self._error(
                "LOCAL-SPEECH-004",
                "local speech recognition failed",
                retryable=True,
                details={"exception_type": type(exc).__name__},
            ) from exc

    def _synthesize(self, request: LLMRequest) -> ProviderResult:
        text = (request.input.text or "").strip()
        if not text or len(text) > 4000:
            raise self._error(
                "LOCAL-SPEECH-003", "TTS text must contain 1 to 4000 characters"
            )
        sherpa_onnx, np = self._ensure_runtime()
        self._require_files(self._missing_tts_files(), "vits_aishell3_zh_int8")
        try:
            if self._tts is None:
                vits = sherpa_onnx.OfflineTtsVitsModelConfig(
                    model=str(self._tts_root / "model.int8.onnx"),
                    lexicon=str(self._tts_root / "lexicon.txt"),
                    tokens=str(self._tts_root / "tokens.txt"),
                )
                model = sherpa_onnx.OfflineTtsModelConfig(
                    vits=vits,
                    num_threads=self._num_threads,
                    provider="cpu",
                )
                rules = ",".join(
                    str(self._tts_root / name)
                    for name in ("phone.fst", "date.fst", "number.fst")
                )
                self._tts = sherpa_onnx.OfflineTts(
                    sherpa_onnx.OfflineTtsConfig(model=model, rule_fsts=rules)
                )
            voice = request.parameters.voice
            if not voice:
                voice = self.channel.options.get("voice") or ""
            if not voice:
                for model in self.channel.models or []:
                    if getattr(model, "model_id", None) == request.route.model_id:
                        voice = (
                            getattr(model, "default_parameters", None) or {}
                        ).get("voice") or ""
                        break
            speaker_id = _speaker_id(voice)
            speed = float(request.parameters.provider_options.get("speed", 1.0))
            speed = max(0.5, min(speed, 2.0))
            generated = self._tts.generate(text, sid=speaker_id, speed=speed)
            samples = np.asarray(generated.samples, dtype=np.float32)
            if samples.size == 0:
                raise RuntimeError("TTS generated no samples")
            target = self.artifacts.artifact_dir / f"speech-{uuid4().hex}.wav"
            _write_pcm_wave(target, samples, int(generated.sample_rate), np)
            self.artifacts.mark_temporary_output(target)
            return ProviderResult(
                data={
                    "model": "vits_aishell3_zh_int8",
                    "voice": f"speaker-{speaker_id}",
                    "sample_rate": int(generated.sample_rate),
                },
                artifacts=[
                    MediaAsset(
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
                        metadata={
                            "model": "vits_aishell3_zh_int8",
                            "speaker_id": speaker_id,
                        },
                    )
                ],
            )
        except ProviderError:
            raise
        except Exception as exc:
            raise self._error(
                "LOCAL-SPEECH-004",
                "local speech synthesis failed",
                retryable=True,
                details={"exception_type": type(exc).__name__},
            ) from exc

    def _ensure_runtime(self) -> tuple[Any, Any]:
        try:
            import numpy as np
            import sherpa_onnx
        except (ImportError, OSError) as exc:
            self._runtime_error = type(exc).__name__
            raise self._error(
                "LOCAL-SPEECH-001",
                "sherpa-onnx runtime is unavailable; reinstall the Beichen runtime",
                details={"exception_type": type(exc).__name__},
            ) from exc
        self._runtime_error = None
        return sherpa_onnx, np

    def _runtime_available(self) -> bool:
        try:
            import sherpa_onnx  # noqa: F401
        except (ImportError, OSError) as exc:
            self._runtime_error = type(exc).__name__
            return False
        self._runtime_error = None
        return True

    def _missing_stt_files(self) -> list[str]:
        return self._missing(self._stt_root, ("model.int8.onnx", "tokens.txt"))

    def _missing_tts_files(self) -> list[str]:
        return self._missing(
            self._tts_root,
            (
                "model.int8.onnx",
                "tokens.txt",
                "lexicon.txt",
                "phone.fst",
                "date.fst",
                "number.fst",
            ),
        )

    @staticmethod
    def _missing(root: Path, filenames: tuple[str, ...]) -> list[str]:
        return [name for name in filenames if not (root / name).is_file()]

    def _require_files(self, missing: list[str], model_id: str) -> None:
        if missing:
            raise self._error(
                "LOCAL-SPEECH-002",
                f"local speech model is not installed: {model_id}",
                details={"model_id": model_id, "missing_files": missing},
            )

    def _unload_if_idle(self) -> None:
        last_used = self._last_used_monotonic
        if last_used is None:
            return
        if time.monotonic() - last_used >= self._idle_unload_seconds:
            self._recognizer = None
            self._tts = None
            self._last_used_monotonic = None
            self._cancel_idle_timer_locked()

    def _schedule_idle_unload_locked(self) -> None:
        if self._recognizer is None and self._tts is None:
            return
        self._cancel_idle_timer_locked()
        last_used = self._last_used_monotonic
        if last_used is None:
            return
        generation = self._idle_generation
        timer = threading.Timer(
            self._idle_unload_seconds,
            self._idle_timeout,
            args=(generation, last_used),
        )
        timer.name = f"local-speech-idle-{self.channel.channel_id}"
        timer.daemon = True
        self._idle_timer = timer
        timer.start()

    def _cancel_idle_timer_locked(self) -> None:
        self._idle_generation += 1
        timer = self._idle_timer
        self._idle_timer = None
        if timer is not None:
            timer.cancel()

    def _idle_timeout(self, generation: int, last_used: float) -> None:
        with self._lock:
            if (
                generation != self._idle_generation
                or self._last_used_monotonic != last_used
            ):
                return
            elapsed = time.monotonic() - last_used
            if elapsed < self._idle_unload_seconds:
                timer = threading.Timer(
                    self._idle_unload_seconds - elapsed,
                    self._idle_timeout,
                    args=(generation, last_used),
                )
                timer.name = f"local-speech-idle-{self.channel.channel_id}"
                timer.daemon = True
                self._idle_timer = timer
                timer.start()
                return
            self._recognizer = None
            self._tts = None
            self._last_used_monotonic = None
            self._idle_timer = None
            self._idle_generation += 1

    @staticmethod
    def _error(
        code: str,
        message: str,
        *,
        retryable: bool = False,
        details: dict[str, Any] | None = None,
    ) -> ProviderError:
        return ProviderError(
            ErrorInfo(
                code=code,
                module="LOCAL_SPEECH",
                message=message,
                retryable=retryable,
                details=details or {},
            )
        )


def _speaker_id(value: str | None) -> int:
    normalized = (value or "speaker-66").strip().lower()
    if normalized.startswith("speaker-"):
        normalized = normalized.removeprefix("speaker-")
    try:
        speaker_id = int(normalized)
    except ValueError as exc:
        raise ValueError("voice must be speaker-0 through speaker-173") from exc
    if not 0 <= speaker_id <= 173:
        raise ValueError("voice must be speaker-0 through speaker-173")
    return speaker_id


def _decode_pcm_wave(payload: bytes, np: Any) -> tuple[Any, int]:
    with wave.open(io.BytesIO(payload), "rb") as source:
        if source.getcomptype() != "NONE":
            raise ValueError("audio must be an uncompressed PCM WAV file")
        channels = source.getnchannels()
        sample_width = source.getsampwidth()
        sample_rate = source.getframerate()
        frame_count = source.getnframes()
        if not 1 <= channels <= 2 or sample_width not in {1, 2, 4}:
            raise ValueError("audio must use mono/stereo 8, 16, or 32-bit PCM")
        if not 8000 <= sample_rate <= 96000:
            raise ValueError("audio sample rate is unsupported")
        if frame_count <= 0 or frame_count > sample_rate * _MAX_AUDIO_SECONDS:
            raise ValueError(f"audio duration must be 0 to {_MAX_AUDIO_SECONDS} seconds")
        raw = source.readframes(frame_count)
    if sample_width == 1:
        samples = (np.frombuffer(raw, dtype=np.uint8).astype(np.float32) - 128.0) / 128.0
    elif sample_width == 2:
        samples = np.frombuffer(raw, dtype="<i2").astype(np.float32) / 32768.0
    else:
        samples = np.frombuffer(raw, dtype="<i4").astype(np.float32) / 2147483648.0
    if channels == 2:
        samples = samples.reshape((-1, 2)).mean(axis=1)
    if sample_rate != 16000:
        target_count = max(1, round(samples.size * 16000 / sample_rate))
        source_points = np.linspace(0.0, 1.0, num=samples.size, endpoint=False)
        target_points = np.linspace(0.0, 1.0, num=target_count, endpoint=False)
        samples = np.interp(target_points, source_points, samples).astype(np.float32)
        sample_rate = 16000
    return np.ascontiguousarray(samples, dtype=np.float32), sample_rate


def _write_pcm_wave(path: Path, samples: Any, sample_rate: int, np: Any) -> None:
    if not 8000 <= sample_rate <= 96000:
        raise ValueError("generated sample rate is invalid")
    pcm = (np.clip(samples, -1.0, 1.0) * 32767.0).astype("<i2")
    with wave.open(str(path), "wb") as target:
        target.setnchannels(1)
        target.setsampwidth(2)
        target.setframerate(sample_rate)
        target.writeframes(pcm.tobytes())
