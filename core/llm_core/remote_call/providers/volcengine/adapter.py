from __future__ import annotations

import base64
import gzip
import json
import struct
import time
from io import BytesIO
from typing import Any
from uuid import uuid4
from zlib import error as ZlibError

from websockets.sync.client import connect as ws_connect

from ....contracts import (
    ErrorInfo,
    LLMRequest,
    MediaAsset,
    MediaSource,
    MediaSourceType,
    Operation,
)
from ...base import ProviderError, ProviderResult
from ..openai.adapter import OpenAIAdapter


# SAUC / TTS-V2 WebSocket 二进制帧常量
_MSG_FULL_CLIENT = 0x1
_MSG_AUDIO_ONLY_CLIENT = 0x2
_MSG_FULL_SERVER = 0x9
_MSG_AUDIO_ONLY_SERVER = 0xB
_MSG_ERROR = 0xF

_FLAG_POSITIVE_SEQUENCE = 0x1
_FLAG_NEGATIVE_SEQUENCE = 0x2
_FLAG_NEGATIVE_WITH_SEQ = 0x3
_FLAG_WITH_EVENT = 0x4

_SERIALIZATION_JSON = 0x1
_COMPRESSION_NONE = 0x0
_COMPRESSION_GZIP = 0x1

# TTS V2 客户端事件
_EVENT_START_CONNECTION = 1
_EVENT_FINISH_CONNECTION = 2
_EVENT_START_SESSION = 100
_EVENT_SESSION_CANCEL = 101
_EVENT_SESSION_FINISH = 102
_EVENT_TASK_REQUEST = 200

# TTS V2 服务端事件
_EVENT_CONNECTION_STARTED = 50
_EVENT_CONNECTION_FAILED = 51
_EVENT_CONNECTION_FINISHED = 52
_EVENT_SESSION_STARTED = 150
_EVENT_SESSION_CANCELED = 151
_EVENT_SESSION_FINISHED = 152
_EVENT_SESSION_FAILED = 153
_EVENT_TTS_RESPONSE = 352

_MAX_PAYLOAD_BYTES = 16 * 1024 * 1024


def _asr_frame(message_type: int, serialization: int, sequence: int, payload: bytes) -> bytes:
    compressed = gzip.compress(payload, mtime=0)
    flags = _FLAG_NEGATIVE_WITH_SEQ if sequence < 0 else _FLAG_POSITIVE_SEQUENCE
    header = bytes((0x11, (message_type << 4) | flags, (serialization << 4) | _COMPRESSION_GZIP, 0))
    return header + struct.pack(">iI", sequence, len(compressed)) + compressed


def _tts_event_frame(event: int, payload: bytes, session_id: str | None = None) -> bytes:
    header = bytes(
        (
            0x11,
            (_MSG_FULL_CLIENT << 4) | _FLAG_WITH_EVENT,
            (_SERIALIZATION_JSON << 4) | _COMPRESSION_NONE,
            0x00,
        )
    )
    frame = header + struct.pack(">i", event)
    if session_id is not None:
        encoded = session_id.encode("utf-8")
        frame += struct.pack(">I", len(encoded)) + encoded
    return frame + struct.pack(">I", len(payload)) + payload


def _parse_server_frame(data: bytes) -> dict[str, Any]:
    if len(data) < 8:
        raise ValueError("websocket frame too short")
    header_units = data[0] & 0x0F
    if header_units <= 0:
        raise ValueError("invalid websocket frame header")
    header_size = header_units * 4
    if len(data) < header_size:
        raise ValueError("incomplete websocket frame header")
    message_type = (data[1] >> 4) & 0x0F
    flags = data[1] & 0x0F
    serialization = (data[2] >> 4) & 0x0F
    compression = data[2] & 0x0F
    offset = header_size
    event: int | None = None
    session_id: str | None = None
    connect_id: str | None = None
    error_code: int | None = None

    sequence = None
    if flags & _FLAG_POSITIVE_SEQUENCE:
        if len(data) < offset + 4:
            raise ValueError("missing websocket sequence")
        sequence = struct.unpack(">i", data[offset : offset + 4])[0]
        offset += 4
    if flags & _FLAG_WITH_EVENT:
        if len(data) < offset + 4:
            raise ValueError("missing websocket event")
        event = struct.unpack(">i", data[offset : offset + 4])[0]
        offset += 4
        if event not in {
            _EVENT_START_CONNECTION,
            _EVENT_FINISH_CONNECTION,
            _EVENT_CONNECTION_STARTED,
            _EVENT_CONNECTION_FAILED,
            _EVENT_CONNECTION_FINISHED,
        }:
            if len(data) < offset + 4:
                raise ValueError("missing session id length")
            size = struct.unpack(">I", data[offset : offset + 4])[0]
            offset += 4
            if size > 0:
                if len(data) < offset + size:
                    raise ValueError("incomplete session id")
                session_id = data[offset : offset + size].decode("utf-8")
                offset += size
        if event in {
            _EVENT_CONNECTION_STARTED,
            _EVENT_CONNECTION_FAILED,
            _EVENT_CONNECTION_FINISHED,
        }:
            if len(data) < offset + 4:
                raise ValueError("missing connect id length")
            size = struct.unpack(">I", data[offset : offset + 4])[0]
            offset += 4
            if size > 0:
                if len(data) < offset + size:
                    raise ValueError("incomplete connect id")
                connect_id = data[offset : offset + size].decode("utf-8")
                offset += size
    if message_type == _MSG_ERROR:
        if len(data) < offset + 4:
            raise ValueError("missing websocket error code")
        error_code = struct.unpack(">I", data[offset : offset + 4])[0]
        offset += 4
    if len(data) < offset + 4:
        raise ValueError("missing payload size")
    payload_size = struct.unpack(">I", data[offset : offset + 4])[0]
    offset += 4
    if payload_size > _MAX_PAYLOAD_BYTES or len(data) < offset + payload_size:
        raise ValueError("invalid websocket payload size")
    payload = data[offset : offset + payload_size]
    if compression == _COMPRESSION_GZIP:
        try:
            with gzip.GzipFile(fileobj=BytesIO(payload)) as stream:
                payload = stream.read(_MAX_PAYLOAD_BYTES + 1)
        except (OSError, EOFError, ZlibError) as error:
            raise ValueError("invalid websocket gzip payload") from error
        if len(payload) > _MAX_PAYLOAD_BYTES:
            raise ValueError("invalid websocket payload size")
    elif compression != _COMPRESSION_NONE:
        raise ValueError("unsupported websocket compression")
    return {
        "message_type": message_type,
        "flags": flags,
        "sequence": sequence,
        "serialization": serialization,
        "compression": compression,
        "event": event,
        "session_id": session_id,
        "connect_id": connect_id,
        "error_code": error_code,
        "payload": payload,
    }


class VolcengineAdapter(OpenAIAdapter):
    """火山方舟渠道：OpenAI 兼容对话/视觉/向量 + 豆包语音 WebSocket TTS/STT。"""

    provider_id = "volcengine"

    def __init__(self, channel, runtime, artifacts) -> None:
        super().__init__(channel, runtime, artifacts)
        options = channel.options or {}
        channel_base_url = str(channel.base_url or "").strip()
        self._tts_ws_url = str(
            options.get("tts_ws_url")
            or (
                channel_base_url
                if channel_base_url.startswith("wss://")
                else ""
            )
            or "wss://openspeech.bytedance.com/api/v3/plan/tts/bidirection"
        )
        self._stt_ws_url = str(
            options.get("stt_ws_url")
            or (
                channel_base_url
                if channel_base_url.startswith("wss://")
                else ""
            )
            or "wss://openspeech.bytedance.com/api/v3/plan/sauc/bigmodel_async"
        )
        self._resource_id = str(options.get("resource_id") or "seed-tts-2.0")
        self._stt_resource_id = str(
            options.get("stt_resource_id") or "volc.seedasr.sauc.duration"
        )
        self._tts_format = str(options.get("tts_format") or "pcm")
        self._tts_sample_rate = int(options.get("tts_sample_rate") or 24000)
        self._app_id = str(options.get("app_id") or "")

    def execute(
        self,
        request: LLMRequest,
        progress=None,
        resume_state=None,
    ) -> ProviderResult:
        self._require_key()
        if request.operation == Operation.IMAGE_UNDERSTANDING:
            return self._chat(request)
        if request.operation == Operation.TEXT_TO_SPEECH:
            return self._volc_tts(request)
        if request.operation == Operation.SPEECH_TO_TEXT:
            return self._volc_stt(request)
        return super().execute(request, progress, resume_state)

    def _ws_headers(self, resource_id: str) -> dict[str, str]:
        key = self._api_key()
        connect_id = uuid4().hex
        headers: dict[str, str] = {
            "Authorization": f"Bearer {key}",
            "X-Api-Key": key,
            "X-Api-Resource-Id": resource_id,
            "Resource-Id": resource_id,
            "X-Api-Connect-Id": connect_id,
            "X-Api-Request-Id": connect_id,
            "X-Api-Sequence": "-1",
        }
        if self._app_id:
            headers["X-Api-App-Id"] = self._app_id
        return headers

    def _volc_tts(self, request: LLMRequest) -> ProviderResult:
        model = self._model(request)
        defaults = model.default_parameters or {}
        text = (request.input.text or "").strip()
        if not text:
            raise ProviderError(
                ErrorInfo(
                    code="MSG-002",
                    module="MSG",
                    message="Volcengine TTS requires text input.",
                )
            )
        voice = (
            request.parameters.voice
            or self._channel_options().get("voice")
            or defaults.get("voice")
        )
        if not voice:
            raise ProviderError(
                ErrorInfo(
                    code="MSG-002",
                    module="MSG",
                    message="Volcengine TTS requires a voice; set the channel 默认音色 or model default_parameters. "
                    "请使用火山官方文档中的音色名（seed-tts-2.0），不能使用本地 speaker-* 音色。",
                )
            )
        requested_format = request.parameters.audio_format or defaults.get(
            "audio_format", "wav"
        )
        # 流式返回不适合直接拼 wav 头，统一按 pcm 取回并自行封装 wav。
        wire_format = "pcm"
        if requested_format not in {"wav", "pcm"}:
            wire_format = str(requested_format)
        sample_rate = int(
            self._channel_options().get("tts_sample_rate")
            or defaults.get("sample_rate")
            or self._tts_sample_rate
        )
        session_id = uuid4().hex[:12]
        uid = self._channel_options().get("user_id") or "yichen-beichen"
        connect_id = uuid4().hex
        headers = self._ws_headers(self._resource_id)
        headers["X-Api-Connect-Id"] = connect_id

        with ws_connect(
            self._tts_ws_url,
            additional_headers=headers,
            close_timeout=5,
            open_timeout=15,
        ) as connection:
            self._tts_send(
                connection,
                _EVENT_START_CONNECTION,
                json.dumps({"namespace": "BidirectionalTTS"}).encode("utf-8"),
            )
            self._tts_wait_event(connection, {_EVENT_CONNECTION_STARTED}, _EVENT_CONNECTION_FAILED)

            req_params: dict[str, Any] = {
                "speaker": str(voice),
                "audio_params": {
                    "format": wire_format,
                    "sample_rate": sample_rate,
                },
            }
            tts_model = self._channel_options().get("tts_model")
            if tts_model:
                req_params["model"] = str(tts_model)
            start_payload = {
                "user": {"uid": uid},
                "event": _EVENT_START_SESSION,
                "req_params": req_params,
            }
            self._tts_send(
                connection,
                _EVENT_START_SESSION,
                json.dumps(start_payload).encode("utf-8"),
                session_id=session_id,
            )
            self._tts_wait_event(
                connection,
                {_EVENT_SESSION_STARTED},
                {_EVENT_SESSION_FAILED, _EVENT_CONNECTION_FAILED},
            )

            task_payload = {
                "user": {"uid": uid},
                "event": _EVENT_TASK_REQUEST,
                "req_params": {"text": text},
            }
            self._tts_send(
                connection,
                _EVENT_TASK_REQUEST,
                json.dumps(task_payload).encode("utf-8"),
                session_id=session_id,
            )
            self._tts_send(
                connection,
                _EVENT_SESSION_FINISH,
                b"{}",
                session_id=session_id,
            )

            audio = bytearray()
            deadline = time.monotonic() + max(
                30.0,
                min(120.0, float(self.runtime.retry.timeout_seconds)),
            )
            while time.monotonic() < deadline:
                frame = self._recv_ws_frame(connection, deadline - time.monotonic())
                message_type = frame["message_type"]
                event = frame["event"]
                if message_type == _MSG_ERROR or event == _EVENT_SESSION_FAILED:
                    raise self._ws_provider_error(frame)
                if message_type == _MSG_AUDIO_ONLY_SERVER:
                    audio.extend(frame["payload"])
                    continue
                if event == _EVENT_TTS_RESPONSE:
                    chunk = self._tts_payload_audio(frame["payload"])
                    if chunk:
                        audio.extend(chunk)
                    continue
                if event == _EVENT_SESSION_FINISHED or event == _EVENT_SESSION_CANCELED:
                    break
                if event == _EVENT_CONNECTION_FINISHED:
                    break
            else:
                raise ProviderError(
                    ErrorInfo(
                        code="REMOTE-006",
                        module="REMOTE",
                        message="Volcengine TTS timed out waiting for audio.",
                        retryable=True,
                    )
                )
            try:
                self._tts_send(connection, _EVENT_FINISH_CONNECTION, b"{}")
            except Exception:
                pass

        if not audio:
            raise ProviderError(
                ErrorInfo(
                    code="REMOTE-006",
                    module="REMOTE",
                    message="Volcengine TTS returned no audio.",
                    retryable=True,
                )
            )
        payload = bytes(audio)
        mime_type = "audio/mpeg"
        filename = "speech.mp3"
        if requested_format == "wav" or wire_format == "pcm":
            payload = _wrap_wav(payload, sample_rate)
            mime_type = "audio/wav"
            filename = "speech.wav"
        elif wire_format == "ogg_opus":
            mime_type = "audio/ogg"
            filename = "speech.ogg"
        artifact = MediaAsset(
            media_type="audio",
            sources=[
                MediaSource(
                    kind=MediaSourceType.BASE64,
                    value=base64.b64encode(payload).decode("ascii"),
                    mime_type=mime_type,
                )
            ],
            filename=filename,
        )
        return ProviderResult(artifacts=self._materialize([artifact], request))

    def _volc_stt(self, request: LLMRequest) -> ProviderResult:
        media = request.input.media
        assert media is not None
        content, _, _ = self.artifacts.read_bytes(media)
        uid = self._channel_options().get("user_id") or "yichen-beichen"
        headers = self._ws_headers(self._stt_resource_id)
        params = dict(request.parameters.provider_options)
        language = params.get("language") or "zh-CN"
        audio_config = {
            "format": "wav",
            "rate": 16000,
            "channel": 1,
            "bits": 16,
            "language": language,
        }
        request_config = {
            "model_name": "bigmodel",
            "show_utterances": True,
            "result_type": "single",
            "enable_itn": True,
            "enable_punc": True,
            "enable_ddc": False,
        }
        start_payload = {
            "user": {"uid": uid},
            "audio": audio_config,
            "request": request_config,
        }
        start_frame = _asr_frame(
            _MSG_FULL_CLIENT,
            _SERIALIZATION_JSON,
            1,
            json.dumps(start_payload).encode("utf-8"),
        )
        with ws_connect(
            self._stt_ws_url,
            additional_headers=headers,
            close_timeout=5,
            open_timeout=15,
        ) as connection:
            deadline = time.monotonic() + max(
                30.0,
                min(120.0, float(self.runtime.retry.timeout_seconds)),
            )
            connection.send(start_frame)
            ack = self._recv_ws_frame(connection, deadline - time.monotonic())
            if ack["message_type"] == _MSG_ERROR:
                raise self._ws_provider_error(ack)
            if ack["message_type"] != _MSG_FULL_SERVER or ack["flags"] & _FLAG_NEGATIVE_SEQUENCE:
                raise ProviderError(ErrorInfo(code="REMOTE-004", module="REMOTE",
                    message="Volcengine STT did not acknowledge the audio stream."))
            if ack["payload"]:
                self._asr_payload(ack)

            # Each packet carries roughly 200 ms of the fixed 16 kHz mono PCM stream.
            chunk_size = 6400
            for seq, offset in enumerate(range(0, max(1, len(content)), chunk_size), start=2):
                last = offset + chunk_size >= len(content)
                connection.send(_asr_frame(_MSG_AUDIO_ONLY_CLIENT, 0, -seq if last else seq,
                                           content[offset : offset + chunk_size]))
            final_text = ""
            while time.monotonic() < deadline:
                frame = self._recv_ws_frame(connection, deadline - time.monotonic())
                message_type = frame["message_type"]
                if message_type == _MSG_ERROR:
                    raise self._ws_provider_error(frame)
                if message_type != _MSG_FULL_SERVER:
                    continue
                last = bool(frame["flags"] & _FLAG_NEGATIVE_SEQUENCE)
                payload = self._asr_payload(frame, required=last)
                result = None if payload is None else payload.get("result")
                if isinstance(result, dict) and isinstance(result.get("text"), str) and result["text"]:
                    final_text = result["text"]
                if last:
                    break
            else:
                raise ProviderError(
                    ErrorInfo(
                        code="REMOTE-006",
                        module="REMOTE",
                        message="Volcengine STT timed out waiting for a final result.",
                        retryable=True,
                    )
                )
        return ProviderResult(data={"text": final_text, "provider": "volcengine"})

    @staticmethod
    def _asr_payload(frame: dict[str, Any], *, required: bool = True) -> dict[str, Any] | None:
        try:
            payload = json.loads(frame["payload"])
            if not isinstance(payload, dict):
                raise ValueError("expected a response object")
        except (ValueError, RecursionError) as error:
            if not required:
                return None
            raise ProviderError(ErrorInfo(code="REMOTE-004", module="REMOTE",
                message="Volcengine STT returned an invalid response.")) from error
        if (payload.get("code") or 0) not in (0, 20000000):
            raise ProviderError(ErrorInfo(code="REMOTE-004", module="REMOTE",
                message=str(payload.get("message") or "Volcengine STT failed"),
                retryable=True, details={"provider_error": payload}))
        return payload

    def _tts_send(
        self,
        connection,
        event: int,
        payload: bytes,
        *,
        session_id: str | None = None,
    ) -> None:
        connection.send(_tts_event_frame(event, payload, session_id))

    def _tts_wait_event(
        self,
        connection,
        accepted: set[int],
        failed: set[int],
    ) -> None:
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            frame = self._recv_ws_frame(connection, deadline - time.monotonic())
            if frame["message_type"] == _MSG_ERROR or frame["event"] in failed:
                raise self._ws_provider_error(frame)
            if frame["event"] in accepted:
                return
        raise ProviderError(
            ErrorInfo(
                code="REMOTE-006",
                module="REMOTE",
                message="Volcengine TTS lifecycle event timed out.",
                retryable=True,
            )
        )

    @staticmethod
    def _recv_ws_frame(connection, timeout: float) -> dict[str, Any]:
        data = connection.recv(timeout=max(0.1, timeout))
        if isinstance(data, str):
            raise ProviderError(
                ErrorInfo(
                    code="REMOTE-004",
                    module="REMOTE",
                    message="Volcengine speech websocket returned text instead of a binary frame: "
                    + data[:300],
                )
            )
        try:
            return _parse_server_frame(bytes(data))
        except ValueError as exc:
            raise ProviderError(
                ErrorInfo(
                    code="REMOTE-004",
                    module="REMOTE",
                    message=f"Volcengine speech websocket frame is invalid: {exc}",
                )
            ) from exc

    @staticmethod
    def _tts_payload_audio(payload: bytes) -> bytes:
        if not payload:
            return b""
        try:
            value = json.loads(payload.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError):
            return b""
        encoded = value.get("data") if isinstance(value, dict) else None
        if not isinstance(encoded, str) or not encoded:
            return b""
        try:
            return base64.b64decode(encoded)
        except (ValueError, TypeError):
            return b""

    def _ws_provider_error(self, frame: dict[str, Any]) -> ProviderError:
        message = "volcengine speech websocket error"
        details: dict[str, Any] = {
            "message_type": frame["message_type"],
            "event": frame["event"],
            "error_code": frame["error_code"],
        }
        payload = frame["payload"]
        if payload:
            try:
                parsed = json.loads(payload.decode("utf-8"))
                if isinstance(parsed, dict):
                    message = str(parsed.get("message") or message)
                    details["provider_error"] = parsed
            except (UnicodeDecodeError, json.JSONDecodeError):
                message = payload[:300].decode("utf-8", errors="replace")
        return ProviderError(
            ErrorInfo(
                code="REMOTE-004",
                module="REMOTE",
                message=message,
                retryable=True,
                details=details,
            )
        )

    def _channel_options(self) -> dict[str, Any]:
        return dict(self.channel.options or {})

    def _api_key(self) -> str:
        return self._credential_value(required=True) or ""


def _wrap_wav(pcm: bytes, sample_rate: int) -> bytes:
    channels = 1
    bits = 16
    block_align = channels * bits // 8
    byte_rate = sample_rate * block_align
    data_size = len(pcm)
    header = b"RIFF" + struct.pack("<I", 36 + data_size) + b"WAVE"
    header += b"fmt " + struct.pack("<IHHIIHH", 16, 1, channels, sample_rate, byte_rate, block_align, bits)
    header += b"data" + struct.pack("<I", data_size)
    return header + pcm
