from __future__ import annotations

import asyncio
import base64
import hashlib
import ipaddress
import json
import mimetypes
import os
import re
import threading
import time
from collections.abc import Callable
from concurrent.futures import CancelledError as FutureCancelledError
from concurrent.futures import TimeoutError as FutureTimeoutError
from dataclasses import dataclass, field
from itertools import islice
from pathlib import Path
from typing import TYPE_CHECKING, Any
from urllib.parse import parse_qs, urlparse
from uuid import uuid4

from ..bounded_call import BlockingCallBusy, BoundedBlockingCall
from ..contracts import (
    AssetRef,
    AttachmentContentPart,
    AttachmentLocator,
    AttachmentLocatorKind,
    AttachmentMediaType,
    AttachmentReference,
    ContentPart,
    EventType,
    HubResponse,
    HubRunStatus,
    InboundEvent,
    InteractionDecision,
    InteractionKind,
    InteractionInputModality,
    InteractionResponsePayload,
    MentionContentPart,
    MessagePayload,
    OutputDeliveryModality,
    PayloadPart,
    PayloadPartType,
    ReferenceContentPart,
    ResponseDelivery,
    ResponseDeliveryStatus,
    StandardInformation,
    StructuredContentPart,
    SubmissionResult,
    SystemEventPayload,
    TextContentPart,
    utc_now,
)
from ..contracts.connector import ReplyDecisionReason
from ..contracts.run import TERMINAL_STATUSES
from ..errors import HUB_INTERACTION_EXPIRED, HUB_INTERACTION_MISMATCH, HubRuntimeError
from ..interaction_answers import parse_confirmation_reply, resolve_input_reply
from ..public_media import PUBLIC_MEDIA_ATTACHMENT, PUBLIC_MEDIA_FORMATS
from ..speech import (
    SOVITS_DELIVERY_TIMEOUT_SECONDS, SpeechServiceError, safe_speech_preparation_error, speech_preparation_diagnostic,
)
from .interaction_text import interaction_code, split_interaction_selector
from .napcat import (
    NAPCAT_CONNECTOR_ID,
    QQ_REPLY_MENTION_ACTOR,
    NapCatQQConnector,
    NapCatSettingsCorruptError,
    NapCatSettingsStore,
    NapCatSpeechConfig,
    qq_outbound_mention_part,
)
from .napcat_forward import (
    FORWARD_CONTENT_TYPE,
    FORWARD_PLACEHOLDER_TYPE,
    ForwardReader,
    ForwardSource,
    ForwardUnavailable,
    forward_media_size,
    forward_unavailable,
    prepare_forward_message,
    quoted_attachment_ids,
)
from .napcat_reply import (
    REPLY_CONTENT_TYPE,
    MAX_REPLY_REFERENCES,
    QQ_REPLY_IMAGE_PROOF,
    ReplyReader,
    ReplyScope,
    direct_reply_image_ids,
    onebot_message_id,
    private_reply_body_digest,
    qq_account_id,
    sent_time,
    unavailable_reply,
)
from .napcat_message import normalize_onebot_message
from .napcat_attachment import (
    MAX_QQ_ATTACHMENT_BYTES,
    MAX_QQ_INLINE_ATTACHMENT_BYTES,
    QQ_ATTACHMENT_REFERENCE_ONLY,
    QQ_CURRENT_CDN_IMAGE,
    QQ_HISTORY_ORIGINAL,
    QQ_SMALL_DOCUMENT,
    NapCatAttachmentError,
    NapCatAttachmentExporter,
    attachment_descriptor,
    attachment_size,
    attachment_token,
    is_public_attachment_url,
    is_reported_image_url,
)
from .napcat_video import (
    VIDEO_CONTENT_TYPE,
    VIDEO_TOTAL_AUTOREAD_BYTES,
    VideoSource,
    deferred_video_attachment,
    export_video_attachment,
    is_video_placeholder,
    prepare_video_message,
    video_reference,
    video_unavailable,
)

if TYPE_CHECKING:
    from ..processor import RunModelSnapshot
    from ..state_store.connector_ingress import ConnectorIngressRecord, SQLiteConnectorIngressRepository


@dataclass(slots=True)
class _OneBotModelAdmission:
    generation: object
    snapshot: RunModelSnapshot
    speech: NapCatSpeechConfig | None
    transcripts: dict[int, str | None] = field(default_factory=dict)
    synthesis_started: set[str] = field(default_factory=set)


_MEDIA_PREPROCESS_NOTICES_FIELD = "_beichen_media_preprocess_notices"
_MEDIA_PREPROCESSING_SOURCE = "onebot_media_preprocessing"
_QQ_IMAGE_MATERIALIZATION_FAILED = (
    "内部信息：已收到 QQ 图片，但无法安全读取该图片内容。"
)
_QQ_FILE_MATERIALIZATION_FAILED = (
    "内部信息：已收到 QQ 文件信息，但未能取得可安全读取的文件内容；不能据文件名推测内容。"
)
_MAX_FILE_BYTES = MAX_QQ_ATTACHMENT_BYTES
# Inline action receipts and file transfers have different budgets. Larger
# attachments use streamed/local exports, never a multi-gigabyte JSON frame.
_MAX_ONEBOT_INLINE_BYTES = MAX_QQ_INLINE_ATTACHMENT_BYTES
_MAX_ONEBOT_MESSAGE_BYTES = ((_MAX_ONEBOT_INLINE_BYTES + 2) // 3) * 4 + 64 * 1024
_MAX_ONEBOT_EVENT_BYTES = 2 * 1024 * 1024
_ONEBOT_MAX_QUEUED_FRAMES = 2
_MAX_MESSAGE_FILE_BYTES = MAX_QQ_ATTACHMENT_BYTES
_QQ_ATTACHMENT_DEADLINE_SECONDS = 15.0
_QQ_ATTACHMENT_ACTION_TIMEOUT_SECONDS = 5.0
_QQ_SPEECH_STT_DISABLED = (
    "内部信息：已收到 QQ 语音，但语音识别未启用，无法读取其内容。"
)
_QQ_SPEECH_STT_UNAVAILABLE = (
    "内部信息：已收到 QQ 语音，但语音识别当前不可用，无法读取其内容。"
)
_QQ_SPEECH_TRANSCRIPTION_FAILED = (
    "内部信息：已收到 QQ 语音，但转录失败，无法读取其内容。"
)
_MAX_SPEECH_WAV_BYTES = 8 * 1024 * 1024
_LOGIN_IDENTITY_ACTION_TIMEOUT_SECONDS = 5.0
_LOGIN_IDENTITY_CALL_TIMEOUT_SECONDS = _LOGIN_IDENTITY_ACTION_TIMEOUT_SECONDS + 1.0
_LOGIN_IDENTITY_MAX_NICKNAME_CHARACTERS = 128
_MESSAGE_SEND_ACTIONS = frozenset({"send_private_msg", "send_group_msg"})
_FORWARD_TIMEOUT_SECONDS = 5.0
_FORWARD_ACTION_TIMEOUT_SECONDS = 2.5
_FORWARD_MEDIA_TOKEN = re.compile(r"[a-zA-Z0-9_][a-zA-Z0-9_.+@=-]{0,255}\Z")
_REPLY_JOURNAL_TIMEOUT_SECONDS = 0.2
_TRUSTED_QUOTE_ORIGIN = "trusted"


@dataclass(frozen=True, slots=True)
class _OneBotLoginIdentity:
    user_id: str
    nickname: str | None
    observed_at: float
    connection_generation: int


@dataclass(frozen=True, slots=True)
class _OneBotPublicationFailure:
    code: str
    uncertain: bool


@dataclass(slots=True)
class _OneBotPrivateReplyProof:
    websocket: Any
    generation: int
    self_id: str
    peer_id: str
    body_sha256: str
    confirmed_at: float | None = None


class _OneBotQuoteReadContext:
    """One socket, fresh login proof and deadline shared by this ingress event."""

    def __init__(
        self, server: OneBotReverseWebSocketServer, websocket: Any, generation: int, self_id: Any,
        *, origin: str | None, active_origin: str | None,
    ) -> None:
        self._server = server
        self._websocket = websocket
        self._generation = generation
        self._self_id = qq_account_id(self_id)
        self._origin = origin
        self._active_origin = active_origin
        self._account_checked = False
        self._account_error: str | None = None
        self._deadline: float | None = None
        self.requested = False

    def still_current(self) -> bool:
        return self._server._is_current_ingress_connection(self._websocket, self._generation)

    def local_evidence_allowed(self) -> bool:
        return self._origin == self._active_origin == _TRUSTED_QUOTE_ORIGIN and self.still_current()

    def document_generation(self, socket: Any) -> int | None:
        return self._generation if socket is self._websocket and self.local_evidence_allowed() else None

    def remaining_seconds(self) -> float:
        if not self.still_current():
            raise ForwardUnavailable("connection_changed" if self.requested else "connection_unavailable")
        if self._origin is None or self._origin != self._active_origin:
            raise ForwardUnavailable("ingress_origin_unverified")
        now = asyncio.get_running_loop().time()
        if self._deadline is None:
            self._deadline = now + _FORWARD_TIMEOUT_SECONDS
        remaining = self._deadline - now
        if remaining <= 0:
            raise ForwardUnavailable("timeout")
        return remaining

    async def _send(self, action: str, params: dict[str, Any], unavailable: str) -> dict[str, Any]:
        timeout = min(self.remaining_seconds(), self._server._action_timeout_seconds, _FORWARD_ACTION_TIMEOUT_SECONDS)
        self.requested = True
        try:
            return await asyncio.wait_for(
                self._server._request_onebot_action(
                    self._websocket,
                    {"action": action, "params": params},
                    timeout_seconds=timeout,
                    echo_prefix="beichen:quote-read",
                    connection_generation=self._generation,
                ),
                timeout=timeout,
            )
        except Exception as exc:
            if not self.still_current():
                raise ForwardUnavailable("connection_changed") from exc
            if isinstance(exc, TimeoutError):
                raise ForwardUnavailable("timeout") from exc
            raise ForwardUnavailable(unavailable) from exc

    async def verify_account(self) -> None:
        self.remaining_seconds()
        if not self._account_checked:
            self._account_checked = True
            if self._self_id is None:
                self._account_error = "account_unverified"
            else:
                try:
                    receipt = await self._send("get_login_info", {}, "action_unavailable")
                    login = self._server._login_identity_from_action_result(receipt)
                except ForwardUnavailable as exc:
                    self._account_error = exc.reason
                else:
                    header_id = self._server._onebot_handshake_account(self._websocket)
                    if login is None:
                        self._account_error = "account_unverified"
                    elif login[0] != self._self_id or (header_id is not None and header_id != self._self_id):
                        self._account_error = "account_mismatch"
        if self._account_error is not None:
            raise ForwardUnavailable(self._account_error)

    async def request(self, action: str, params: dict[str, Any], *, unavailable: str = "action_unavailable") -> Any:
        await self.verify_account()
        return (await self._send(action, params, unavailable)).get("data")


class OneBotReverseWebSocketServer:
    component_name = "onebot_reverse_websocket"

    def __init__(
        self,
        *,
        connector: NapCatQQConnector,
        settings_store: NapCatSettingsStore,
        claim_responses: Callable[..., tuple[ResponseDelivery, ...]],
        ack_response: Callable[..., Any],
        nack_response: Callable[..., Any],
        save_response_preparation: Callable[..., Any] | None = None,
        speech_failure_feedback: Callable[[Any, str], Any] | None = None,
        automatic_speech_enabled: Callable[[Any], bool] | None = None,
        is_response_cancelled: Callable[[Any], bool] | None = None,
        mark_response_publication_started: Callable[..., Any] | None = None,
        mark_response_publication_uncertain: Callable[..., Any] | None = None,
        claim_outbound: Callable[..., tuple[Any, ...]] | None = None,
        begin_outbound: Callable[..., Any] | None = None,
        fail_outbound_before_send: Callable[..., Any] | None = None,
        settle_outbound: Callable[..., Any] | None = None,
        recorder: Any | None = None,
        transcribe_audio: Callable[..., str] | None = None,
        synthesize_text: Callable[..., str] | None = None,
        synthesis_delivery_timeout: Callable[[float, RunModelSnapshot | None], float] | None = None,
        capture_model_snapshot: Callable[[], RunModelSnapshot] | None = None,
        connector_ingress_submitter: Callable[[Any], Any] | None = None,
        ingress_repository: SQLiteConnectorIngressRepository | None = None,
        list_waiting_runs: Callable[[], tuple[Any, ...]] | None = None,
        inspect_run_responses: Callable[[str], tuple[Any, ...]] | None = None,
        consumer_id: str = "napcat.qq.main.onebot",
        poll_interval_seconds: float = 0.2,
        lease_seconds: float = 30.0,
        action_timeout_seconds: float = 15.0,
        ingress_capacity: int = 256,
        speech_timeout_seconds: float = 90.0,
        submit_timeout_seconds: float = 5.0,
        artifact_dir: str | Path | None = None,
        artifact_max_inline_bytes: int = 5 * 1024 * 1024,
        retain_conversation_originals: bool = False,
    ) -> None:
        if ingress_capacity < 1:
            raise ValueError("OneBot ingress capacity must be positive")
        if speech_timeout_seconds <= 0 or submit_timeout_seconds <= 0:
            raise ValueError("OneBot processing timeouts must be positive")
        if artifact_max_inline_bytes <= 0:
            raise ValueError("OneBot artifact inline limit must be positive")
        if (mark_response_publication_started is None) != (
            mark_response_publication_uncertain is None
        ):
            raise ValueError("OneBot response publication callbacks must be paired")
        self._connector = connector
        self._settings_store = settings_store
        self._claim_responses = claim_responses
        self._ack_response = ack_response
        self._nack_response = nack_response
        self._save_response_preparation = save_response_preparation
        self._speech_failure_feedback = speech_failure_feedback
        self._automatic_speech_enabled = automatic_speech_enabled
        self._is_response_cancelled = is_response_cancelled
        self._mark_response_publication_started = mark_response_publication_started
        self._mark_response_publication_uncertain = (
            mark_response_publication_uncertain
        )
        self._claim_outbound = claim_outbound
        self._begin_outbound = begin_outbound
        self._fail_outbound_before_send = fail_outbound_before_send
        self._settle_outbound = settle_outbound
        self._recorder = recorder
        self._transcribe_audio = transcribe_audio
        self._synthesize_text = synthesize_text
        self._synthesis_delivery_timeout = synthesis_delivery_timeout
        self._capture_model_snapshot = capture_model_snapshot
        self._model_generation = object()
        self._ingress_models: dict[str, asyncio.Future[_OneBotModelAdmission | None]] = {}
        self._response_models: dict[str, _OneBotModelAdmission] = {}
        self._consumer_id = consumer_id
        self._poll_interval_seconds = poll_interval_seconds
        self._delivery_send_budget = max(60.0, action_timeout_seconds)
        self._lease_seconds = max(lease_seconds, speech_timeout_seconds + self._delivery_send_budget + 10.0)
        self._response_lease_seconds = (max(self._lease_seconds,
            SOVITS_DELIVERY_TIMEOUT_SECONDS + self._delivery_send_budget + 10.0)
            if synthesis_delivery_timeout is not None else self._lease_seconds)
        self._action_timeout_seconds = action_timeout_seconds
        self._ingress_capacity = ingress_capacity
        self._speech_timeout_seconds = speech_timeout_seconds
        self._submit_timeout_seconds = submit_timeout_seconds
        self._artifact_dir = Path(artifact_dir) if artifact_dir is not None else None
        self._attachment_exports = NapCatAttachmentExporter(self._artifact_dir)
        self._artifact_max_inline_bytes = artifact_max_inline_bytes
        self._retain_conversation_originals = retain_conversation_originals
        self._stt_call = BoundedBlockingCall("onebot-stt")
        self._tts_call = BoundedBlockingCall("onebot-tts")
        self._submit_call = BoundedBlockingCall("onebot-submit")
        self._forward_media_call = BoundedBlockingCall("onebot-forward-media")
        self._reply_journal_call = BoundedBlockingCall("onebot-reply-journal")
        self._reply_receipt_call = BoundedBlockingCall("onebot-reply-receipt")

        self._submit_event: Callable[[Any], Any] | None = None
        self._get_run: Callable[[str], Any] | None = None
        self._connector_ingress_submitter = connector_ingress_submitter
        self._ingress_repository = ingress_repository
        self._list_waiting_runs = list_waiting_runs
        self._inspect_run_responses = inspect_run_responses
        self._loop: asyncio.AbstractEventLoop | None = None
        self._stop_event: asyncio.Event | None = None
        self._thread: threading.Thread | None = None
        self._started = threading.Event()
        self._last_error: BaseException | None = None
        self._bind_fallback_error: str | None = None
        self._bound_port: int | None = None
        self._bound_host: str | None = None
        self._bound_path: str | None = None
        self._connected_count = 0
        self._accepted_events = 0
        self._delivered_responses = 0
        self._failed_deliveries = 0
        self._dropped_events = 0
        self._last_connected_at: float | None = None
        self._last_event_at: float | None = None
        self._last_delivery_at: float | None = None
        self._lock = threading.RLock()
        self._pending_echo: dict[str, asyncio.Future[dict[str, Any]]] = {}
        self._generation_bound_echoes: dict[str, tuple[Any, int]] = {}
        self._pending_private_reply_proofs: dict[str, _OneBotPrivateReplyProof] = {}
        self._ingress_queue: asyncio.Queue[
            tuple[Any, dict[str, Any] | None]
        ] | None = None
        self._active_ingress_websocket: Any | None = None
        self._quote_journal_websocket: Any | None = None
        self._quote_connection_id: str | None = None
        self._connection_generation = 0
        self._login_identity: _OneBotLoginIdentity | None = None
        self._login_identity_error: tuple[int, str] | None = None
        self._speech_output_paths: dict[str, Path] = {}
        self._speech_output_inline_values: dict[str, str] = {}
        self._speech_output_errors: dict[str, str] = {}
        self._pending_interactions: dict[str, list[dict[str, str]]] = {}

    def start(
        self,
        *,
        submit_event: Callable[[Any], Any],
        get_run: Callable[[str], Any],
    ) -> None:
        with self._lock:
            if self._thread is not None and self._thread.is_alive():
                return
            self._submit_event = self._connector_ingress_submitter or submit_event
            self._get_run = get_run
            self._restore_delivered_interactions()
            self._started.clear()
            self._last_error = None
            self._bind_fallback_error = None
            self._bound_host = None
            self._bound_port = None
            self._bound_path = None
            self._active_ingress_websocket = None
            self._advance_connection_generation_locked()
            self._thread = threading.Thread(
                target=self._run_loop,
                name="beichen-onebot-reverse-ws",
                daemon=True,
            )
            self._thread.start()
        if not self._started.wait(timeout=5):
            raise RuntimeError("OneBot reverse WebSocket server did not start.")
        if self._last_error is not None:
            return

    def stop(self) -> None:
        loop = self._loop
        stop_event = self._stop_event
        if loop is not None and stop_event is not None and loop.is_running():
            loop.call_soon_threadsafe(stop_event.set)
        thread = self._thread
        if thread is not None:
            thread.join(timeout=5)
        with self._lock:
            self._thread = None
            self._loop = None
            self._stop_event = None
            self._ingress_queue = None
            self._active_ingress_websocket = None
            self._advance_connection_generation_locked()
            self._connected_count = 0
            self._get_run = None
            self._pending_interactions.clear()
            self._model_generation = object()
            self._ingress_models.clear()
            self._response_models.clear()
        self._cleanup_all_speech_outputs()

    def health(self) -> dict[str, Any]:
        settings_error: dict[str, str] | None = None
        try:
            settings = self._settings_store.load()
        except NapCatSettingsCorruptError as exc:
            settings = self._connector.settings
            settings_error = {"code": exc.code, "reason": exc.reason}
        reverse_ws = settings.reverse_websocket
        running = self._thread is not None and self._thread.is_alive()
        stt_worker = self._stt_call.health()
        tts_worker = self._tts_call.health()
        submit_worker = self._submit_call.health()
        processing_degraded = bool(
            stt_worker["abandoned_running"]
            or tts_worker["abandoned_running"]
            or submit_worker["abandoned_running"]
        )
        status = "stopped"
        if settings_error is not None or self._last_error:
            status = "failed"
        elif running and (self._bind_fallback_error or processing_degraded):
            status = "degraded"
        elif running:
            status = "healthy"
        durable_ingress: dict[str, Any] = {
            "enabled": self._ingress_repository is not None
        }
        if self._ingress_repository is not None:
            try:
                durable_ingress.update(
                    self._ingress_repository.health(
                        connector_instance_id=self._connector.runtime_instance_id
                    )
                )
            except Exception as exc:
                durable_ingress["error"] = type(exc).__name__
        login_identity = self._login_identity_health_payload()
        return {
            "status": status,
            "host": reverse_ws.host,
            "port": reverse_ws.port,
            "path": reverse_ws.path,
            "url": f"ws://<host>:{reverse_ws.port}{reverse_ws.path}",
            "bound_host": self._bound_host,
            "bound_port": self._bound_port,
            "bound_path": self._bound_path,
            "connected_clients": self._connected_count,
            "accepted_events": self._accepted_events,
            "delivered_responses": self._delivered_responses,
            "failed_deliveries": self._failed_deliveries,
            "ingress_queue_depth": (
                self._ingress_queue.qsize() if self._ingress_queue is not None else 0
            ),
            "ingress_capacity": self._ingress_capacity,
            "dropped_events": self._dropped_events,
            "durable_ingress": durable_ingress,
            "stt_worker": stt_worker,
            "tts_worker": tts_worker,
            "submit_worker": submit_worker,
            "submit_timeout_seconds": self._submit_timeout_seconds,
            "speech_timeout_seconds": self._speech_timeout_seconds,
            "last_connected_at": self._last_connected_at,
            "last_event_at": self._last_event_at,
            "last_delivery_at": self._last_delivery_at,
            "last_error": (
                f"{type(self._last_error).__name__}: {self._last_error}"
                if self._last_error
                else None
            ),
            "settings_error": settings_error,
            "bind_fallback_error": self._bind_fallback_error,
            "login_identity": login_identity,
        }

    def refresh_login_identity(self) -> dict[str, Any]:
        """Query the active OneBot connection for its actual login identity.

        This synchronous host entry is intentionally narrow: it can only issue
        ``get_login_info`` through the active reverse WebSocket and never
        exposes a generic OneBot action channel.
        """

        loop = self._loop
        if loop is None or loop.is_closed() or not loop.is_running():
            return self._login_identity_unavailable_payload(
                "onebot.login_identity_connection_unavailable"
            )
        try:
            if asyncio.get_running_loop() is loop:
                return self._login_identity_unavailable_payload(
                    "onebot.login_identity_refresh_unavailable"
                )
        except RuntimeError:
            pass
        coroutine = self._refresh_login_identity_on_loop()
        try:
            future = asyncio.run_coroutine_threadsafe(coroutine, loop)
        except RuntimeError:
            coroutine.close()
            return self._login_identity_unavailable_payload(
                "onebot.login_identity_connection_unavailable"
            )
        try:
            return future.result(timeout=_LOGIN_IDENTITY_CALL_TIMEOUT_SECONDS)
        except FutureTimeoutError:
            future.cancel()
            return self._login_identity_unavailable_payload(
                "onebot.login_identity_timeout"
            )
        except FutureCancelledError:
            return self._login_identity_unavailable_payload(
                "onebot.login_identity_connection_unavailable"
            )

    async def _refresh_login_identity_on_loop(self) -> dict[str, Any]:
        websocket = self._active_ingress_websocket
        connection_generation = self._connection_generation
        if websocket is None or connection_generation < 1:
            return self._login_identity_unavailable_payload(
                "onebot.login_identity_connection_unavailable"
            )
        try:
            result = await self._request_onebot_action(
                websocket,
                {"action": "get_login_info", "params": {}},
                timeout_seconds=_LOGIN_IDENTITY_ACTION_TIMEOUT_SECONDS,
                echo_prefix="beichen:login-info",
            )
        except asyncio.TimeoutError:
            return self._login_identity_failure_for_connection(
                websocket,
                connection_generation,
                "onebot.login_identity_timeout",
            )
        except Exception:
            return self._login_identity_failure_for_connection(
                websocket,
                connection_generation,
                "onebot.login_identity_request_failed",
            )
        identity = self._login_identity_from_action_result(result)
        if identity is None:
            return self._login_identity_failure_for_connection(
                websocket,
                connection_generation,
                "onebot.login_identity_response_invalid",
            )
        with self._lock:
            if (
                self._active_ingress_websocket is not websocket
                or self._connection_generation != connection_generation
            ):
                return self._login_identity_unavailable_payload_locked(
                    "onebot.login_identity_connection_changed"
                )
            self._login_identity = _OneBotLoginIdentity(
                user_id=identity[0],
                nickname=identity[1],
                observed_at=time.time(),
                connection_generation=connection_generation,
            )
            self._login_identity_error = None
            return self._login_identity_payload_locked()

    def _login_identity_failure_for_connection(
        self,
        websocket: Any,
        connection_generation: int,
        error_code: str,
    ) -> dict[str, Any]:
        with self._lock:
            if (
                self._active_ingress_websocket is not websocket
                or self._connection_generation != connection_generation
            ):
                return self._login_identity_unavailable_payload_locked(
                    "onebot.login_identity_connection_changed"
                )
            self._login_identity = None
            self._login_identity_error = (connection_generation, error_code)
            return self._login_identity_unavailable_payload_locked(error_code)

    @staticmethod
    def _login_identity_from_action_result(
        result: dict[str, Any],
    ) -> tuple[str, str | None] | None:
        data = result.get("data")
        if not isinstance(data, dict):
            return None
        raw_user_id = data.get("user_id")
        if isinstance(raw_user_id, bool):
            return None
        if isinstance(raw_user_id, int):
            user_id = str(raw_user_id)
        elif isinstance(raw_user_id, str):
            user_id = raw_user_id
        else:
            return None
        if (
            not user_id.isascii()
            or not user_id.isdigit()
            or not 5 <= len(user_id) <= 20
            or user_id.startswith("0")
        ):
            return None
        raw_nickname = data.get("nickname")
        if raw_nickname is None:
            nickname = None
        elif (
            not isinstance(raw_nickname, str)
            or len(raw_nickname) > _LOGIN_IDENTITY_MAX_NICKNAME_CHARACTERS
            or not raw_nickname.isprintable()
        ):
            return None
        else:
            nickname = raw_nickname.strip() or None
        return user_id, nickname

    def _login_identity_health_payload(self) -> dict[str, Any]:
        with self._lock:
            return self._login_identity_payload_locked()

    def _login_identity_unavailable_payload(self, error_code: str) -> dict[str, Any]:
        with self._lock:
            return self._login_identity_unavailable_payload_locked(error_code)

    def _login_identity_payload_locked(self) -> dict[str, Any]:
        identity = self._login_identity
        if (
            identity is not None
            and self._active_ingress_websocket is not None
            and identity.connection_generation == self._connection_generation
        ):
            return {
                "status": "available",
                "user_id": identity.user_id,
                "nickname": identity.nickname,
                "observed_at": identity.observed_at,
                "connection_generation": identity.connection_generation,
                "error_code": None,
            }
        error_code = None
        if (
            self._login_identity_error is not None
            and self._active_ingress_websocket is not None
            and self._login_identity_error[0] == self._connection_generation
        ):
            error_code = self._login_identity_error[1]
        return self._login_identity_unavailable_payload_locked(error_code)

    def _login_identity_unavailable_payload_locked(
        self,
        error_code: str | None,
    ) -> dict[str, Any]:
        return {
            "status": "unavailable",
            "user_id": None,
            "nickname": None,
            "observed_at": None,
            "connection_generation": (
                self._connection_generation
                if self._active_ingress_websocket is not None
                else None
            ),
            "error_code": error_code,
        }

    def _advance_connection_generation_locked(self) -> None:
        self._connection_generation += 1
        self._login_identity = None
        self._login_identity_error = None
        self._quote_journal_websocket = None
        self._quote_connection_id = uuid4().hex if self._active_ingress_websocket is not None else None

    def _run_loop(self) -> None:
        loop = asyncio.new_event_loop()
        self._loop = loop
        asyncio.set_event_loop(loop)
        self._stop_event = asyncio.Event()
        try:
            loop.run_until_complete(self._serve())
        except BaseException as exc:
            self._last_error = exc
            self._record_error(
                "onebot.server.failed",
                {"exception_type": type(exc).__name__, "exception_message": str(exc)},
            )
            self._started.set()
        finally:
            pending = asyncio.all_tasks(loop)
            for task in pending:
                task.cancel()
            if pending:
                loop.run_until_complete(
                    asyncio.gather(*pending, return_exceptions=True)
                )
            loop.close()

    async def _serve(self) -> None:
        settings = self._settings_store.load()
        self._connector.update_settings(settings)
        reverse_ws = settings.reverse_websocket
        ping_interval = max(reverse_ws.heartbeat_interval_ms / 1000.0, 0.1)
        try:
            await self._serve_bound(
                host=reverse_ws.host,
                port=reverse_ws.port,
                path=reverse_ws.path,
                ping_interval=ping_interval,
            )
        except OSError as exc:
            if reverse_ws.host not in {"0.0.0.0", "::"}:
                raise
            self._bind_fallback_error = (
                f"{type(exc).__name__}: {exc}; fallback to 127.0.0.1"
            )
            self._record_error(
                "onebot.server.bind_fallback",
                {
                    "configured_host": reverse_ws.host,
                    "fallback_host": "127.0.0.1",
                    "port": reverse_ws.port,
                    "exception_type": type(exc).__name__,
                    "exception_message": str(exc),
                },
            )
            await self._serve_bound(
                host="127.0.0.1",
                port=reverse_ws.port,
                path=reverse_ws.path,
                ping_interval=ping_interval,
            )

    async def _serve_bound(
        self,
        *,
        host: str,
        port: int,
        path: str,
        ping_interval: float,
    ) -> None:
        import websockets

        async with websockets.serve(
            self._handle_connection,
            host,
            port,
            ping_interval=ping_interval,
            ping_timeout=max(ping_interval * 3, 1.0),
            max_size=_MAX_ONEBOT_MESSAGE_BYTES,
            max_queue=_ONEBOT_MAX_QUEUED_FRAMES,
        ) as server:
            self._ingress_queue = asyncio.Queue(maxsize=self._ingress_capacity)
            ingress_worker = asyncio.create_task(self._ingress_worker())
            self._bound_host = host
            self._bound_path = path
            if server.sockets:
                self._bound_port = int(server.sockets[0].getsockname()[1])
            else:
                self._bound_port = port
            self._record_event(
                {
                    "event": "onebot.server.started",
                    "component": self.component_name,
                    "host": self._bound_host,
                    "port": self._bound_port,
                    "path": self._bound_path,
                }
            )
            self._started.set()
            assert self._stop_event is not None
            try:
                await self._stop_event.wait()
            finally:
                ingress_worker.cancel()
                await asyncio.gather(ingress_worker, return_exceptions=True)
                if self._ingress_repository is not None:
                    try:
                        self._ingress_repository.release_consumer(
                            connector_instance_id=self._connector.runtime_instance_id,
                            consumer_id=self._consumer_id,
                        )
                    except Exception as exc:
                        self._record_error(
                            "onebot.event.ingress_release_failed",
                            {"exception_type": type(exc).__name__},
                        )
                self._ingress_queue = None
            self._record_event(
                {
                    "event": "onebot.server.stopped",
                    "component": self.component_name,
                }
            )

    async def _handle_connection(self, websocket: Any, path: str | None = None) -> None:
        actual_path = self._connection_path(websocket, path)
        settings = self._settings_store.load()
        self._connector.update_settings(settings)
        expected_path = settings.reverse_websocket.path
        if urlparse(actual_path).path != expected_path:
            await websocket.close(code=1008, reason="unexpected path")
            return
        token = settings.reverse_websocket.token
        if not self._authorized(websocket, actual_path, token=token):
            await websocket.close(code=1008, reason="unauthorized")
            return
        with self._lock:
            self._connected_count += 1
            self._last_connected_at = time.time()
        self._record_event(
            {
                "event": "onebot.client.connected",
                "component": self.component_name,
                "path": actual_path,
            }
        )
        sender = asyncio.create_task(self._send_pending_loop(websocket))
        with self._lock:
            self._active_ingress_websocket = websocket
            self._advance_connection_generation_locked()
            if token or self._is_native_loopback_onebot(websocket):
                self._quote_journal_websocket = websocket
        try:
            if self._ingress_repository is not None:
                queue = self._ingress_queue
                if queue is not None:
                    await queue.put((websocket, None))
            async for message in websocket:
                await self._handle_message(websocket, message)
        finally:
            sender.cancel()
            await asyncio.gather(sender, return_exceptions=True)
            self._fail_pending_echoes("connection_closed", websocket=websocket)
            with self._lock:
                if self._active_ingress_websocket is websocket:
                    self._active_ingress_websocket = None
                    self._advance_connection_generation_locked()
                self._connected_count = max(0, self._connected_count - 1)
            self._record_event(
                {
                    "event": "onebot.client.disconnected",
                    "component": self.component_name,
                }
            )

    async def _handle_message(self, websocket: Any, message: Any) -> None:
        try:
            payload = json.loads(message)
        except (TypeError, json.JSONDecodeError) as exc:
            self._record_error(
                "onebot.message.invalid_json",
                {"exception_type": type(exc).__name__, "raw": str(message)[:2000]},
            )
            return
        if not isinstance(payload, dict):
            self._record_error("onebot.message.invalid_payload", {"payload": payload})
            return
        echo = payload.get("echo")
        if echo is not None and "post_type" not in payload:
            echo_key = str(echo)
            bound = self._generation_bound_echoes.get(echo_key)
            if bound is not None and (
                websocket is not bound[0]
                or not self._is_current_ingress_connection(websocket, bound[1])
            ):
                return
            future = self._pending_echo.pop(echo_key, None)
            if future is not None and not future.done():
                proof = self._pending_private_reply_proofs.get(echo_key)
                if (
                    proof is not None
                    and websocket is proof.websocket
                    and self._is_current_ingress_connection(websocket, proof.generation)
                ):
                    proof.confirmed_at = time.time()
                future.set_result(payload)
            return
        if "post_type" in payload and (
            len(message) > _MAX_ONEBOT_EVENT_BYTES
            or (isinstance(message, str) and len(message.encode("utf-8")) > _MAX_ONEBOT_EVENT_BYTES)
        ):
            self._record_error(
                "onebot.event.message_too_large",
                {"limit_bytes": _MAX_ONEBOT_EVENT_BYTES},
            )
            return
        if "post_type" not in payload:
            self._record_event(
                {
                    "event": "onebot.message.ignored",
                    "component": self.component_name,
                    "keys": sorted(str(key) for key in payload),
                }
            )
            return
        queue = self._ingress_queue
        if queue is None:
            self._record_error(
                "onebot.event.ingress_unavailable",
                {
                    "post_type": payload.get("post_type"),
                    "message_type": payload.get("message_type"),
                    "message_id": payload.get("message_id"),
                },
            )
            return
        queued_payload: dict[str, Any] | None = payload
        if self._ingress_repository is not None:
            try:
                quote_origin = self._quote_origin(websocket, self._connection_generation)
                handshake_account = self._onebot_handshake_account(websocket)
                if handshake_account is not None and handshake_account != qq_account_id(payload.get("self_id")):
                    quote_origin = None
                self._ingress_repository.append(
                    stable_event_id=self._stable_event_id(payload),
                    connector_instance_id=self._connector.runtime_instance_id,
                    config_revision=self._config_revision(),
                    raw_payload=payload,
                    onebot_quote_origin=quote_origin,
                    **({"on_created": lambda record: self._stage_ingress_models(record.spool_id)}
                       if self._needs_model_admission(payload) else {}),
                )
            except Exception as exc:
                self._record_error(
                    "onebot.event.ingress_persist_failed",
                    {
                        "exception_type": type(exc).__name__,
                        "exception_message": str(exc),
                        "post_type": payload.get("post_type"),
                        "message_type": payload.get("message_type"),
                        "message_id": payload.get("message_id"),
                    },
                )
                return
            queued_payload = None
        # Waiting here intentionally applies transport backpressure. The event is
        # already durable when a repository is configured, and is never dropped.
        await queue.put((websocket, queued_payload))

    async def _ingress_worker(self) -> None:
        queue = self._ingress_queue
        if queue is None:
            return
        while True:
            queued = False
            try:
                websocket, payload = await asyncio.wait_for(
                    queue.get(), timeout=self._poll_interval_seconds
                )
                queued = True
            except asyncio.TimeoutError:
                websocket = self._active_ingress_websocket
                payload = None
                if websocket is None or self._ingress_repository is None:
                    continue
            try:
                if self._ingress_repository is not None and payload is None:
                    await self._drain_durable_ingress(websocket)
                elif payload is not None:
                    await self._process_event(websocket, payload)
            except Exception as exc:
                self._record_error(
                    "onebot.event.ingress_worker_failed",
                    {
                        "exception_type": type(exc).__name__,
                        "exception_message": str(exc),
                        "message_id": (
                            payload.get("message_id")
                            if payload is not None
                            else None
                        ),
                    },
                )
            finally:
                if queued:
                    queue.task_done()

    async def _drain_durable_ingress(self, websocket: Any) -> None:
        repository = self._ingress_repository
        if repository is None:
            return
        while True:
            record = repository.claim_next(
                connector_instance_id=self._connector.runtime_instance_id,
                consumer_id=self._consumer_id,
                lease_seconds=self._lease_seconds,
            )
            if record is None:
                return
            try:
                accepted = await self._process_event(
                    websocket,
                    record.raw_payload(),
                    ingress_record=record,
                )
                if accepted:
                    repository.complete(
                        record.spool_id,
                        consumer_id=self._consumer_id,
                        lease_id=str(record.lease_id),
                    )
                    with self._lock:
                        admission = self._ingress_models.pop(record.spool_id, None)
                    if admission is not None and not admission.cancelled():
                        models = admission.result()
                        if models is not None:
                            models.transcripts.clear()
                else:
                    repository.retry(
                        record.spool_id,
                        consumer_id=self._consumer_id,
                        lease_id=str(record.lease_id),
                        error="onebot_submit_failed",
                        retry_delay_seconds=1.0,
                    )
            except asyncio.CancelledError:
                raise
            except Exception as exc:
                try:
                    repository.retry(
                        record.spool_id,
                        consumer_id=self._consumer_id,
                        lease_id=str(record.lease_id),
                        error=f"onebot_ingress_{type(exc).__name__}",
                        retry_delay_seconds=1.0,
                    )
                except Exception as settlement_error:
                    self._record_error(
                        "onebot.event.ingress_settlement_failed",
                        {
                            "exception_type": type(settlement_error).__name__,
                            "spool_id": record.spool_id,
                        },
                    )
                self._record_error(
                    "onebot.event.ingress_worker_failed",
                    {
                        "exception_type": type(exc).__name__,
                        "exception_message": str(exc),
                        "spool_id": record.spool_id,
                    },
                )

    def _needs_model_admission(self, payload: dict[str, Any]) -> bool:
        return self._capture_model_snapshot is not None and payload.get("post_type", "message") == "message"

    def _stage_ingress_models(self, spool_id: str) -> None:
        with self._lock:
            full = len(self._ingress_models) + len(self._response_models) >= self._ingress_capacity
        if full:
            self._prune_response_models()
        with self._lock:
            if (spool_id in self._ingress_models
                    or len(self._ingress_models) + len(self._response_models) >= self._ingress_capacity):
                return
            # Settings may be switching while an existing Run needs an echo on
            # this socket. Do not wait for either selector in the reader.
            self._ingress_models[spool_id] = asyncio.get_running_loop().run_in_executor(
                None, self._capture_ingress_models, self._model_generation,
            )

    def _capture_ingress_models(self, generation: object) -> _OneBotModelAdmission | None:
        capture = self._capture_model_snapshot
        if capture is None:
            return None
        try:
            snapshot = capture()
        except (HubRuntimeError, OSError):
            return None
        try:
            speech = self._settings_store.load().speech
        except NapCatSettingsCorruptError:
            # The model was already admitted. A repairable connector settings
            # error must not discard that model or recapture it on retry.
            speech = None
        return _OneBotModelAdmission(generation, snapshot, speech)

    def _bind_response_models(self, result: SubmissionResult, models: _OneBotModelAdmission) -> None:
        if not result.scheduled or result.duplicate:
            return
        with self._lock:
            if models.generation is self._model_generation:
                self._response_models.setdefault(str(result.run_id), models)

    def _prune_response_models(self, run_id: str | None = None) -> None:
        if self._get_run is None or self._inspect_run_responses is None:
            return
        with self._lock:
            if run_id is None:
                scopes = tuple(self._response_models.items())
            else:
                models = self._response_models.get(run_id)
                scopes = ((run_id, models),) if models is not None else ()
        for run_id, models in scopes:
            try:
                if self._get_run(run_id).status not in TERMINAL_STATUSES:
                    continue
                if any(
                    delivery.status in {ResponseDeliveryStatus.PENDING, ResponseDeliveryStatus.LEASED}
                    for delivery in self._inspect_run_responses(run_id)
                ):
                    continue
            except Exception:
                continue
            with self._lock:
                if self._response_models.get(run_id) is models:
                    self._response_models.pop(run_id, None)

    def _record_model_admission_unavailable(self, payload, ingress_record) -> None:
        self._record_error("onebot.event.model_admission_unavailable", {
            "message_id": payload.get("message_id"), "error_code": "speech.model_admission_unavailable",
            **({"spool_id": ingress_record.spool_id} if ingress_record is not None else {}),
        })

    async def _process_event(
        self,
        websocket: Any,
        payload: dict[str, Any],
        *,
        ingress_record: ConnectorIngressRecord | None = None,
    ) -> bool:
        submit_event = self._submit_event
        if submit_event is None:
            self._record_error(
                "onebot.event.no_submitter",
                {
                    "post_type": payload.get("post_type"),
                    "message_type": payload.get("message_type"),
                    "message_id": payload.get("message_id"),
                },
            )
            return False
        models = None
        model_unavailable = False
        if self._needs_model_admission(payload):
            if ingress_record is None:
                models = await asyncio.to_thread(self._capture_ingress_models, self._model_generation)
            else:
                with self._lock:
                    admission = self._ingress_models.get(ingress_record.spool_id)
                if admission is not None:
                    models = await asyncio.shield(admission)
            if models is None:
                # The durable platform packet is not permission to replay an
                # unknown prior model effect with current credentials.
                model_unavailable = True
        try:
            if models is not None and models.speech is None:
                models.speech = self._settings_store.load().speech
            # This private field is server-owned. Drop a same-named platform
            # field before preprocessing so a sender cannot forge a system hint.
            payload = dict(payload)
            payload.pop(_MEDIA_PREPROCESS_NOTICES_FIELD, None)
            message, normalization_issues = normalize_onebot_message(payload.get("message"))
            if "message" in payload:
                payload["message"] = message
            for issue in normalization_issues:
                payload = self._with_media_preprocess_notice(
                    payload, code=issue,
                    message=(
                        "QQ media size metadata was invalid; size is unknown until verified from content."
                        if issue == "invalid_media_size" else
                        "The QQ message exceeded the segment limit; remaining CQ markup is literal text."
                    ),
                )
            forwards: list[ForwardSource] = []
            if payload.get("post_type", "message") == "message":
                message, forwards = prepare_forward_message(payload.get("message"))
                if forwards:
                    payload["message"] = message
            message, videos = prepare_video_message(payload.get("message"))
            if videos:
                payload["message"] = message
            attachment_deadline = time.monotonic() + _QQ_ATTACHMENT_DEADLINE_SECONDS
            read_context = self._quote_read_context(websocket, payload.get("self_id"), ingress_record=ingress_record)
            generation = read_context.document_generation(websocket)
            current_documents = {} if generation is not None else None
            if not model_unavailable:
                payload = await self._with_materialized_attachments(websocket, payload, deadline=attachment_deadline,
                                                                    current_documents=current_documents, file_generation=generation)
                payload = await self._with_speech_transcript(
                    websocket, payload, **({"models": models} if models is not None else {}),
                )
            input_modality = payload.pop("_beichen_input_modality", None)
            media_notices = self._consume_media_preprocess_notices(payload)
            information = self._connector.information_from_onebot_event(payload)
            decision = information.reply_decision if isinstance(information, StandardInformation) else None
            answering = decision is not None and decision.should_reply
            eligible_history = (
                self._retain_conversation_originals and decision is not None
                and decision.reason not in {ReplyDecisionReason.WHITELIST, ReplyDecisionReason.CONTENT_SAFETY,
                    ReplyDecisionReason.REFUSED_QQ_ID, ReplyDecisionReason.DENIED_IDENTITY,
                    ReplyDecisionReason.SELF_MESSAGE, ReplyDecisionReason.NOT_MESSAGE}
                and ReplyScope.from_event(payload) is not None and read_context.local_evidence_allowed()
            )
            history_original = False
            if eligible_history and any(part.part_type in {PayloadPartType.FILE, PayloadPartType.IMAGE}
                                        and part.asset_ref is not None and part.asset_ref.uri
                                        and (answering or (part.asset_ref.temporary and not part.asset_ref.uri.startswith(("http://", "https://"))))
                                        for part in information.payload_parts):
                try:
                    await read_context.verify_account()
                    history_original = read_context.local_evidence_allowed()
                except ForwardUnavailable:
                    pass
            if not model_unavailable and answering and information.direct_user_interaction:
                information, inline_image_failed = await self._with_current_cdn_images(
                    information, deadline=attachment_deadline,
                )
                if answering and inline_image_failed and not any(item["code"] == "image_materialization_failed" for item in media_notices):
                    media_notices += ({"code": "image_materialization_failed", "message": _QQ_IMAGE_MATERIALIZATION_FAILED},)
            information = self._with_attachment_references(information)
            if current_documents and (history_original or (answering and information.direct_user_interaction)):
                trusted = False
                try:
                    await read_context.verify_account()
                    trusted = read_context.local_evidence_allowed()
                except ForwardUnavailable:
                    pass
                # Only the verified top-level exports of this message are eligible,
                # before reply/forward expansion. Sender fields are never text proof.
                parts = []
                for part in information.payload_parts:
                    asset = part.asset_ref
                    if part.part_type == PayloadPartType.FILE and asset is not None and asset.temporary:
                        key = (asset.asset_id, asset.uri, asset.filename, asset.mime_type, asset.size_bytes)
                        if key in current_documents:
                            update = ({"metadata": {**asset.metadata, QQ_SMALL_DOCUMENT: current_documents[key]}}
                                      if trusted else {"uri": None, "temporary": False})
                            part = part.model_copy(update={"asset_ref": asset.model_copy(update=update)})
                    parts.append(part)
                information = information.model_copy(update={"payload_parts": parts})
            if (
                input_modality == "voice"
                and isinstance(information, StandardInformation)
            ):
                information = information.model_copy(
                    update={"input_modality": InteractionInputModality.VOICE}
                )
            information = self._with_media_preprocess_hints(
                information,
                media_notices,
            )
            inbound = self._connector.bridge.to_inbound_event(information)
            if isinstance(inbound, InboundEvent):
                scope = ReplyScope.from_event(payload)
                if scope is not None and inbound.reply_target is not None:
                    metadata = {
                        **inbound.reply_target.metadata, "onebot_account_id": scope.self_id,
                    }
                    actor = qq_account_id(payload.get("user_id"))
                    if (scope.kind == "group" and inbound.direct_user_interaction
                            and actor is not None and actor == inbound.actor.external_id
                            and inbound.reply_target.address.get("group_id") == scope.target):
                        metadata[QQ_REPLY_MENTION_ACTOR] = actor
                    target = inbound.reply_target.model_copy(update={"metadata": metadata})
                    inbound = inbound.model_copy(update={"reply_target": target})
                if history_original and read_context.local_evidence_allowed() and isinstance(inbound.payload, MessagePayload):
                    inbound = self._mark_current_history_originals(inbound)
                # Answers to a delivered wait use that Run's admission. They do not
                # reopen the quote or start a new Run with today's model settings.
                inbound = await self._interaction_response_event(websocket, inbound, read_context=read_context)
                if inbound is None:
                    return True
                interaction_response = isinstance(inbound.payload, InteractionResponsePayload)
                if not model_unavailable and not interaction_response:
                    if forwards:
                        inbound = await self._with_forward_quotes(inbound, information, forwards, read_context)
                    inbound = await self._with_reply_quotes(inbound, information, read_context)
                    if videos:
                        inbound = await self._with_video_attachments(inbound, information, videos, read_context)
                if not interaction_response:
                    inbound = self._fence_quote_reads(inbound, read_context)
                    if model_unavailable and (not eligible_history or inbound.execution is not None or inbound.reply_target is not None):
                        self._record_model_admission_unavailable(payload, ingress_record)
                        return True
            if inbound is None:
                return True
        except NapCatSettingsCorruptError as exc:
            # Settings can be repaired without changing the queued platform
            # event, so leave this record pending for the next drain attempt.
            self._record_error(
                "onebot.event.settings_unavailable",
                {
                    "exception_type": type(exc).__name__,
                    "exception_message": str(exc),
                    "post_type": payload.get("post_type"),
                    "message_type": payload.get("message_type"),
                    "message_id": payload.get("message_id"),
                },
            )
            return False
        except ValueError as exc:
            # Replaying identical durable evidence cannot repair a deterministic
            # contract violation. Consume it once so one malformed event cannot
            # starve every later connector event, while retaining a diagnostic.
            self._record_error(
                "onebot.event.payload_rejected",
                {
                    "exception_type": type(exc).__name__,
                    "exception_message": str(exc),
                    "post_type": payload.get("post_type"),
                    "message_type": payload.get("message_type"),
                    "message_id": payload.get("message_id"),
                },
            )
            return True
        try:
            model_admission = {}
            if models is not None and inbound.execution is not None:
                model_admission = {
                    "_admitted_model_snapshot": models.snapshot,
                    "_on_model_accepted": lambda result: self._bind_response_models(result, models),
                }
            result = await self._submit_call.call_async(
                submit_event,
                inbound,
                timeout=self._submit_timeout_seconds,
                **model_admission,
            )
            if isinstance(
                getattr(inbound, "payload", None), InteractionResponsePayload
            ) and result.resumed:
                self._forget_submitted_interaction(inbound)
        except Exception as exc:
            if (isinstance(getattr(inbound, "payload", None), InteractionResponsePayload) and isinstance(exc, HubRuntimeError)
                    and exc.code in {HUB_INTERACTION_EXPIRED, HUB_INTERACTION_MISMATCH}):
                # Another response or expiry won the race. No new work was
                # scheduled, and replay cannot make this old answer current.
                self._record_event({"event": "onebot.interaction_stale", "reason": exc.code})
                return True
            self._record_error(
                "onebot.event.submit_failed",
                {
                    "exception_type": type(exc).__name__,
                    "exception_message": str(exc),
                    "post_type": payload.get("post_type"),
                    "message_type": payload.get("message_type"),
                    "message_id": payload.get("message_id"),
                },
            )
            return False
        with self._lock:
            self._accepted_events += 1
            self._last_event_at = time.time()
        self._record_event(
            {
                "event": "onebot.event.accepted",
                "component": self.component_name,
                "event_id": result.event_id,
                "run_id": result.run_id,
                "scheduled": result.scheduled,
                "duplicate": result.duplicate,
                "current_status": result.current_status.value,
            }
        )
        return True

    def _is_current_ingress_connection(self, websocket: Any, generation: int) -> bool:
        with self._lock:
            return (
                websocket is not None
                and websocket is self._active_ingress_websocket
                and generation > 0
                and generation == self._connection_generation
            )

    def _quote_read_context(
        self, websocket: Any, self_id: Any, *, ingress_record: ConnectorIngressRecord | None = None,
    ) -> _OneBotQuoteReadContext:
        with self._lock:
            # Only a trusted admission can authorize reads after reconnect.
            # A tokenless remote can query its own socket, never the next one.
            if ingress_record is not None:
                websocket = self._active_ingress_websocket
            generation = self._connection_generation
            active_origin = self._quote_origin(websocket, generation)
            origin = ingress_record.onebot_quote_origin if ingress_record is not None else active_origin
            return _OneBotQuoteReadContext(
                self, websocket, generation, self_id, origin=origin, active_origin=active_origin,
            )

    def _quote_origin(self, websocket: Any, generation: int) -> str | None:
        with self._lock:
            if not self._is_current_ingress_connection(websocket, generation):
                return None
            return _TRUSTED_QUOTE_ORIGIN if self._quote_journal_websocket is websocket else self._quote_connection_id

    async def _with_forward_quotes(
        self,
        inbound: InboundEvent,
        information: StandardInformation,
        forwards: list[ForwardSource],
        read_context: _OneBotQuoteReadContext,
    ) -> InboundEvent:
        if not isinstance(inbound.payload, MessagePayload):
            return inbound

        async def fetch(reference: str) -> Any:
            data = await read_context.request(
                "get_forward_msg", {"message_id": reference}, unavailable="expired_or_unavailable",
            )
            return data.get("messages") if isinstance(data, dict) else None

        async def materialize(kind: str, data: dict[str, Any], maximum_bytes: int) -> AttachmentContentPart:
            return await self._read_quoted_attachment(kind, data, maximum_bytes, read_context)

        reader = ForwardReader(self._connector.settings.forward, fetch=fetch, materialize=materialize)
        parts: list[ContentPart] = []
        slots: list[tuple[int, int]] = []
        reasons: set[str] = set()
        sources = iter(forwards)
        for part, original in zip(inbound.payload.content, information.payload_parts, strict=True):
            if (
                original.part_type != PayloadPartType.SYSTEM_HINT
                or original.metadata.get("segment_type") != FORWARD_PLACEHOLDER_TYPE
            ):
                parts.append(part)
                continue
            source = next(sources)
            try:
                bundle = await reader.read(source)
            except Exception:
                bundle = [forward_unavailable("invalid_bundle")]
            quote = bundle[0]
            reason = getattr(quote, "data", {}).get("reason")
            if isinstance(reason, str):
                reasons.add(reason)
            slots.append((len(parts), len(parts) + len(bundle)))
            parts.extend(bundle)
        if read_context.requested and not read_context.still_current():
            reasons = {"connection_changed"}
            for start, end in reversed(slots):
                parts[start:end] = [forward_unavailable("connection_changed")]
        if reasons:
            self._record_quote_outcome(
                "onebot.forward.preprocess_incomplete",
                {
                    "message_id": inbound.source.external_event_id,
                    "reasons": sorted(reasons),
                },
            )
        return inbound.model_copy(update={"payload": inbound.payload.model_copy(update={"content": parts})})

    async def _with_reply_quotes(
        self, inbound: InboundEvent, information: StandardInformation, read_context: _OneBotQuoteReadContext,
    ) -> InboundEvent:
        if not isinstance(inbound.payload, MessagePayload):
            return inbound
        original = inbound.payload.content
        if not any(isinstance(part, ReferenceContentPart) for part in original):
            return inbound
        scope = ReplyScope.from_event(inbound.raw_payload) if isinstance(inbound.raw_payload, dict) else None
        decision = information.reply_decision
        blocked = decision is not None and decision.reason in {
            ReplyDecisionReason.WHITELIST, ReplyDecisionReason.CONTENT_SAFETY,
        }
        repository = self._ingress_repository
        records: tuple[dict[str, Any], ...] | None = None

        async def materialize(kind: str, data: dict[str, Any], maximum_bytes: int) -> AttachmentContentPart:
            return await self._read_quoted_attachment(kind, data, maximum_bytes, read_context)

        reader = ReplyReader(materialize)
        parts: list[ContentPart] = []
        slots: list[tuple[int, int, ReferenceContentPart, int]] = []
        seen: set[int] = set()
        reasons: set[str] = set()
        count = 0
        for part in original:
            if not isinstance(part, ReferenceContentPart):
                parts.append(part)
                continue
            count += 1
            reference = onebot_message_id(part.reference_id)
            original_reference = part if reference is not None else None
            if count > MAX_REPLY_REFERENCES:
                if original_reference is not None:
                    parts.append(original_reference)
                if count == MAX_REPLY_REFERENCES + 1:
                    reasons.add("reference_limit")
                    parts.append(unavailable_reply(None, "reference_limit"))
                continue

            try:
                if reference is None:
                    raise ForwardUnavailable("invalid_reference")
                if blocked or scope is None:
                    raise ForwardUnavailable("read_not_allowed" if blocked else "conversation_unverified")
                if reference == scope.outer_id:
                    raise ForwardUnavailable("cyclic_reference")
                if reference in seen:
                    raise ForwardUnavailable("duplicate_reference")
                seen.add(reference)
                await read_context.verify_account()
                if records is None:
                    records = ()
                    if repository is not None and read_context.local_evidence_allowed():
                        references = islice((p for p in original if isinstance(p, ReferenceContentPart)), MAX_REPLY_REFERENCES)
                        ids = tuple(dict.fromkeys(
                            value for entry in references
                            if (value := onebot_message_id(entry.reference_id)) is not None
                        ))
                        try:
                            records = await self._reply_journal_call.call_async(
                                repository.recent_onebot_messages,
                                connector_instance_id=self._connector.runtime_instance_id,
                                self_id=scope.self_id,
                                message_ids=ids,
                                timeout=min(_REPLY_JOURNAL_TIMEOUT_SECONDS, read_context.remaining_seconds()),
                            )
                        except Exception:
                            # A slow or unavailable journal must not consume the outer message.
                            pass
                read_context.remaining_seconds()
                quoted, author = await self._reply_message_record(scope, reference, records, read_context)
                excerpt, quote = await reader.read(quoted, reference, author, scope.outer_id, authored_by_bot=author == scope.self_id)
                ref_part = part.model_copy(update={"excerpt": excerpt})
                if information.direct_user_interaction and decision is not None and decision.should_reply and inbound.execution is not None:
                    ids = direct_reply_image_ids(quote[0], ref_part.reference_id)
                    proof = {"event_id": str(inbound.event_id), "reference_id": ref_part.reference_id}
                    for index, item in enumerate(quote[1:], 1):
                        if (isinstance(item, AttachmentContentPart) and item.attachment.attachment_id in ids
                                and item.attachment.mime_type in {"image/png", "image/jpeg"}):
                            attachment = item.attachment.model_copy(update={
                                "metadata": {**item.attachment.metadata, QQ_REPLY_IMAGE_PROOF: proof},
                            })
                            quote[index] = item.model_copy(update={"attachment": attachment})
                slots.append((len(parts), len(parts) + 1 + len(quote), part, reference))
                parts.extend([ref_part, *quote])
                reason = getattr(quote[0], "data", {}).get("reason")
                if isinstance(reason, str):
                    reasons.add(reason)
            except Exception as exc:
                reason = exc.reason if isinstance(exc, ForwardUnavailable) else "invalid_message_body"
                reasons.add(reason)
                if original_reference is not None:
                    parts.append(original_reference)
                parts.append(unavailable_reply(reference, reason))

        if read_context.requested and not read_context.still_current():
            reasons.add("connection_changed")
            for start, end, ref, reference in reversed(slots):
                parts[start:end] = [ref, unavailable_reply(reference, "connection_changed")]
        if reasons:
            self._record_quote_outcome("onebot.reply.preprocess_incomplete", {
                "message_id": inbound.source.external_event_id, "reasons": sorted(reasons),
            })
        return inbound.model_copy(update={"payload": inbound.payload.model_copy(update={"content": parts})})

    async def _reply_message_record(
        self, scope: ReplyScope, reference: int, records: tuple[dict[str, Any], ...],
        read_context: _OneBotQuoteReadContext,
    ) -> tuple[dict[str, Any], str]:
        local = []
        for record in records:
            try:
                author = scope.verified_author(record, reference, journal=True)
            except ForwardUnavailable:
                continue
            if isinstance(record.get("message"), (list, str)) and record["message"]:
                local.append((record, author))
        if len(local) == 1:
            return local[0]

        record = await read_context.request("get_msg", {"message_id": reference}, unavailable="message_unavailable")
        author = scope.verified_author(record, reference)
        if scope.kind == "private" and author == scope.self_id:
            repository = self._ingress_repository
            if repository is None or not read_context.local_evidence_allowed():
                raise ForwardUnavailable("private_peer_unverified")
            timestamp = sent_time(record.get("time"))
            digest = private_reply_body_digest(record.get("message"))
            if timestamp is None or digest is None:
                raise ForwardUnavailable("private_peer_unverified")
            try:
                matched = await self._reply_journal_call.call_async(
                    repository.has_onebot_private_reply_receipt,
                    connector_instance_id=self._connector.runtime_instance_id,
                    self_id=scope.self_id,
                    message_id=reference,
                    peer_id=scope.target,
                    body_sha256=digest,
                    sent_at_unix=timestamp,
                    timeout=min(_REPLY_JOURNAL_TIMEOUT_SECONDS, read_context.remaining_seconds()),
                )
            except Exception as exc:
                raise ForwardUnavailable("private_peer_unverified") from exc
            if not matched:
                raise ForwardUnavailable("private_peer_unverified")
            # The send proof covers the body, not an ambiguous private result's labels or exact time.
            record = {**record, "sender": {}, "time": None}
        read_context.remaining_seconds()
        return record, author

    @staticmethod
    def _mark_current_history_originals(inbound: InboundEvent) -> InboundEvent:
        parts = []
        for part in inbound.payload.content:
            if (isinstance(part, AttachmentContentPart) and len(part.attachment.locators) == 1
                    and part.attachment.locators[0].kind == AttachmentLocatorKind.LOCAL_PATH
                    and part.attachment.metadata.get(QQ_ATTACHMENT_REFERENCE_ONLY) is not True
                    and (part.attachment.mime_type in {"image/png", "image/jpeg"}
                         or QQ_SMALL_DOCUMENT in part.attachment.metadata)):
                attachment = part.attachment.model_copy(update={"metadata": {
                    **part.attachment.metadata, QQ_HISTORY_ORIGINAL: str(inbound.event_id),
                }})
                part = part.model_copy(update={"attachment": attachment})
            parts.append(part)
        return inbound.model_copy(update={"payload": inbound.payload.model_copy(update={"content": parts})})

    @staticmethod
    def _fence_quote_reads(inbound: InboundEvent, context: _OneBotQuoteReadContext) -> InboundEvent:
        if not context.requested or context.still_current() or not isinstance(inbound.payload, MessagePayload):
            return inbound
        quote_types = {FORWARD_CONTENT_TYPE, REPLY_CONTENT_TYPE, VIDEO_CONTENT_TYPE}
        removed_ids: set[str] = set()
        parts: list[ContentPart] = []
        for part in inbound.payload.content:
            if isinstance(part, StructuredContentPart) and part.content_type in quote_types:
                removed_ids.update(quoted_attachment_ids(part.data))
                identifier = part.data.get("attachment_id")
                if part.content_type == VIDEO_CONTENT_TYPE and isinstance(identifier, str):
                    removed_ids.add(identifier)
                parts.append(part.model_copy(update={"data": {
                    "status": "unavailable", "reason": "connection_changed",
                }}))
            elif isinstance(part, ReferenceContentPart):
                parts.append(part.model_copy(update={"excerpt": None}))
            elif isinstance(part, AttachmentContentPart) and (
                QQ_SMALL_DOCUMENT in part.attachment.metadata or QQ_HISTORY_ORIGINAL in part.attachment.metadata
            ):
                metadata = dict(part.attachment.metadata)
                metadata.pop(QQ_SMALL_DOCUMENT, None)
                metadata.pop(QQ_HISTORY_ORIGINAL, None)
                metadata.pop(QQ_CURRENT_CDN_IMAGE, None)
                asset_id = metadata.get("connector_asset_id")
                if isinstance(asset_id, str) and asset_id:
                    locator = AttachmentLocator(kind=AttachmentLocatorKind.PROVIDER, provider="connector_asset", value=asset_id)
                    parts.append(part.model_copy(update={"attachment": part.attachment.model_copy(
                        update={"metadata": metadata, "locators": [locator]},
                    )}))
            else:
                parts.append(part)
        parts = [part for part in parts if not (
            isinstance(part, AttachmentContentPart) and part.attachment.attachment_id in removed_ids
        )]
        return inbound.model_copy(update={"payload": inbound.payload.model_copy(update={"content": parts})})

    async def _with_video_attachments(
        self,
        inbound: InboundEvent,
        information: StandardInformation,
        sources: list[VideoSource],
        read_context: _OneBotQuoteReadContext,
    ) -> InboundEvent:
        if not isinstance(inbound.payload, (MessagePayload, SystemEventPayload)):
            return inbound
        decision = information.reply_decision
        blocked = (
            inbound.raw_payload.get("post_type", "message") != "message"
            or (decision is not None and decision.reason in {
                ReplyDecisionReason.WHITELIST,
                ReplyDecisionReason.CONTENT_SAFETY,
                ReplyDecisionReason.SELF_MESSAGE,
            })
        )
        parts: list[ContentPart] = []
        local_slots: list[tuple[int, int | None]] = []
        reasons: set[str] = set()
        videos = iter(sources)
        remaining_bytes = VIDEO_TOTAL_AUTOREAD_BYTES
        for part in inbound.payload.content:
            if not is_video_placeholder(part):
                parts.append(part)
                continue
            source = next(videos, None)
            if source is None:
                reasons.add("video_limit")
                parts.append(video_unavailable("video_limit"))
                continue
            declared = source.get("file_size")
            if blocked:
                parts.append(video_unavailable("policy_blocked", declared))
                continue
            try:
                attachment = await export_video_attachment(
                    source,
                    request=read_context.request,
                    exporter=self._attachment_exports,
                    allowed_roots=self._settings_store.load().media.file_allowed_roots,
                    maximum_bytes=remaining_bytes,
                    remaining_seconds=read_context.remaining_seconds,
                )
            except Exception as exc:
                reason = exc.reason if isinstance(exc, ForwardUnavailable) else "export_unavailable"
                attachment = (
                    deferred_video_attachment(source)
                    if reason not in {"connection_changed", "account_mismatch", "account_unverified"}
                    else None
                )
                if attachment is None:
                    reasons.add(reason)
                    parts.append(video_unavailable(reason, declared))
                    continue
            else:
                local_slots.append((len(parts), declared))
                remaining_bytes -= attachment.attachment.size_bytes or 0
            parts.extend((video_reference(attachment), attachment))
        if local_slots and not read_context.still_current():
            reasons.add("connection_changed")
            for start, declared in reversed(local_slots):
                parts[start:start + 2] = [video_unavailable("connection_changed", declared)]
        if reasons:
            self._record_error(
                "onebot.video.preprocess_incomplete",
                {"message_id": inbound.source.external_event_id, "reasons": sorted(reasons)},
            )
        return inbound.model_copy(update={"payload": inbound.payload.model_copy(update={"content": parts})})

    async def _read_quoted_attachment(
        self, kind: str, data: dict[str, Any], maximum_bytes: int, read_context: _OneBotQuoteReadContext,
    ) -> AttachmentContentPart:
        maximum_bytes = min(
            maximum_bytes, self._connector.settings.media.max_inline_bytes, self._artifact_max_inline_bytes,
        )
        declared = forward_media_size(data)
        if declared is not None and declared > maximum_bytes:
            raise ForwardUnavailable("over_auto_read_limit")
        action, params = self._forward_attachment_action(kind, data)
        try:
            if kind == "record":
                result = await read_context.request(action, params)
                part = await self._forward_media_call.call_async(
                    self._forward_attachment_from_result, kind, data, result, maximum_bytes,
                    timeout=read_context.remaining_seconds(),
                )
            else:
                await read_context.verify_account()
                if kind == "image" and is_reported_image_url(data.get("url")):
                    materialized = await self._attachment_exports.export_reported_image(
                        data, maximum_bytes=maximum_bytes,
                        deadline=time.monotonic() + read_context.remaining_seconds(),
                    )
                else:
                    # NapCat may inline an entire export. Unknown sizes must not
                    # turn a quoted attachment into an unbounded socket response.
                    if declared is None:
                        raise ForwardUnavailable("size_unverified")
                    result = await read_context.request(action, params)
                    roots = (self._connector.settings.media.image_allowed_roots if kind == "image"
                             else self._connector.settings.media.file_allowed_roots)
                    materialized = await self._attachment_exports.export_receipt(
                        data, result, kind=kind, allowed_roots=roots,
                        maximum_bytes=maximum_bytes,
                        deadline=time.monotonic() + read_context.remaining_seconds(),
                    )
                part = AttachmentContentPart(attachment=AttachmentReference(
                    media_type={"image": AttachmentMediaType.IMAGE, "file": AttachmentMediaType.FILE,
                                "video": AttachmentMediaType.VIDEO}[kind],
                    filename=materialized["file_name"], mime_type=materialized["mime_type"],
                    size_bytes=materialized["size_bytes"],
                    locators=[AttachmentLocator(kind=AttachmentLocatorKind.LOCAL_PATH, value=materialized["url"])],
                ))
        except NapCatAttachmentError as exc:
            raise ForwardUnavailable({
                "over_attachment_limit": "over_auto_read_limit", "deadline": "timeout",
            }.get(exc.code, "media_unavailable")) from exc
        except ForwardUnavailable:
            raise
        except TimeoutError as exc:
            raise ForwardUnavailable("timeout") from exc
        except Exception as exc:
            raise ForwardUnavailable("media_unavailable") from exc
        read_context.remaining_seconds()
        return part

    @staticmethod
    def _forward_attachment_action(kind: str, data: dict[str, Any]) -> tuple[str, dict[str, str]]:
        token = next(
            (
                value for value in (data.get("file_id"), data.get("file"))
                if isinstance(value, str) and _FORWARD_MEDIA_TOKEN.fullmatch(value)
            ),
            None,
        )
        if token is None:
            raise ForwardUnavailable("invalid_media_token")
        if kind == "image":
            return "get_image", {"file": token}
        if kind == "record":
            return "get_record", {"file": token, "out_format": "wav"}
        if kind in {"file", "video"}:
            return "get_file", {"file_id": token}
        raise ForwardUnavailable("unsupported_media")

    def _forward_attachment_from_result(
        self, kind: str, original: dict[str, Any], result: Any, maximum_bytes: int,
    ) -> AttachmentContentPart:
        if not isinstance(result, dict):
            raise ValueError("NapCat did not return a media export")
        settings = self._settings_store.load()
        maximum_bytes = min(maximum_bytes, settings.media.max_inline_bytes, self._artifact_max_inline_bytes)
        declared = forward_media_size(original)
        exported_size = forward_media_size(result) if kind != "record" else None
        if any(size is not None and size > maximum_bytes for size in (declared, exported_size)):
            raise ForwardUnavailable("over_auto_read_limit")

        # Only the action receipt may supply bytes or a path. Do not pass a URL,
        # relative path, UNC path, device path, or alternate data stream to media helpers.
        encoded = result.get("base64")
        if isinstance(encoded, str) and (encoded.strip() or (kind == "file" and declared == 0)):
            if len(encoded) > ((maximum_bytes + 2) // 3) * 4 + 128:
                raise ForwardUnavailable("over_auto_read_limit")
            export = {"base64": encoded}
        else:
            value = result.get("file")
            if not isinstance(value, str) or len(value) > 4096 or "\x00" in value:
                raise ValueError("NapCat did not export local attachment bytes")
            path = Path(value)
            roots = (
                settings.media.image_allowed_roots if kind == "image"
                else settings.speech.record_allowed_roots if kind == "record"
                else settings.media.file_allowed_roots
            )
            if (
                not path.is_absolute()
                or value.startswith(("\\\\", "//"))
                or ":" in str(path)[len(path.drive):]
                or ".." in path.parts
                or not any(Path(root) in path.parents for root in roots)
            ):
                raise ValueError("NapCat media path is outside allowed roots")
            if any(
                item.is_symlink() or getattr(os.path, "isjunction", lambda _: False)(item)
                for item in (path, *path.parents)
            ):
                raise ValueError("NapCat media path uses a symbolic link or junction")
            if path.stat().st_size > maximum_bytes:
                raise ForwardUnavailable("over_auto_read_limit")
            export = {"file": str(path)}

        names = (
            original.get("file_name"), original.get("name"), result.get("file_name"), original.get("file"),
        )
        filename = next(
            (
                name.replace("\\", "/").rsplit("/", 1)[-1][:128]
                for name in names if isinstance(name, str) and name.isprintable() and name
            ),
            None,
        )
        if filename in {".", "..", ""} or (filename and ":" in filename):
            filename = None
        if kind == "image":
            materialized = self._image_data_from_action_result(
                {"file_name": filename}, export,
                allowed_roots=settings.media.image_allowed_roots,
                maximum_bytes=maximum_bytes,
                allow_local=bool(settings.media.image_allowed_roots),
            )
            if materialized is None:
                raise ValueError("NapCat did not export a readable image")
            media_type = AttachmentMediaType.IMAGE
        elif kind == "record":
            if "base64" in export:
                path = self._write_validated_wav(
                    self._decode_bounded_base64(export["base64"], maximum_bytes),
                    maximum_bytes,
                    prefix="napcat-forward-record",
                )
            else:
                path = self._validated_record_path(export["file"], settings.speech.record_allowed_roots)
            if path.stat().st_size > maximum_bytes:
                raise ForwardUnavailable("over_auto_read_limit")
            materialized = self._materialized_file_data({}, path.name, path, path.stat().st_size)
            materialized["mime_type"] = "audio/wav"
            media_type = AttachmentMediaType.AUDIO
        else:
            materialized = self._file_data_from_action_result(
                {"file_name": filename, "file_size": declared}, export, maximum_bytes=maximum_bytes,
            )
            media_type = AttachmentMediaType.FILE if kind == "file" else AttachmentMediaType.VIDEO
        return AttachmentContentPart(
            attachment=AttachmentReference(
                media_type=media_type,
                filename=materialized["file_name"],
                mime_type=materialized["mime_type"],
                size_bytes=materialized["size_bytes"],
                locators=[
                    AttachmentLocator(
                        kind=AttachmentLocatorKind.LOCAL_PATH,
                        value=materialized["url"],
                        temporary=True,
                    )
                ],
            ),
        )

    @staticmethod
    def _with_media_preprocess_notice(
        payload: dict[str, Any],
        *,
        code: str,
        message: str,
    ) -> dict[str, Any]:
        """Attach one server-originated notice without creating another event."""

        existing = payload.get(_MEDIA_PREPROCESS_NOTICES_FIELD)
        notices = (
            [item for item in existing if isinstance(item, dict)]
            if isinstance(existing, list)
            else []
        )
        if not any(item.get("code") == code for item in notices):
            notices.append({"code": code, "message": message})
        return {**payload, _MEDIA_PREPROCESS_NOTICES_FIELD: notices}

    @staticmethod
    def _consume_media_preprocess_notices(
        payload: dict[str, Any],
    ) -> tuple[dict[str, str], ...]:
        raw = payload.pop(_MEDIA_PREPROCESS_NOTICES_FIELD, None)
        if not isinstance(raw, list):
            return ()
        notices: list[dict[str, str]] = []
        seen: set[str] = set()
        for item in raw:
            if not isinstance(item, dict):
                continue
            code = item.get("code")
            message = item.get("message")
            if (
                not isinstance(code, str)
                or not code
                or not isinstance(message, str)
                or not message
                or code in seen
            ):
                continue
            seen.add(code)
            notices.append({"code": code, "message": message})
        return tuple(notices)

    @staticmethod
    def _with_media_preprocess_hints(
        information: Any,
        notices: tuple[dict[str, str], ...],
    ) -> Any:
        if not notices or not isinstance(information, StandardInformation):
            return information
        payload_parts = [
            part
            for part in information.payload_parts
            if not (
                part.part_type == PayloadPartType.SYSTEM_HINT
                and part.content == "empty onebot message"
            )
        ]
        payload_parts.extend(
            PayloadPart(
                part_type=PayloadPartType.SYSTEM_HINT,
                content=notice["message"],
                metadata={
                    "source": _MEDIA_PREPROCESSING_SOURCE,
                    "code": notice["code"],
                },
            )
            for notice in notices
        )
        return information.model_copy(
            update={
                "payload_parts": payload_parts,
                "metadata": {
                    **information.metadata,
                    "media_preprocessing": [
                        {
                            "source": _MEDIA_PREPROCESSING_SOURCE,
                            "code": notice["code"],
                        }
                        for notice in notices
                    ],
                },
            }
        )

    @staticmethod
    def _with_attachment_references(information: Any) -> Any:
        if not isinstance(information, StandardInformation):
            return information
        # The attachment pass rebuilds every image segment without copying
        # sender fields. Only its locally generated marker can reach the asset.
        parts = [
            part.model_copy(update={"asset_ref": part.asset_ref.model_copy(update={
                "metadata": {**part.asset_ref.metadata, QQ_ATTACHMENT_REFERENCE_ONLY: True},
            })})
            if part.part_type == PayloadPartType.IMAGE
            and part.asset_ref is not None and part.metadata.get(QQ_ATTACHMENT_REFERENCE_ONLY) is True
            else part
            for part in information.payload_parts
        ]
        return information.model_copy(update={"payload_parts": parts}) if parts != information.payload_parts else information

    async def _with_current_cdn_images(
        self, information: StandardInformation, *, deadline: float,
    ) -> tuple[StandardInformation, bool]:
        """Resolve bounded, current-message CDN images only after the reply decision."""
        visual_limit = min(self._connector.settings.media.max_inline_bytes, self._artifact_max_inline_bytes)
        parts: list[PayloadPart] = []
        failed = False
        for index, part in enumerate(information.payload_parts):
            asset = part.asset_ref
            if (part.part_type != PayloadPartType.IMAGE or asset is None or asset.mime_type is not None
                    or asset.size_bytes is None or not 0 < asset.size_bytes <= visual_limit
                    or part.metadata.get(QQ_ATTACHMENT_REFERENCE_ONLY) is True
                    or not is_reported_image_url(asset.uri)):
                parts.append(part)
                continue
            try:
                # The first pass already reserved this declared size in the message
                # budget. Do not expand it, retry elsewhere, or forward the CDN URL.
                saved = await self._attachment_exports.export_reported_image(
                    part.metadata, maximum_bytes=asset.size_bytes, deadline=deadline,
                )
                resolved = asset.model_copy(update={
                    "asset_id": saved["file_id"] or part.part_id, "uri": saved["url"],
                    "mime_type": saved["mime_type"], "size_bytes": saved["size_bytes"], "temporary": True,
                    "metadata": {**asset.metadata, QQ_CURRENT_CDN_IMAGE: True},
                })
                parts.append(part.model_copy(update={"asset_ref": resolved, "metadata": saved}))
            except (NapCatAttachmentError, OSError, ValueError) as exc:
                failed = True
                self._record_error("onebot.image.materialization_failed", {
                    "exception_type": type(exc).__name__,
                    "reason": exc.code if isinstance(exc, NapCatAttachmentError) else "export_unavailable",
                    "message_id": information.source.external_event_id, "segment_index": index,
                })
                descriptor = attachment_descriptor(part.metadata, kind="image")
                descriptor[QQ_ATTACHMENT_REFERENCE_ONLY] = True
                unresolved = asset.model_copy(update={"asset_id": descriptor["file_id"] or part.part_id, "uri": None})
                parts.append(part.model_copy(update={"asset_ref": unresolved, "metadata": descriptor}))
        if parts == information.payload_parts:
            return information, failed
        return information.model_copy(update={"payload_parts": parts}), failed

    async def _with_materialized_attachments(
        self, websocket: Any, payload: dict[str, Any], *, deadline: float | None = None,
        current_documents: dict | None = None, file_generation: int | None = None,
    ) -> dict[str, Any]:
        message = payload.get("message")
        if not isinstance(message, list) or not any(
            isinstance(item, dict) and item.get("type") in ("file", "image") for item in message
        ):
            return payload
        if deadline is None:
            deadline = time.monotonic() + _QQ_ATTACHMENT_DEADLINE_SECONDS
        media = self._settings_store.load().media
        visual_limit = min(media.max_inline_bytes, self._artifact_max_inline_bytes)
        rewritten: list[Any] = []
        count = total = 0
        for index, segment in enumerate(message):
            kind = segment.get("type") if isinstance(segment, dict) else None
            if kind not in ("file", "image"):
                rewritten.append(segment)
                continue
            count += 1
            if count > 17:
                continue
            raw_data = segment.get("data")
            data = raw_data if isinstance(raw_data, dict) else {}
            try:
                if count > 16:
                    raise NapCatAttachmentError("over_attachment_limit", "Too many QQ attachments.")
                remaining = _MAX_MESSAGE_FILE_BYTES - total
                maximum = min(MAX_QQ_ATTACHMENT_BYTES, remaining)
                declared = attachment_size(data)
                if maximum <= 0 or declared is not None and declared > maximum:
                    raise NapCatAttachmentError("over_attachment_limit", "QQ message attachment budget is exhausted.")
                if kind == "file":
                    exported = await self._materialize_onebot_file(
                        websocket, payload, data, maximum_bytes=maximum, deadline=deadline,
                        allowed_roots=media.file_allowed_roots, connection_generation=file_generation,
                    )
                else:
                    exported = await self._materialize_onebot_image(
                        websocket, data, allowed_roots=media.image_allowed_roots,
                        maximum_bytes=maximum, visual_limit=visual_limit, deadline=deadline,
                    )
                    if (exported.get("size_bytes") or 0) > visual_limit:
                        exported[QQ_ATTACHMENT_REFERENCE_ONLY] = True
                # A passive message or unverified sender field is not authority
                # to read a document. Bind only the current owner's digest.
                document = exported.pop(QQ_SMALL_DOCUMENT, None)
                if current_documents is not None and kind == "file" and isinstance(document, str):
                    key = tuple(exported.get(k) for k in ("file_id", "url", "file_name", "mime_type", "size_bytes"))
                    current_documents[key] = document
                total += exported.get("size_bytes") or 0
                rewritten.append({"type": kind, "data": exported})
            except Exception as exc:
                reason = exc.code if isinstance(exc, NapCatAttachmentError) else "export_unavailable"
                self._record_error(f"onebot.{kind}.materialization_failed", {
                    "exception_type": type(exc).__name__, "reason": reason,
                    "message_id": payload.get("message_id"), "segment_index": index,
                })
                payload = self._with_media_preprocess_notice(
                    payload, code=f"{kind}_materialization_failed",
                    message=_QQ_FILE_MATERIALIZATION_FAILED if kind == "file" else _QQ_IMAGE_MATERIALIZATION_FAILED,
                )
                if count <= 16:
                    descriptor = attachment_descriptor(data, kind=kind)
                    if isinstance(exc, NapCatAttachmentError) and exc.reference_url:
                        descriptor["url"] = exc.reference_url
                    if kind == "image":
                        descriptor[QQ_ATTACHMENT_REFERENCE_ONLY] = True
                    rewritten.append({"type": kind, "data": descriptor})
        return {**payload, "message": rewritten}

    async def _request_attachment_action(
        self, websocket: Any, action: str, params: dict[str, Any], *, deadline: float,
        connection_generation: int | None = None,
    ) -> Any:
        timeout = min(deadline - time.monotonic(), self._action_timeout_seconds, _QQ_ATTACHMENT_ACTION_TIMEOUT_SECONDS)
        if timeout <= 0:
            raise NapCatAttachmentError("deadline", "QQ attachment lookup exceeded its time bound.")
        response = await asyncio.wait_for(
            self._request_onebot_action(
                websocket, {"action": action, "params": params}, echo_prefix="beichen:attachment",
                timeout_seconds=timeout, connection_generation=connection_generation,
            ),
            timeout=timeout,
        )
        return response.get("data")

    async def _materialize_onebot_file(
        self, websocket: Any, payload: dict[str, Any], data: dict[str, Any], *,
        maximum_bytes: int = _MAX_FILE_BYTES, deadline: float | None = None,
        allowed_roots: list[str] | None = None, connection_generation: int | None = None,
    ) -> dict[str, Any]:
        token = attachment_token(data)
        if token is None:
            raise NapCatAttachmentError("invalid_token", "QQ attachment lacks a safe file ID.")
        declared = attachment_size(data)
        if declared is not None and declared > maximum_bytes:
            raise NapCatAttachmentError("over_attachment_limit", "QQ attachment exceeds its size limit.")
        if deadline is None:
            deadline = time.monotonic() + _QQ_ATTACHMENT_DEADLINE_SECONDS
        if allowed_roots is None:
            allowed_roots = self._settings_store.load().media.file_allowed_roots
        actions = []
        # NapCat may include the entire file in get_file's base64 field. The
        # group/private URL actions cannot produce a giant inline reply.
        if declared is not None and declared <= MAX_QQ_INLINE_ATTACHMENT_BYTES:
            actions.append(("get_file", {"file_id": token}))
        if payload.get("group_id") is not None:
            group_id = str(payload["group_id"])
            if group_id.isascii() and group_id.isdecimal():
                params = {"group_id": group_id, "file_id": token}
                busid = data.get("busid")
                if type(busid) is int or isinstance(busid, str) and len(busid) <= 10 and busid.isascii() and busid.isdecimal():
                    params["busid"] = int(busid)
                actions.append(("get_group_file_url", params))
        else:
            actions.append(("get_private_file_url", {"file_id": token}))
        return await self._export_attachment_actions(
            websocket, data, actions, kind="file", allowed_roots=allowed_roots,
            maximum_bytes=maximum_bytes, deadline=deadline, reuse_local=True, connection_generation=connection_generation,
        )

    async def _materialize_onebot_image(
        self, websocket: Any, data: dict[str, Any], *,
        allowed_roots: list[str], maximum_bytes: int, visual_limit: int, deadline: float,
    ) -> dict[str, Any]:
        declared = attachment_size(data)
        url = data.get("url")
        if is_public_attachment_url(url):
            if is_reported_image_url(url) and (declared is None or declared > visual_limit):
                return await self._attachment_exports.export_reported_image(
                    data, maximum_bytes=maximum_bytes, deadline=deadline,
                )
            if declared is None or declared <= visual_limit:
                # A URL descriptor is not a verified image. The admitted reply
                # may resolve only the bounded QQ CDN subset after the reply policy.
                return {**attachment_descriptor(data, kind="image"), "url": urlparse(url).geturl()}
        token = attachment_token(data)
        if token is None:
            raise NapCatAttachmentError("invalid_token", "QQ image lacks a safe file ID.")
        if declared is None or declared > MAX_QQ_INLINE_ATTACHMENT_BYTES:
            raise NapCatAttachmentError("export_unavailable", "QQ image has no bounded export source.")
        return await self._export_attachment_actions(
            websocket, data, [("get_image", {"file": token}), ("get_file", {"file_id": token})],
            kind="image", allowed_roots=allowed_roots, maximum_bytes=maximum_bytes, deadline=deadline,
        )

    async def _export_attachment_actions(
        self, websocket: Any, data: dict[str, Any], actions: list[tuple[str, dict[str, Any]]], *,
        kind: str, allowed_roots: list[str], maximum_bytes: int, deadline: float, reuse_local: bool = False,
        connection_generation: int | None = None,
    ) -> dict[str, Any]:
        last_error: Exception | None = None
        reference_url = None
        for action, params in actions:
            try:
                receipt = await self._request_attachment_action(websocket, action, params, deadline=deadline,
                                                               connection_generation=connection_generation)
                if action in {"get_private_file_url", "get_group_file_url"}:
                    url = receipt.get("url") if isinstance(receipt, dict) else None
                    if not is_public_attachment_url(url):
                        raise NapCatAttachmentError("unsafe_source", "NapCat did not provide a safe file URL.")
                    receipt = {"url": url}
                return await self._attachment_exports.export_receipt(
                    data, receipt, kind=kind, allowed_roots=allowed_roots, maximum_bytes=maximum_bytes,
                    deadline=deadline, reuse_local=reuse_local,
                )
            except Exception as exc:
                last_error = exc
                if isinstance(exc, NapCatAttachmentError):
                    reference_url = exc.reference_url or reference_url
                    if exc.code == "deadline":
                        exc.reference_url = reference_url
                    if exc.code in {"over_attachment_limit", "deadline", "size_mismatch"}:
                        raise
        reason = last_error.code if isinstance(last_error, NapCatAttachmentError) else "export_unavailable"
        raise NapCatAttachmentError(
            reason, "NapCat did not return readable attachment content.", reference_url=reference_url,
        ) from last_error

    def _file_data_from_action_result(
        self, original: dict[str, Any], result_data: Any, *, maximum_bytes: int = _MAX_FILE_BYTES,
    ) -> dict[str, Any]:
        return self._attachment_exports.export_receipt_sync(
            original, result_data, kind="file", allowed_roots=self._settings_store.load().media.file_allowed_roots,
            maximum_bytes=maximum_bytes, deadline=time.monotonic() + _QQ_ATTACHMENT_DEADLINE_SECONDS, reuse_local=True,
        )

    def _image_data_from_action_result(
        self, original: dict[str, Any], result_data: Any, *,
        allowed_roots: list[str], maximum_bytes: int, allow_local: bool,
    ) -> dict[str, Any] | None:
        if not result_data:
            return None
        return self._attachment_exports.export_receipt_sync(
            original, result_data, kind="image", allowed_roots=allowed_roots if allow_local else (),
            maximum_bytes=maximum_bytes, deadline=time.monotonic() + _QQ_ATTACHMENT_DEADLINE_SECONDS,
        )

    @staticmethod
    def _materialized_file_data(original: dict[str, Any], filename: str, target: Path, size: int) -> dict[str, Any]:
        declared = original.get("file_size", original.get("size_bytes"))
        if declared is not None and int(declared) != size:
            raise ValueError("QQ file export size does not match the attachment")
        return {**original, "url": str(target), "file_name": filename,
                "mime_type": mimetypes.guess_type(filename)[0] or "application/octet-stream",
                "size_bytes": size, "beichen_materialized": True}

    @staticmethod
    def _decode_bounded_base64(value: str, maximum_bytes: int, *, allow_empty: bool = False) -> bytes:
        encoded = value.strip()
        if encoded.startswith("base64://"):
            encoded = encoded[len("base64://") :]
        elif encoded.startswith("data:"):
            marker = ";base64,"
            if marker not in encoded:
                raise ValueError("NapCat image data URL is not base64")
            encoded = encoded.partition(marker)[2]
        maximum_encoded = ((maximum_bytes + 2) // 3) * 4
        if (not encoded and not allow_empty) or len(encoded) > maximum_encoded:
            raise ValueError("NapCat image base64 size is invalid")
        try:
            content = base64.b64decode(encoded, validate=True)
        except (ValueError, base64.binascii.Error) as exc:
            raise ValueError("NapCat image base64 is invalid") from exc
        if (not content and not allow_empty) or len(content) > maximum_bytes:
            raise ValueError("NapCat image export size is invalid")
        return content

    @staticmethod
    def _is_http_url(value: Any) -> bool:
        if not isinstance(value, str) or not value.strip():
            return False
        try:
            parsed = urlparse(value.strip())
            return parsed.scheme.lower() in {"http", "https"} and bool(parsed.hostname)
        except ValueError:
            return False

    async def _with_speech_transcript(
        self,
        websocket: Any,
        payload: dict[str, Any],
        *,
        models: _OneBotModelAdmission | None = None,
    ) -> dict[str, Any]:
        settings = self._settings_store.load()
        speech = settings.speech
        message = payload.get("message")
        if not isinstance(message, list):
            return payload
        if not any(
            isinstance(segment, dict) and segment.get("type") == "record"
            for segment in message
        ):
            return payload
        if not speech.stt_enabled or (models is not None and models.speech is not None and not models.speech.stt_enabled):
            return self._with_media_preprocess_notice(
                {
                    **payload,
                    "message": [
                        segment
                        for segment in message
                        if not (
                            isinstance(segment, dict)
                            and segment.get("type") == "record"
                        )
                    ],
                },
                code="speech_stt_disabled",
                message=_QQ_SPEECH_STT_DISABLED,
            )
        if self._transcribe_audio is None:
            return self._with_media_preprocess_notice(
                {
                    **payload,
                    "message": [
                        segment
                        for segment in message
                        if not (
                            isinstance(segment, dict)
                            and segment.get("type") == "record"
                        )
                    ],
                },
                code="speech_stt_unavailable",
                message=_QQ_SPEECH_STT_UNAVAILABLE,
            )
        rewritten: list[Any] = []
        transcript_available = False
        transcription_failed = False
        for index, segment in enumerate(message):
            if not isinstance(segment, dict) or segment.get("type") != "record":
                rewritten.append(segment)
                continue
            if models is not None and index in models.transcripts:
                transcript = models.transcripts[index]
                if transcript:
                    rewritten.append({"type": "text", "data": {"text": transcript}})
                    transcript_available = True
                else:
                    transcription_failed = True
                continue
            raw_data = segment.get("data")
            data = raw_data if isinstance(raw_data, dict) else {}
            try:
                result = await self._request_onebot_action(
                    websocket,
                    {
                        "action": "get_record",
                        "params": {
                            "file": str(data.get("file") or ""),
                            "out_format": "wav",
                        },
                    },
                )
                result_data = result.get("data")
                local_path, remove_after_transcription = (
                    self._record_path_from_action_result(
                        result_data,
                        speech.record_allowed_roots,
                    )
                )
                try:
                    kwargs = {}
                    if models is not None:
                        # A disconnected ingress lease can be reclaimed while
                        # this bounded worker is still physically running.
                        models.transcripts[index] = None
                        kwargs["_model_snapshot"] = models.snapshot
                    transcript = await self._stt_call.call_async(
                        self._transcribe_audio,
                        str(local_path),
                        None,
                        None,
                        timeout=self._speech_timeout_seconds,
                        **kwargs,
                    )
                finally:
                    if remove_after_transcription:
                        local_path.unlink(missing_ok=True)
                if not isinstance(transcript, str):
                    raise TypeError("OneBot speech transcript must be text")
                if transcript.strip():
                    if models is not None:
                        models.transcripts[index] = transcript.strip()
                    rewritten.append(
                        {
                            "type": "text",
                            "data": {"text": transcript.strip()},
                        }
                    )
                    transcript_available = True
                else:
                    transcription_failed = True
                    self._record_error(
                        "onebot.speech.transcription_failed",
                        {
                            "exception_type": "EmptyTranscript",
                            "message_id": payload.get("message_id"),
                        },
                    )
            except Exception as exc:
                transcription_failed = True
                self._record_error(
                    "onebot.speech.transcription_failed",
                    {
                        "exception_type": type(exc).__name__,
                        "message_id": payload.get("message_id"),
                    },
                )
        result = {
            **payload,
            "message": rewritten,
        }
        if transcription_failed:
            result = self._with_media_preprocess_notice(
                result,
                code="speech_transcription_failed",
                message=_QQ_SPEECH_TRANSCRIPTION_FAILED,
            )
        if transcript_available:
            result["_beichen_input_modality"] = "voice"
        return result

    def _record_path_from_action_result(
        self,
        result_data: Any,
        allowed_roots: list[str],
    ) -> tuple[Path, bool]:
        if isinstance(result_data, dict):
            encoded = result_data.get("base64")
            if isinstance(encoded, str) and encoded.strip():
                content = self._decode_bounded_base64(
                    encoded,
                    _MAX_SPEECH_WAV_BYTES,
                )
                return (
                    self._write_validated_wav(
                        content,
                        _MAX_SPEECH_WAV_BYTES,
                        prefix="napcat-record",
                    ),
                    True,
                )
            record_path = result_data.get("file")
        else:
            record_path = result_data
        return (
            self._validated_record_path(
                str(record_path or ""),
                allowed_roots,
            ),
            False,
        )

    def _speech_output_inline_maximum_bytes(self) -> int:
        return min(_MAX_SPEECH_WAV_BYTES, self._artifact_max_inline_bytes)

    def _write_validated_wav(
        self,
        content: bytes,
        maximum_bytes: int,
        *,
        prefix: str,
    ) -> Path:
        if len(content) < 44 or len(content) > maximum_bytes:
            raise ValueError("NapCat record export size is invalid")
        if content[:4] != b"RIFF" or content[8:12] != b"WAVE":
            raise ValueError("NapCat record export is not PCM WAV")
        if self._artifact_dir is None:
            raise ValueError("OneBot speech artifact directory is unavailable")
        artifact_root = self._artifact_dir.resolve(strict=True)
        if not artifact_root.is_dir():
            raise ValueError("OneBot speech artifact directory is invalid")
        target = artifact_root / f"{prefix}-{uuid4().hex}.wav"
        with target.open("xb") as target_file:
            target_file.write(content)
        return target.resolve(strict=True)

    @staticmethod
    def _validated_record_path(value: str, allowed_roots: list[str]) -> Path:
        path = Path(value)
        if path.suffix.lower() != ".wav":
            raise ValueError("NapCat record export must be a WAV file")
        resolved = path.resolve(strict=True)
        roots = [Path(item).resolve(strict=True) for item in allowed_roots]
        if not roots or any(not root.is_dir() for root in roots):
            raise ValueError("NapCat record roots must be existing directories")
        if not resolved.is_file() or not any(
            root in resolved.parents for root in roots
        ):
            raise ValueError("NapCat record export is outside allowed roots")
        size = resolved.stat().st_size
        if size < 44 or size > _MAX_SPEECH_WAV_BYTES:
            raise ValueError("NapCat record export size is invalid")
        with resolved.open("rb") as source:
            header = source.read(12)
        if header[:4] != b"RIFF" or header[8:12] != b"WAVE":
            raise ValueError("NapCat record export is not PCM WAV")
        return resolved

    async def _request_onebot_action(
        self,
        websocket: Any,
        payload: dict[str, Any],
        *,
        timeout_seconds: float | None = None,
        echo_prefix: str = "beichen:speech",
        connection_generation: int | None = None,
    ) -> dict[str, Any]:
        if timeout_seconds is not None and timeout_seconds <= 0:
            raise ValueError("OneBot action timeout must be positive")
        if connection_generation is not None and not self._is_current_ingress_connection(websocket, connection_generation):
            raise RuntimeError("connection_changed")
        echo = f"{echo_prefix}:{uuid4().hex}"
        assert self._loop is not None
        future: asyncio.Future[dict[str, Any]] = self._loop.create_future()
        self._pending_echo[echo] = future
        proof = self._track_private_reply_send(websocket, echo, payload)
        if connection_generation is not None:
            self._generation_bound_echoes[echo] = (websocket, connection_generation)
        message = {**payload, "echo": echo}
        try:
            await websocket.send(json.dumps(message, ensure_ascii=False))
            result = await asyncio.wait_for(
                future,
                timeout=(
                    self._action_timeout_seconds
                    if timeout_seconds is None
                    else timeout_seconds
                ),
            )
            if connection_generation is not None and not self._is_current_ingress_connection(websocket, connection_generation):
                raise RuntimeError("connection_changed")
            action_name = str(payload.get("action") or "")
            if not self._onebot_action_succeeded(result, action=action_name):
                raise RuntimeError(
                    self._onebot_error_code(result, action=action_name)
                )
            self._store_private_reply_proof(proof, result)
            return result
        finally:
            self._pending_echo.pop(echo, None)
            self._generation_bound_echoes.pop(echo, None)
            self._pending_private_reply_proofs.pop(echo, None)

    async def _interaction_response_event(
        self,
        websocket: Any,
        inbound: InboundEvent,
        *,
        read_context: _OneBotQuoteReadContext | None = None,
    ) -> InboundEvent:
        if not isinstance(inbound.payload, MessagePayload) or not isinstance(inbound.raw_payload, dict):
            return inbound
        scope = ReplyScope.from_event(inbound.raw_payload)
        handling = inbound.metadata.get("inbound_handling_candidate") or {}
        if (
            scope is None
            or inbound.source.adapter != NAPCAT_CONNECTOR_ID
            or inbound.source.instance_id != self._connector.runtime_instance_id
            or qq_account_id(inbound.raw_payload.get("user_id")) != inbound.actor.external_id
            or handling.get("forced_trigger_suppressed")
            or handling.get("reason") in {
                ReplyDecisionReason.WHITELIST, ReplyDecisionReason.CONTENT_SAFETY,
                ReplyDecisionReason.REFUSED_QQ_ID, ReplyDecisionReason.DENIED_IDENTITY,
                ReplyDecisionReason.SELF_MESSAGE, ReplyDecisionReason.NOT_MESSAGE, ReplyDecisionReason.RATE_LIMITED,
            }
        ):
            return inbound
        available = self._valid_interactions(inbound, account_id=scope.self_id)
        if not available:
            return inbound

        parts = inbound.payload.content
        text_parts = [part for part in parts if isinstance(part, TextContentPart)]
        original_text = "".join(part.text for part in text_parts)
        if len(original_text) > 8192:
            return inbound
        code, answer = split_interaction_selector(original_text)
        references = [onebot_message_id(part.reference_id) for part in parts if isinstance(part, ReferenceContentPart)]
        if len(references) > 1 or (references and (references[0] is None or references[0] == scope.outer_id)):
            return inbound
        receipt_matches = [
            item for item in available
            if references and onebot_message_id(item[0].get("message_id")) == references[0]
        ]
        if code is not None:
            candidates = [item for item in available if interaction_code(item[0]["interaction_id"]) == code]
            if receipt_matches and candidates != receipt_matches:
                return inbound
        elif references:
            candidates = receipt_matches
        elif scope.kind == "private":
            candidates = available
        else:
            # Casual group conversation is not a response to an outstanding wait.
            return inbound
        if len(candidates) != 1:
            return inbound

        pending, interaction = candidates[0]
        kind = InteractionKind(pending["kind"])
        decision: InteractionDecision | None = None
        feedback = None
        content: list[ContentPart] = []
        if kind == InteractionKind.CONFIRMATION:
            directed = code is not None or bool(receipt_matches)
            if not directed and not re.match(r"\s*(?:同意|批准|确认|拒绝|不同意|取消)(?=\s*[:：，,。.!！]|\s*\Z)", answer):
                return inbound
            # Quoted, forwarded, or transcribed text is not an authorization.
            pure_text = all(isinstance(part, (TextContentPart, ReferenceContentPart)) or (
                isinstance(part, MentionContentPart) and part.external_id == scope.self_id
            ) for part in parts)
            from_voice = (inbound.metadata.get("standard_information") or {}).get("input_modality") == "voice"
            parsed = parse_confirmation_reply(answer) if pure_text and not from_voice else None
            if parsed is None:
                # Keep the human's comment, but do not execute it or send an
                # extra untracked control notice beside the original prompt.
                if directed:
                    return inbound.model_copy(update={"execution": None, "reply_target": None, "direct_user_interaction": True})
                return inbound
            decision, feedback = parsed.decision, parsed.feedback
        else:
            selected = resolve_input_reply(answer, getattr(interaction, "options", ()))
            if selected.strip():
                content.append(TextContentPart(text=selected))
            content.extend(part for part in parts if isinstance(part, AttachmentContentPart))
            if not content:
                return inbound

        # Reverify on the socket that delivered this event; neither the raw
        # self_id nor an old account's pending wait is proof of present identity.
        context = read_context or self._quote_read_context(websocket, scope.self_id)
        try:
            await context.verify_account()
            if code is None and references:
                # A numeric OneBot ID alone can be reused or collide. Prove the
                # directly quoted bot message is exactly what we sent to this chat.
                reference = references[0]
                record = await context.request("get_msg", {"message_id": reference}, unavailable="message_unavailable")
                if (scope.verified_author(record, reference) != scope.self_id
                        or not pending.get("message_digest")
                        or private_reply_body_digest(record.get("message")) != pending["message_digest"]):
                    return inbound.model_copy(update={"execution": None, "reply_target": None})
        except ForwardUnavailable:
            return inbound.model_copy(update={"execution": None, "reply_target": None})
        if not context.still_current():
            return inbound.model_copy(update={"execution": None, "reply_target": None})

        payload = InteractionResponsePayload(
            run_id=pending["run_id"],
            interaction_id=pending["interaction_id"],
            interaction_kind=kind,
            content=content,
            decision=decision,
            decision_feedback=feedback,
            reply_text=original_text if original_text.strip() else None,
        )
        event_payload = inbound.model_dump(mode="python")
        event_payload.update(
            {
                "event_type": EventType.INTERACTION_RESPONSE,
                "direct_user_interaction": True,
                "execution": None,
                "payload": payload,
                "deduplication_key": (
                    f"{inbound.deduplication_key}:interaction:"
                    f"{pending['interaction_id']}"
                ),
            }
        )
        return InboundEvent.model_validate(event_payload)

    def _valid_interactions(self, inbound: InboundEvent, *, account_id: str) -> list[tuple[dict[str, str], Any]]:
        queue = self._pending_interactions.get(inbound.session.session_id)
        get_run = self._get_run
        if not queue or get_run is None:
            return []
        eligible = []
        retained = []
        for pending in queue:
            if pending["actor_id"] != inbound.actor.external_id or pending.get("account_id") != account_id:
                retained.append(pending)
                continue
            try:
                state = get_run(pending["run_id"])
            except Exception:
                retained.append(pending)
                continue
            interaction = state.pending_interaction
            expected_status = {
                "input": HubRunStatus.WAITING_FOR_INPUT,
                "confirmation": HubRunStatus.WAITING_FOR_CONFIRMATION,
            }[pending["kind"]]
            if (
                state.status != expected_status
                or interaction is None
                or str(interaction.interaction_id) != pending["interaction_id"]
            ):
                continue
            if interaction.expires_at is not None and interaction.expires_at <= utc_now():
                continue
            retained.append(pending)
            eligible.append((pending, interaction))
        if retained:
            self._pending_interactions[inbound.session.session_id] = retained
        else:
            self._pending_interactions.pop(inbound.session.session_id, None)
        return eligible

    def _remember_delivered_interaction(
        self, delivery: ResponseDelivery, *, account_id: str | None = None,
        message_id: int | None = None, message_digest: str | None = None,
    ) -> None:
        response = delivery.response
        if response.kind.value in {"final", "error"}:
            for session_id, queue in tuple(self._pending_interactions.items()):
                retained = [item for item in queue if item["run_id"] != response.run_id]
                if retained:
                    self._pending_interactions[session_id] = retained
                else:
                    self._pending_interactions.pop(session_id, None)
            return
        if response.kind.value != "interaction":
            return
        address = response.reply_target.address
        if address.get("group_id") is not None:
            session_id = f"qq:group:{address['group_id']}"
        elif address.get("user_id") is not None:
            session_id = f"qq:private:{address['user_id']}"
        else:
            return
        actor_id = qq_account_id(address.get("actor_id"))
        account_id = account_id or qq_account_id(response.reply_target.metadata.get("onebot_account_id"))
        if actor_id is None or account_id is None:
            return
        queue = self._pending_interactions.setdefault(session_id, [])
        for item in response.items:
            kind = getattr(item, "kind", None)
            if kind not in {"input_request", "confirmation_request"}:
                continue
            pending = {
                "run_id": str(response.run_id),
                "interaction_id": str(item.interaction_id),
                "kind": "input" if kind == "input_request" else "confirmation",
                "actor_id": actor_id,
                "account_id": account_id,
            }
            if message_id is not None and message_digest is not None:
                pending.update(message_id=str(message_id), message_digest=message_digest)
            if pending not in queue:
                queue.append(pending)

    def _restore_delivered_interactions(self) -> None:
        """Rebuild resumable QQ interactions from the run store and outbox."""

        list_waiting = self._list_waiting_runs
        inspect_run_responses = self._inspect_run_responses
        if list_waiting is None or inspect_run_responses is None:
            return
        self._pending_interactions.clear()
        try:
            records = list_waiting()
        except Exception as exc:
            self._record_event(
                {
                    "event": "onebot.interaction_restore_failed",
                    "component": self.component_name,
                    "stage": "list_waiting",
                    "exception_type": type(exc).__name__,
                }
            )
            return

        restored = 0
        for record in records:
            pending = record.state.pending_interaction
            root_event = record.root_event
            reply_target = root_event.reply_target
            scope = ReplyScope.for_interaction(root_event, record.trigger_event)
            if (
                pending is None
                or reply_target is None
                or scope is None
                or reply_target.adapter != NAPCAT_CONNECTOR_ID
                or reply_target.instance_id != self._connector.runtime_instance_id
                or (
                    pending.expires_at is not None
                    and pending.expires_at <= utc_now()
                )
            ):
                continue
            expected_status = {
                InteractionKind.INPUT: HubRunStatus.WAITING_FOR_INPUT,
                InteractionKind.CONFIRMATION: HubRunStatus.WAITING_FOR_CONFIRMATION,
            }[pending.kind]
            if record.state.status != expected_status:
                continue
            session_id = root_event.session.session_id
            actor_id = root_event.actor.external_id
            try:
                deliveries = inspect_run_responses(str(record.state.run_id))
            except Exception as exc:
                self._record_event(
                    {
                        "event": "onebot.interaction_restore_failed",
                        "component": self.component_name,
                        "stage": "inspect_run_responses",
                        "run_id": str(record.state.run_id),
                        "exception_type": type(exc).__name__,
                    }
                )
                continue
            delivered = False
            for delivery in deliveries:
                status = getattr(delivery.status, "value", delivery.status)
                response = delivery.response
                if (
                    status != ResponseDeliveryStatus.DELIVERED.value
                    or response is None
                    or response.kind.value != "interaction"
                    or not record.matches_response(response, record.trigger_event)
                ):
                    continue
                for item in response.items:
                    item_kind = getattr(item, "kind", None)
                    expected_item_kind = (
                        "input_request"
                        if pending.kind == InteractionKind.INPUT
                        else "confirmation_request"
                    )
                    if (
                        item_kind == expected_item_kind
                        and str(item.interaction_id) == str(pending.interaction_id)
                    ):
                        delivered = True
                        break
                if delivered:
                    break
            if not delivered:
                continue
            queue = self._pending_interactions.setdefault(session_id, [])
            restored_item = {
                "run_id": str(record.state.run_id),
                "interaction_id": str(pending.interaction_id),
                "kind": pending.kind.value,
                "actor_id": actor_id,
                "account_id": scope.self_id,
            }
            if restored_item not in queue:
                queue.append(restored_item)
                restored += 1
        if restored:
            self._record_event(
                {
                    "event": "onebot.interaction_restored",
                    "component": self.component_name,
                    "count": restored,
                }
            )

    def _interaction_delivery_account(self, response: HubResponse) -> str | None:
        account_id = qq_account_id(response.reply_target.metadata.get("onebot_account_id"))
        if account_id is not None or self._list_waiting_runs is None:
            return account_id
        # Older persisted outboxes did not carry the initiating bot account.
        # Recover it from the original Run; never substitute the current bot.
        for record in self._list_waiting_runs():
            if not record.matches_response(response, record.trigger_event):
                continue
            scope = ReplyScope.for_interaction(record.root_event, record.trigger_event)
            return scope.self_id if scope is not None else None
        return None

    def _public_media_files_match(self, attachments: tuple[AttachmentReference, ...]) -> bool:
        try:
            if self._artifact_dir is None:
                return False
            root = self._artifact_dir.resolve(strict=True)
            for attachment in attachments:
                kind, suffix, limit = PUBLIC_MEDIA_FORMATS[attachment.mime_type]
                locator, = attachment.locators
                path = root / f"{attachment.attachment_id}{suffix}"
                if (attachment.media_type.value != kind or locator.kind != AttachmentLocatorKind.LOCAL_PATH
                        or not locator.temporary or locator.value != str(path) or path.resolve(strict=True) != path
                        or not path.is_file() or not 0 < attachment.size_bytes <= limit
                        or path.stat().st_size != attachment.size_bytes):
                    return False
                with path.open("rb") as source:
                    content = source.read(limit + 1)
                if (len(content) != attachment.size_bytes
                        or hashlib.sha256(content).hexdigest() != attachment.metadata.get(PUBLIC_MEDIA_ATTACHMENT)):
                    return False
        except (KeyError, OSError, RuntimeError, TypeError, ValueError):
            return False
        return True

    def _forget_submitted_interaction(self, inbound: InboundEvent) -> None:
        payload = inbound.payload
        if not isinstance(payload, InteractionResponsePayload):
            return
        queue = self._pending_interactions.get(inbound.session.session_id)
        if not queue:
            return
        retained = [
            item
            for item in queue
            if not (
                item["run_id"] == payload.run_id
                and item["interaction_id"] == payload.interaction_id
            )
        ]
        if retained:
            self._pending_interactions[inbound.session.session_id] = retained
        else:
            self._pending_interactions.pop(inbound.session.session_id, None)

    async def _send_pending_loop(self, websocket: Any) -> None:
        active: set[asyncio.Task[None]] = set()
        try:
            while True:
                for task in tuple(active):
                    if task.done():
                        active.remove(task)
                        task.result()
                # Claim only work that has a worker now. The outbox enforces
                # path order; independent paths can send while TTS is waiting.
                while len(active) < 4:
                    deliveries = self._claim_responses(
                        adapter=NAPCAT_CONNECTOR_ID,
                        instance_id=self._connector.runtime_instance_id,
                        consumer_id=self._consumer_id,
                        limit=1,
                        lease_seconds=self._response_lease_seconds,
                    )
                    if not deliveries:
                        break
                    active.add(asyncio.create_task(
                        self._deliver_response(websocket, deliveries[0]),
                    ))
                if self._claim_outbound is not None and len(active) < 4:
                    outbound = self._claim_outbound(
                        connector_id=NAPCAT_CONNECTOR_ID,
                        connector_instance=self._connector.runtime_instance_id,
                        consumer_id=self._consumer_id,
                        limit=1,
                        lease_seconds=self._lease_seconds,
                    )
                    for intent in outbound:
                        active.add(asyncio.create_task(
                            self._deliver_outbound_intent(websocket, intent),
                        ))
                await asyncio.sleep(self._poll_interval_seconds)
        finally:
            for task in active:
                task.cancel()
            await asyncio.gather(*active, return_exceptions=True)

    async def _deliver_outbound_intent(self, websocket: Any, intent: Any) -> None:
        from ..contracts import (
            MemoryPolicy,
            OutboundIntentStatus,
            OutboundSegmentReceipt,
            OutboundSegmentStatus,
            OutputType,
            PayloadPart,
            StandardOutputAction,
            StandardTarget,
            StandardTargetKind,
        )

        if (
            self._settle_outbound is None
            or self._fail_outbound_before_send is None
            or self._begin_outbound is None
        ):
            return
        target = dict(intent.physical_target)
        target_kind = (
            StandardTargetKind.GROUP_SESSION
            if target.get("scope") == "group"
            else StandardTargetKind.DIRECT_SESSION
        )
        try:
            mention_target = getattr(intent, "mention_target", None)
            action = StandardOutputAction(
                case_id=f"run_{intent.intent_id.removeprefix('out_')}",
                connector_id=intent.connector_id,
                target=StandardTarget(
                    kind=target_kind,
                    target_id=str(target.get("group_id") or target.get("user_id")),
                    address=target,
                ),
                output_type=OutputType.SEND_MESSAGE,
                payload_parts=[
                    *([qq_outbound_mention_part(mention_target)] if mention_target is not None else []),
                    PayloadPart(part_type=PayloadPartType.TEXT, content=intent.text),
                ],
                memory_policy=MemoryPolicy.AUDIT_ONLY,
                metadata={"outbound_intent_id": intent.intent_id},
            )
            payloads = list(self._connector.onebot_actions_from_output(action))
        except Exception as exc:
            error_code = f"onebot_prepare_{type(exc).__name__}"
            self._fail_outbound_before_send(
                intent.intent_id,
                consumer_id=self._consumer_id,
                lease_id=intent.lease_id,
                error_code=error_code,
                segments=(
                    OutboundSegmentReceipt(
                        ordinal=0,
                        status=OutboundSegmentStatus.FAILED,
                        crossed_send_boundary=False,
                        error_code=error_code,
                    ),
                ),
            )
            return
        if not payloads:
            error_code = "onebot_empty_actions"
            self._fail_outbound_before_send(
                intent.intent_id,
                consumer_id=self._consumer_id,
                lease_id=intent.lease_id,
                error_code=error_code,
                segments=(
                    OutboundSegmentReceipt(
                        ordinal=0,
                        status=OutboundSegmentStatus.FAILED,
                        crossed_send_boundary=False,
                        error_code=error_code,
                    ),
                ),
            )
            return

        sending = self._begin_outbound(
            intent.intent_id,
            consumer_id=self._consumer_id,
            lease_id=intent.lease_id,
        )
        if getattr(sending, "status", None) != OutboundIntentStatus.SENDING:
            return
        receipts: list[OutboundSegmentReceipt] = []
        terminal_status = OutboundIntentStatus.ACKED
        terminal_error: str | None = None
        try:
            for index, payload in enumerate(payloads):
                echo = f"beichen:outbound:{intent.intent_id}:{uuid4().hex}"
                payload["echo"] = echo
                assert self._loop is not None
                future: asyncio.Future[dict[str, Any]] = self._loop.create_future()
                self._pending_echo[echo] = future
                proof = self._track_private_reply_send(websocket, echo, payload)
                try:
                    # Once the transport call starts, failure cannot prove that no
                    # bytes reached OneBot. Keep the terminal result conservative.
                    await websocket.send(json.dumps(payload, ensure_ascii=False))
                    result = await asyncio.wait_for(
                        future,
                        timeout=self._action_timeout_seconds,
                    )
                finally:
                    self._pending_echo.pop(echo, None)
                    self._pending_private_reply_proofs.pop(echo, None)
                action_name = str(payload.get("action") or "")
                failure = self._onebot_publication_failure(result, action=action_name)
                if failure is not None:
                    terminal_error = failure.code
                    receipts.append(
                        OutboundSegmentReceipt(
                            ordinal=index,
                            status=(
                                OutboundSegmentStatus.PUBLICATION_UNCERTAIN
                                if failure.uncertain else OutboundSegmentStatus.FAILED
                            ),
                            crossed_send_boundary=True,
                            error_code=terminal_error,
                        )
                    )
                    terminal_status = (
                        OutboundIntentStatus.PUBLICATION_UNCERTAIN
                        if failure.uncertain or any(
                            item.status == OutboundSegmentStatus.ACKED
                            for item in receipts
                        )
                        else OutboundIntentStatus.FAILED
                    )
                    break
                self._store_private_reply_proof(proof, result)
                receipt_id = str(result.get("data", {}).get("message_id"))
                receipts.append(
                    OutboundSegmentReceipt(
                        ordinal=index,
                        status=OutboundSegmentStatus.ACKED,
                        crossed_send_boundary=True,
                        platform_receipt_id=receipt_id,
                    )
                )
        except asyncio.TimeoutError:
            terminal_error = "onebot_publication_uncertain_timeout"
            terminal_status = OutboundIntentStatus.PUBLICATION_UNCERTAIN
            receipts.append(
                OutboundSegmentReceipt(
                    ordinal=len(receipts),
                    status=OutboundSegmentStatus.PUBLICATION_UNCERTAIN,
                    crossed_send_boundary=True,
                    error_code=terminal_error,
                )
            )
        except Exception as exc:
            terminal_error = f"onebot_send_{type(exc).__name__}"
            terminal_status = OutboundIntentStatus.PUBLICATION_UNCERTAIN
            receipts.append(
                OutboundSegmentReceipt(
                    ordinal=len(receipts),
                    status=OutboundSegmentStatus.PUBLICATION_UNCERTAIN,
                    crossed_send_boundary=True,
                    error_code=terminal_error,
                )
            )
        self._settle_outbound(
            intent.intent_id,
            status=terminal_status,
            error_code=terminal_error,
            partial_delivery=any(
                item.status == OutboundSegmentStatus.ACKED for item in receipts
            ),
            segments=tuple(receipts),
        )

    async def _deliver_response(
        self,
        websocket: Any,
        delivery: ResponseDelivery,
    ) -> None:
        publication_started = False
        delivery_settled = False
        public_media_account = None
        public_media = tuple(item.attachment for item in delivery.response.items
                             if item.kind == "attachment" and PUBLIC_MEDIA_ATTACHMENT in item.attachment.metadata)
        try:
            if self._response_cancelled(delivery):
                self._mark_delivery_failed(delivery, retryable=False, error_code="response_cancelled")
                return
            account_id = None
            interaction_message_id = None
            interaction_message_digest = None
            if public_media:
                media_bot = qq_account_id(delivery.response.reply_target.metadata.get("onebot_account_id"))
                if media_bot is None or not await asyncio.to_thread(self._public_media_files_match, public_media):
                    self._mark_delivery_failed(delivery, retryable=False, error_code="onebot_public_media_unverified")
                    return
                public_media_account = self._quote_read_context(websocket, media_bot)
                try:
                    await public_media_account.verify_account()
                except ForwardUnavailable:
                    self._mark_delivery_failed(delivery, retryable=False, error_code="onebot_public_media_account_unverified")
                    return
            if delivery.response.kind.value == "interaction":
                account_id = await asyncio.to_thread(self._interaction_delivery_account, delivery.response)
                if account_id is None:
                    self._mark_delivery_failed(delivery, retryable=False, error_code="onebot_interaction_account_unverified")
                    return
                await self._quote_read_context(websocket, account_id).verify_account()
            action = self._connector.reply_output_action(delivery.response)
            if (
                str(delivery.response.kind) in {"progress", "final"}
                and delivery.response.metadata.get("automatic_speech_disabled") is not True
                and (self._automatic_speech_enabled is None
                     or self._automatic_speech_enabled(delivery.response))
            ):
                action = await self._with_speech_output(
                    action,
                    delivery.response.response_id,
                    delivery=delivery,
                )
            results: list[dict[str, Any]] = []
            payloads = self._connector.onebot_actions_from_output(action)
            if public_media:
                typed_files = [segment["data"].get("file") for payload in payloads
                    for segment in payload.get("params", {}).get("message", ())
                    if segment.get("type") in {"image", "video"}]
                if any(item.locators[0].value not in typed_files for item in public_media):
                    self._mark_delivery_failed(delivery, retryable=False, error_code="onebot_public_media_unverified")
                    return
            single_message = sum(payload.get("action") in _MESSAGE_SEND_ACTIONS for payload in payloads) == 1
            self._inline_speech_output_payloads(
                payloads,
                delivery.response.response_id,
            )
            send_deadline = time.monotonic() + self._delivery_send_budget
            for index, payload in enumerate(payloads):
                if public_media_account is not None and not public_media_account.still_current():
                    if publication_started:
                        self._mark_delivery_publication_uncertain(delivery, error_code="onebot_public_media_account_changed")
                    else:
                        self._mark_delivery_failed(delivery, retryable=False, error_code="onebot_public_media_account_changed")
                    self._cleanup_speech_output(delivery.response.response_id)
                    return
                if self._response_cancelled(delivery):
                    if publication_started:
                        self._mark_delivery_publication_uncertain(
                            delivery, error_code="onebot_cancelled_after_partial_publication",
                        )
                    else:
                        self._mark_delivery_failed(
                            delivery, retryable=False, error_code="response_cancelled",
                        )
                    self._cleanup_speech_output(delivery.response.response_id)
                    return
                echo = f"beichen:{delivery.response.response_id}:{uuid4().hex}"
                payload["echo"] = echo
                self._record_event(
                    {
                        "event": "onebot.response.sending",
                        "component": self.component_name,
                        "response_id": delivery.response.response_id,
                        "run_id": delivery.response.run_id,
                        "onebot_action": self._redacted_inline_audio_for_trace(
                            payload
                        ),
                        "standard_output_action": self._redacted_inline_audio_for_trace(
                            action.model_dump(mode="json")
                        ),
                    }
                )
                assert self._loop is not None
                future: asyncio.Future[dict[str, Any]] = self._loop.create_future()
                self._pending_echo[echo] = future
                proof = self._track_private_reply_send(websocket, echo, payload)
                try:
                    if not publication_started:
                        self._mark_delivery_publication_started(delivery)
                        publication_started = True
                    remaining = send_deadline - time.monotonic()
                    if remaining <= 0:
                        raise asyncio.TimeoutError
                    await asyncio.wait_for(
                        websocket.send(json.dumps(payload, ensure_ascii=False)),
                        timeout=remaining,
                    )
                    result = await asyncio.wait_for(
                        future,
                        timeout=min(self._action_timeout_seconds, max(0, send_deadline - time.monotonic())),
                    )
                finally:
                    self._pending_echo.pop(echo, None)
                    self._pending_private_reply_proofs.pop(echo, None)
                action_name = str(payload.get("action") or "")
                failure = self._onebot_publication_failure(result, action=action_name)
                if failure is not None:
                    try:
                        if failure.uncertain or results:
                            # An unconfirmed action or a confirmed earlier segment
                            # prevents declaring the whole response unsent.
                            self._mark_delivery_publication_uncertain(
                                delivery,
                                error_code=failure.code,
                            )
                            self._record_error(
                                "onebot.response.publication_uncertain",
                                {
                                    "reason": (
                                        "action_response_unconfirmed"
                                        if failure.uncertain else "partial_action_rejected"
                                    ),
                                    "response_id": delivery.response.response_id,
                                    "run_id": delivery.response.run_id,
                                    "onebot_action": action_name,
                                },
                            )
                        else:
                            self._mark_delivery_failed(
                                delivery,
                                retryable=False,
                                error_code=failure.code,
                            )
                        delivery_settled = True
                    finally:
                        self._cleanup_speech_output(delivery.response.response_id)
                    return
                self._store_private_reply_proof(proof, result)
                if account_id is not None and single_message and action_name in _MESSAGE_SEND_ACTIONS:
                    interaction_message_id = onebot_message_id(result["data"].get("message_id"))
                    interaction_message_digest = private_reply_body_digest(payload["params"].get("message"))
                results.append(result)
                delay = self._connector.segment_delay_seconds(index + 1)
                if delay > 0 and index + 1 < len(payloads):
                    await asyncio.wait_for(
                        asyncio.sleep(delay),
                        timeout=max(0, send_deadline - time.monotonic()),
                    )
            ack_arguments = {
                "consumer_id": self._consumer_id,
                "lease_id": delivery.lease_id,
            }
            output_modality = self._speech_output_modality(action)
            if output_modality is not None:
                ack_arguments["output_modality"] = output_modality
            self._ack_response(
                delivery.response.response_id,
                **ack_arguments,
            )
            delivery_settled = True
            speech_error = self._speech_output_errors.get(delivery.response.response_id)
            self._remember_delivered_interaction(
                delivery, account_id=account_id, message_id=interaction_message_id, message_digest=interaction_message_digest,
            )
            self._cleanup_speech_output(delivery.response.response_id)
            with self._lock:
                self._delivered_responses += 1
                self._last_delivery_at = time.time()
            self._record_event(
                {
                    "event": "onebot.response.delivered",
                    "component": self.component_name,
                    "response_id": delivery.response.response_id,
                    "run_id": delivery.response.run_id,
                    "onebot_data": [item.get("data") for item in results],
                }
            )
            if speech_error is not None and results:
                self._report_speech_failure(delivery.response, speech_error)
            return
        except asyncio.CancelledError:
            self._cleanup_speech_output(delivery.response.response_id)
            raise
        except asyncio.TimeoutError:
            try:
                if publication_started:
                    self._mark_delivery_publication_uncertain(
                        delivery,
                        error_code="onebot_publication_uncertain_timeout",
                    )
                    self._record_error(
                        "onebot.response.publication_uncertain",
                        {
                            "reason": "action_response_timeout",
                            "response_id": delivery.response.response_id,
                            "run_id": delivery.response.run_id,
                        },
                    )
                else:
                    self._mark_delivery_failed(
                        delivery,
                        retryable=not public_media,
                        error_code="onebot_prepare_timeout",
                        retry_delay_seconds=1.0,
                    )
            finally:
                self._cleanup_speech_output(delivery.response.response_id)
        except Exception as exc:
            error_code = f"onebot_send_{type(exc).__name__}"
            if delivery_settled:
                self._cleanup_speech_output(delivery.response.response_id)
                self._record_error(
                    "onebot.response.post_terminal_followup_failed",
                    {
                        "exception_type": type(exc).__name__,
                        "exception_message": str(exc),
                        "response_id": delivery.response.response_id,
                        "run_id": delivery.response.run_id,
                    },
                )
                return
            if publication_started:
                self._mark_delivery_publication_uncertain(
                    delivery,
                    error_code=error_code,
                )
                self._record_error(
                    "onebot.response.publication_uncertain",
                    {
                        "reason": "transport_exception",
                        "exception_type": type(exc).__name__,
                        "exception_message": str(exc),
                        "response_id": delivery.response.response_id,
                        "run_id": delivery.response.run_id,
                    },
                )
                self._cleanup_speech_output(delivery.response.response_id)
                return
            self._mark_delivery_failed(
                delivery,
                retryable=not public_media,
                error_code=error_code,
                retry_delay_seconds=1.0,
            )
            self._record_error(
                "onebot.response.send_failed",
                {
                    "exception_type": type(exc).__name__,
                    "exception_message": str(exc),
                    "response_id": delivery.response.response_id,
                },
            )
        finally:
            self._prune_response_models(str(delivery.response.run_id))

    def _report_speech_failure(self, response: HubResponse, error_code: str) -> None:
        callback = self._speech_failure_feedback
        if callback is None or error_code in {"speech.model_admission_unavailable", "speech.inference_result_unknown"}:
            return
        # Admission happens after delivery is committed and observed. Even a
        # follow-up timeout is not a OneBot send timeout and must not retry text.
        try:
            submission = callback(response, error_code)
        except Exception as exc:
            self._record_error("speech.feedback_failed", {
                "stage": "speech_feedback_submit",
                "response_id": response.response_id,
                "run_id": response.run_id,
                "exception_type": type(exc).__name__,
                **({"error_code": exc.code} if isinstance(exc, HubRuntimeError) else {}),
            }, run_id=response.run_id)
        else:
            if isinstance(submission, SubmissionResult) and submission.accepted:
                self._record_event({
                    "event": "speech.feedback_submitted",
                    "component": self.component_name,
                    "response_id": response.response_id,
                    "run_id": submission.run_id,
                    "event_id": submission.event_id,
                })

    def _response_cancelled(self, delivery: ResponseDelivery) -> bool:
        if self._is_response_cancelled is not None:
            return self._is_response_cancelled(delivery.response)
        if self._get_run is None:
            return False
        state = self._get_run(delivery.response.run_id)
        return state is not None and state.status == HubRunStatus.CANCELLED

    async def _with_speech_output(
        self, action: Any, response_id: str, *, delivery: ResponseDelivery | None = None,
    ) -> Any:
        from ..contracts import AttachmentLocator, AttachmentReference

        settings = self._settings_store.load()
        speech = settings.speech
        if any(part.part_type in {PayloadPartType.VOICE, PayloadPartType.AUDIO}
               for part in action.payload_parts):
            return action
        text = "\n".join(
            part.content or ""
            for part in action.payload_parts
            if part.part_type == PayloadPartType.TEXT
        ).strip()
        if not text:
            return action
        prepared = delivery.prepared_delivery if delivery is not None else None
        if prepared is None and (not speech.tts_enabled or self._synthesize_text is None):
            return action
        models = None
        if delivery is not None:
            with self._lock:
                models = self._response_models.get(str(delivery.response.run_id))
        if models is not None and models.speech is not None:
            if prepared is None and not models.speech.tts_enabled:
                return action
            speech = models.speech

        def save(preparation: dict[str, Any]) -> None:
            if delivery is not None and self._save_response_preparation is not None:
                self._save_response_preparation(
                    response_id, consumer_id=self._consumer_id,
                    lease_id=delivery.lease_id, prepared_delivery=preparation,
                )

        if prepared is not None and prepared.get("speech_error"):
            self._speech_output_errors[response_id] = safe_speech_preparation_error(prepared["speech_error"])
            return action
        local = self._speech_output_paths.get(response_id)
        if prepared is not None:
            attachments = prepared.get("attachments") or []
            if not attachments:
                return action
            attachment = AttachmentReference.model_validate(attachments[0])
            try:
                local = Path(next(locator.value for locator in attachment.locators
                                  if str(locator.kind) == "local_path")).resolve(strict=True)
            except (OSError, StopIteration):
                self._speech_output_errors[response_id] = "speech.synthesis_output_invalid"
                return action
            self._speech_output_paths[response_id] = local
        elif local is None or not local.is_file():
            synthesis_started = time.monotonic()
            synthesis_stage = "speech_delivery_wait"
            try:
                if self._capture_model_snapshot is not None and models is None:
                    raise SpeechServiceError("speech.model_admission_unavailable")
                kwargs = {}
                if models is not None:
                    if response_id in models.synthesis_started:
                        raise SpeechServiceError("speech.inference_result_unknown")
                    models.synthesis_started.add(response_id)
                    kwargs["_model_snapshot"] = models.snapshot
                timeout = self._speech_timeout_seconds
                if self._synthesis_delivery_timeout is not None:
                    timeout = self._synthesis_delivery_timeout(timeout, models.snapshot if models is not None else None)
                path = await self._tts_call.call_async(
                    self._synthesize_text,
                    text,
                    None,
                    None,
                    None,
                    speech.tts_audio_format,
                    timeout=timeout,
                    **kwargs,
                )
                synthesis_stage = "speech_output_artifact"
                local = Path(path).resolve(strict=True)
            except Exception as exc:
                diagnostic = speech_preparation_diagnostic(
                    exc,
                    stage="speech_delivery_queue" if isinstance(exc, BlockingCallBusy) else synthesis_stage,
                    started_at=synthesis_started, text_chars=len(text),
                )
                error_code = diagnostic["error_code"]
                save({"attachments": [], "speech_error": error_code})
                self._speech_output_errors[response_id] = error_code
                self._record_error("onebot.speech.synthesis_failed", {
                    **diagnostic,
                    "response_id": response_id,
                    **({"run_id": delivery.response.run_id} if delivery is not None else {}),
                }, run_id=delivery.response.run_id if delivery is not None else None)
                return action
            self._speech_output_paths[response_id] = local
        if prepared is None:
            attachment = AttachmentReference(
                media_type="audio", filename=local.name, mime_type="audio/wav",
                size_bytes=local.stat().st_size,
                locators=[AttachmentLocator(kind="local_path", value=str(local))],
            )
            save({"attachments": [attachment.model_dump(mode="json")],
                  "speech_error": None, "tts_dual_output": speech.tts_dual_output})
        self._speech_output_inline_values[response_id] = self._inline_audio_value_for_onebot(local)
        voice = PayloadPart(
            part_type=PayloadPartType.VOICE,
            asset_ref=AssetRef(
                asset_id=f"tts-{response_id}", media_type="audio", uri=str(local),
                mime_type="audio/wav", filename=local.name,
                size_bytes=local.stat().st_size, temporary=True,
            ),
            # Generated speech is a separate physical message in dual mode.
            metadata={"beichen_generated_tts": True},
        )
        dual_output = (prepared or {}).get("tts_dual_output", speech.tts_dual_output)
        original = (list(action.payload_parts) if dual_output else [
            part for part in action.payload_parts if part.part_type != PayloadPartType.TEXT
        ])
        return action.model_copy(update={"payload_parts": [*original, voice]})

    def _inline_audio_value_for_onebot(self, local: Path) -> str:
        maximum_bytes = self._speech_output_inline_maximum_bytes()
        if not local.is_file():
            raise ValueError("OneBot speech output artifact is unavailable")
        if local.stat().st_size > maximum_bytes:
            raise ValueError("OneBot speech output exceeds inline size limit")
        with local.open("rb") as source:
            content = source.read(maximum_bytes + 1)
        if not content or len(content) > maximum_bytes:
            raise ValueError("OneBot speech output size is invalid")
        return "base64://" + base64.b64encode(content).decode("ascii")

    def _inline_speech_output_payloads(
        self,
        payloads: list[dict[str, Any]],
        response_id: str,
    ) -> None:
        inline_value = self._speech_output_inline_values.get(response_id)
        local = self._speech_output_paths.get(response_id)
        if inline_value is None or local is None:
            return
        local_value = str(local)
        for payload in payloads:
            params = payload.get("params")
            if not isinstance(params, dict):
                continue
            message = params.get("message")
            if not isinstance(message, list):
                continue
            for segment in message:
                if not isinstance(segment, dict) or segment.get("type") != "record":
                    continue
                data = segment.get("data")
                if isinstance(data, dict) and str(data.get("file") or "") == local_value:
                    data["file"] = inline_value

    @classmethod
    def _redacted_inline_audio_for_trace(cls, value: Any) -> Any:
        if isinstance(value, dict):
            return {
                key: cls._redacted_inline_audio_for_trace(item)
                for key, item in value.items()
            }
        if isinstance(value, list):
            return [cls._redacted_inline_audio_for_trace(item) for item in value]
        if isinstance(value, str) and value.startswith("base64://"):
            return f"base64://<redacted:{len(value) - len('base64://')} chars>"
        if (
            isinstance(value, str)
            and value.startswith("data:")
            and ";base64," in value
        ):
            return f"data:<base64 redacted:{len(value)} chars>"
        return value

    @staticmethod
    def _speech_output_modality(action: Any) -> OutputDeliveryModality | None:
        kinds = {part.part_type for part in action.payload_parts}
        if PayloadPartType.VOICE not in kinds:
            return None
        if PayloadPartType.TEXT in kinds:
            return OutputDeliveryModality.TEXT_AND_VOICE
        return OutputDeliveryModality.VOICE

    def _cleanup_speech_output(self, response_id: str) -> None:
        self._speech_output_inline_values.pop(response_id, None)
        self._speech_output_errors.pop(response_id, None)
        path = self._speech_output_paths.pop(response_id, None)
        if path is not None and self._save_response_preparation is None:
            path.unlink(missing_ok=True)

    def _cleanup_all_speech_outputs(self) -> None:
        paths = tuple(self._speech_output_paths.values())
        self._speech_output_paths.clear()
        self._speech_output_inline_values.clear()
        self._speech_output_errors.clear()
        if self._save_response_preparation is None:
            for path in paths:
                path.unlink(missing_ok=True)

    def _mark_delivery_failed(
        self,
        delivery: ResponseDelivery,
        *,
        retryable: bool,
        error_code: str,
        retry_delay_seconds: float = 0,
    ) -> None:
        with self._lock:
            self._failed_deliveries += 1
        self._nack_response(
            delivery.response.response_id,
            consumer_id=self._consumer_id,
            lease_id=delivery.lease_id,
            retryable=retryable,
            error_code=error_code,
            retry_delay_seconds=retry_delay_seconds,
        )

    def _mark_delivery_publication_started(
        self,
        delivery: ResponseDelivery,
    ) -> None:
        if self._mark_response_publication_started is None:
            raise RuntimeError("response_publication_checkpoint_unavailable")
        self._mark_response_publication_started(
            delivery.response.response_id,
            consumer_id=self._consumer_id,
            lease_id=delivery.lease_id,
        )

    def _mark_delivery_publication_uncertain(
        self,
        delivery: ResponseDelivery,
        *,
        error_code: str,
    ) -> None:
        if self._mark_response_publication_uncertain is None:
            raise RuntimeError("response_publication_checkpoint_unavailable")
        with self._lock:
            self._failed_deliveries += 1
        self._mark_response_publication_uncertain(
            delivery.response.response_id,
            consumer_id=self._consumer_id,
            lease_id=delivery.lease_id,
            error_code=error_code,
        )

    def _fail_pending_echoes(self, reason: str, *, websocket: Any) -> None:
        for echo, future in list(self._pending_echo.items()):
            bound = self._generation_bound_echoes.get(echo)
            if bound is not None and websocket is not bound[0]:
                continue
            if not future.done():
                future.set_exception(RuntimeError(reason))
            self._pending_echo.pop(echo, None)

    def _stable_event_id(self, payload: dict[str, Any]) -> str:
        identity_keys = (
            "post_type",
            "message_type",
            "message_id",
            "event_id",
            "time",
            "self_id",
            "user_id",
            "group_id",
            "request_type",
            "notice_type",
            "sub_type",
        )
        identity = {
            key: payload[key]
            for key in identity_keys
            if payload.get(key) is not None
        }
        if payload.get("message_id") is None and payload.get("event_id") is None:
            identity["raw_payload_sha256"] = self._json_sha256(payload)
        return "onebot:" + self._json_sha256(
            {
                "connector_id": self._connector.connector_id,
                "connector_instance_id": self._connector.runtime_instance_id,
                "protocol_identity": identity,
            }
        )

    def _config_revision(self) -> str:
        settings = self._settings_store.load()
        if hasattr(settings, "model_dump"):
            payload = settings.model_dump(mode="json")
        else:
            payload = vars(settings)
        return self._json_sha256(payload)

    @staticmethod
    def _json_sha256(payload: Any) -> str:
        serialized = json.dumps(
            payload,
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
            allow_nan=False,
            default=str,
        )
        return hashlib.sha256(serialized.encode("utf-8")).hexdigest()

    def _authorized(self, websocket: Any, path: str, *, token: str | None) -> bool:
        if not token:
            return True
        parsed = urlparse(path)
        query_values = parse_qs(parsed.query).get("access_token") or []
        query_token = query_values[0] if query_values else None
        if query_token == token:
            return True
        headers = getattr(websocket, "request_headers", None)
        request = getattr(websocket, "request", None)
        if headers is None and request is not None:
            headers = getattr(request, "headers", None)
        authorization = headers.get("Authorization") if headers else None
        return authorization == f"Bearer {token}"

    @classmethod
    def _is_native_loopback_onebot(cls, websocket: Any) -> bool:
        remote = getattr(websocket, "remote_address", None)
        if not isinstance(remote, tuple) or not remote or cls._onebot_handshake_account(websocket) is None:
            return False
        try:
            address = ipaddress.ip_address(remote[0])
        except ValueError:
            return False
        mapped = getattr(address, "ipv4_mapped", None)
        return address.is_loopback or (mapped is not None and mapped.is_loopback)

    @staticmethod
    def _onebot_handshake_account(websocket: Any) -> str | None:
        try:
            headers = getattr(websocket, "request_headers", None)
            if headers is None:
                headers = getattr(getattr(websocket, "request", None), "headers", None)
            return qq_account_id(headers.get("X-Self-ID")) if headers is not None else None
        except (LookupError, ValueError):
            return None

    def _track_private_reply_send(
        self, websocket: Any, echo: str, payload: dict[str, Any],
    ) -> _OneBotPrivateReplyProof | None:
        if self._ingress_repository is None or payload.get("action") != "send_private_msg":
            return None
        try:
            generation = self._connection_generation
            if self._quote_origin(websocket, generation) != _TRUSTED_QUOTE_ORIGIN:
                return None
            account = self._onebot_handshake_account(websocket)
            login = self._login_identity
            if not account or (login is not None and login.user_id != account):
                return None
            params = payload["params"]
            peer = qq_account_id(params.get("user_id"))
            digest = private_reply_body_digest(params.get("message"))
            if not peer or peer == account or not digest:
                return None
            proof = _OneBotPrivateReplyProof(websocket, generation, account, peer, digest)
            self._pending_private_reply_proofs[echo] = proof
            return proof
        except Exception:
            # Optional quote evidence must never prevent an established send.
            return None

    def _store_private_reply_proof(
        self, proof: _OneBotPrivateReplyProof | None, result: dict[str, Any],
    ) -> None:
        repository = self._ingress_repository
        if repository is None or proof is None or proof.confirmed_at is None:
            return
        try:
            data = result.get("data")
            if not isinstance(data, dict) or type(result.get("retcode")) is not int:
                return
            reference = onebot_message_id(data.get("message_id"))
            if reference is None:
                return
            future = self._reply_receipt_call.submit(
                repository.bind_onebot_private_reply_receipt,
                connector_instance_id=self._connector.runtime_instance_id,
                self_id=proof.self_id,
                message_id=reference,
                peer_id=proof.peer_id,
                body_sha256=proof.body_sha256,
                observed_at_unix=proof.confirmed_at,
            )
            future.add_done_callback(self._reply_receipt_write_done)
        except Exception as exc:
            self._record_error("onebot.reply.receipt_write_failed", {"exception_type": type(exc).__name__})

    def _reply_receipt_write_done(self, future: Any) -> None:
        if not future.cancelled() and (exc := future.exception()) is not None:
            self._record_error("onebot.reply.receipt_write_failed", {"exception_type": type(exc).__name__})

    @staticmethod
    def _connection_path(websocket: Any, path: str | None) -> str:
        if path is not None:
            return path
        request = getattr(websocket, "request", None)
        if request is not None and getattr(request, "path", None) is not None:
            return str(request.path)
        return str(getattr(websocket, "path", ""))

    @classmethod
    def _onebot_action_succeeded(
        cls,
        payload: dict[str, Any],
        *,
        action: str = "",
    ) -> bool:
        status_present = payload.get("status") is not None
        status_ok = status_present and str(payload.get("status")).lower() == "ok"
        retcode_present = payload.get("retcode") is not None
        retcode = payload.get("retcode")
        retcode_ok = (
            retcode_present
            and not isinstance(retcode, bool)
            and retcode == 0
        )
        if (status_present and not status_ok) or (retcode_present and not retcode_ok):
            return False
        if action in _MESSAGE_SEND_ACTIONS:
            return status_ok and retcode_ok and cls._valid_message_id(payload)
        return status_ok or retcode_ok

    @classmethod
    def _onebot_publication_failure(
        cls,
        payload: dict[str, Any],
        *,
        action: str,
    ) -> _OneBotPublicationFailure | None:
        if cls._onebot_action_succeeded(payload, action=action):
            return None
        if action in _MESSAGE_SEND_ACTIONS:
            status = payload.get("status")
            status = status.lower() if isinstance(status, str) else None
            retcode = payload.get("retcode")
            explicitly_rejected = (
                status == "failed"
                and (retcode is None or (type(retcode) is int and retcode != 0))
                and not cls._valid_message_id(payload)
            )
            if not explicitly_rejected:
                code = "onebot_publication_uncertain_response"
                if status == "ok" and not isinstance(retcode, bool) and retcode == 0:
                    code = "onebot_message_id_missing"
                return _OneBotPublicationFailure(code, uncertain=True)
        return _OneBotPublicationFailure(
            cls._onebot_error_code(payload, action=action), uncertain=False,
        )

    @classmethod
    def _onebot_error_code(
        cls,
        payload: dict[str, Any],
        *,
        action: str = "",
    ) -> str:
        retcode = payload.get("retcode")
        status = payload.get("status")
        wording = payload.get("wording")
        status_ok = status is not None and str(status).lower() == "ok"
        retcode_ok = (
            retcode is not None
            and not isinstance(retcode, bool)
            and retcode == 0
        )
        if retcode is not None and not retcode_ok:
            return f"onebot_retcode_{retcode}"
        if status is not None and not status_ok:
            return f"onebot_status_{status}"
        if action in _MESSAGE_SEND_ACTIONS:
            if status is None:
                return "onebot_status_missing"
            if retcode is None:
                return "onebot_retcode_missing"
            if not cls._valid_message_id(payload):
                return "onebot_message_id_missing"
        if wording:
            return str(wording)
        return "onebot_action_failed"

    @staticmethod
    def _valid_message_id(payload: dict[str, Any]) -> bool:
        data = payload.get("data")
        if not isinstance(data, dict):
            return False
        message_id = data.get("message_id")
        if isinstance(message_id, bool) or message_id is None:
            return False
        if isinstance(message_id, int):
            return message_id != 0
        return isinstance(message_id, str) and bool(message_id.strip())

    def _record_quote_outcome(self, name: str, payload: dict[str, Any]) -> None:
        if payload["reasons"] == ["some_content_unavailable"]:
            self._record_event({"event": name, "component": self.component_name, **payload})
        else:
            self._record_error(name, payload)

    def _record_event(self, payload: dict[str, Any]) -> None:
        if self._recorder is None:
            return
        try:
            self._recorder.record_process_event(payload)
        except Exception:
            return

    def _record_error(self, name: str, payload: dict[str, Any], *, run_id: str | None = None) -> None:
        if self._recorder is None:
            return
        try:
            self._recorder.record_error(
                name=name,
                source_component=self.component_name,
                payload=payload,
                **({"run_id": run_id} if run_id is not None else {}),
            )
        except Exception:
            return
