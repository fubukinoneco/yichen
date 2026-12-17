from __future__ import annotations

import base64
import hashlib
import json
import math
import random
import re
import threading
import time
import unicodedata
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Literal
from uuid import uuid4

from pydantic import Field, ValidationError, field_validator, model_validator

from ..contracts import (
    AssetRef,
    AttachmentLocatorKind,
    ConnectorManifest,
    ConnectorSource,
    ConnectorTrustLevel,
    ConnectorType,
    HubResponse,
    HubResponseKind,
    InformationType,
    MemoryPolicy,
    OutputType,
    PayloadPart,
    PayloadPartType,
    ReplyPolicy,
    ReplyTarget,
    RoutingPolicy,
    StandardActor,
    StandardActorKind,
    StandardInformation,
    StandardOutputAction,
    StandardTarget,
    StandardTargetKind,
    ToolHint,
)
from ..contracts.common import ContractModel
from ..contracts.connector import ReplyDecision, ReplyDecisionReason
from .bridge import ConnectorRuntimeBridge
from .interaction_text import render_interaction_notice


NAPCAT_CONNECTOR_ID = "napcat.qq.main"
QQ_REPLY_MENTION_ACTOR = "onebot_reply_mention_actor_v1"
_QQ_MENTION_ACCOUNT = re.compile(r"[1-9][0-9]{0,19}")
_QQ_REPLY_MENTION = re.compile(r"\A\[\[@qq:([1-9][0-9]{0,19})\]\][ \t]+")


def qq_reply_mention_actor(target: ReplyTarget | None) -> str | None:
    if target is None or target.adapter != NAPCAT_CONNECTOR_ID or target.address.get("scope") != "group":
        return None
    actor = target.metadata.get(QQ_REPLY_MENTION_ACTOR)
    if isinstance(actor, str) and _QQ_MENTION_ACCOUNT.fullmatch(actor) and target.address.get("actor_id") == actor:
        return actor
    return None


def qq_outbound_mention_part(account: str) -> PayloadPart:
    return PayloadPart(
        part_type=PayloadPartType.MENTION,
        content=account,
        metadata={"target_kind": "user", "external_id": account},
    )


class NapCatSettingsCorruptError(ValueError):
    """An existing NapCat settings file cannot safely be used or replaced."""

    code = "beichen.napcat_settings.corrupt"

    def __init__(self, *, path: Path, reason: str) -> None:
        self.path = path
        self.reason = reason
        super().__init__(f"NapCat QQ settings are corrupt ({reason}).")


class NapCatSettingsRevisionConflictError(ValueError):
    """A prepared settings candidate no longer matches the stored revision."""

    code = "beichen.napcat_settings.revision_conflict"

    def __init__(self, *, expected_revision: str, actual_revision: str) -> None:
        self.expected_revision = expected_revision
        self.actual_revision = actual_revision
        super().__init__("NapCat QQ settings changed before commit.")


class NapCatReverseWebSocketConfig(ContractModel):
    host: str = "0.0.0.0"
    port: int = Field(default=6199, ge=1, le=65535)
    path: str = "/ws"
    token: str | None = None
    heartbeat_interval_ms: int = Field(default=1000, ge=100)
    reconnect_interval_ms: int = Field(default=1000, ge=100)

    @field_validator("host")
    @classmethod
    def validate_host(cls, value: str) -> str:
        value = value.strip()
        if (
            not value
            or len(value) > 255
            or any(character.isspace() for character in value)
        ):
            raise ValueError("reverse WebSocket host is invalid")
        return value

    @field_validator("path")
    @classmethod
    def validate_path(cls, value: str) -> str:
        if (
            not value.startswith("/")
            or len(value) > 256
            or any(character.isspace() or character in "?#" for character in value)
        ):
            raise ValueError("reverse WebSocket path is invalid")
        return value

    @field_validator("token")
    @classmethod
    def validate_token(cls, value: str | None) -> str | None:
        if value is None:
            return None
        if len(value) > 2048 or any(
            ord(character) < 32 or ord(character) == 127 for character in value
        ):
            raise ValueError("reverse WebSocket token is invalid")
        return value or None

    @property
    def url_hint(self) -> str:
        return f"ws://<host>:{self.port}{self.path}"


class NapCatReplyConfig(ContractModel):
    meme_enabled: bool = True
    private_always_reply: bool = True
    group_reply_on_mention: bool = True
    group_random_reply_rate: float = Field(default=0.0, ge=0.0, le=1.0)
    group_regex_triggers: list[str] = Field(
        default_factory=lambda: ["\u0040\u673a\u5668\u4eba"]
    )
    wake_words: list[str] = Field(default_factory=list)
    refused_qq_ids: list[str] = Field(default_factory=list)
    ignore_at_all: bool = True
    at_sender_on_reply: bool = False
    quote_sender_on_reply: bool = False
    text_prefix: str = ""
    forward_text_threshold: int = Field(default=1500, ge=0)

    @model_validator(mode="before")
    @classmethod
    def remove_retired_self_message_option(cls, value: Any) -> Any:
        if isinstance(value, dict):
            value = dict(value)
            value.pop("ignore_self_messages", None)
        return value

    @field_validator("refused_qq_ids", mode="before")
    @classmethod
    def normalize_refused_qq_ids(cls, value: Any) -> list[str]:
        if value is None:
            return []
        raw_items = value.split(";") if isinstance(value, str) else value
        if not isinstance(raw_items, list):
            raw_items = [raw_items]
        result: list[str] = []
        for item in raw_items:
            normalized = str(item).strip()
            if normalized and normalized not in result:
                result.append(normalized)
        return result


class NapCatSpeechConfig(ContractModel):
    stt_enabled: bool = False
    stt_operation_profile_id: Literal["stt"] = "stt"
    stt_provider_id: str = "local"
    # Read-only migration inputs. Connector instances no longer choose models;
    # the LLM core resolves the fixed STT/TTS operation roles at invocation.
    stt_channel_id: str | None = Field(default=None, exclude=True, repr=False)
    stt_model_id: str | None = Field(default=None, exclude=True, repr=False)
    stt_language: str = "zh-CN"
    record_allowed_roots: list[str] = Field(default_factory=list)
    tts_enabled: bool = False
    tts_operation_profile_id: Literal["tts"] = "tts"
    tts_provider_id: str = "local"
    tts_channel_id: str | None = Field(default=None, exclude=True, repr=False)
    tts_model_id: str | None = Field(default=None, exclude=True, repr=False)
    tts_voice_id: str | None = "speaker-66"
    tts_audio_format: str = "wav"
    tts_dual_output: bool = True

    @field_validator("tts_voice_id")
    @classmethod
    def validate_voice_id(cls, value: str | None) -> str | None:
        if value is None:
            return None
        if not re.fullmatch(
            r"speaker-(?:[0-9]|[1-9][0-9]|1[0-6][0-9]|17[0-3])",
            value,
        ):
            raise ValueError("TTS voice must use speaker-0 through speaker-173")
        return value

    @field_validator("record_allowed_roots")
    @classmethod
    def validate_record_allowed_roots(cls, value: list[str]) -> list[str]:
        normalized: list[str] = []
        for item in value:
            path = Path(item).expanduser()
            if not path.is_absolute():
                raise ValueError("NapCat record roots must be absolute paths")
            text = str(path)
            if text not in normalized:
                normalized.append(text)
        return normalized

    @model_validator(mode="before")
    @classmethod
    def _migrate_mock_models(cls, value: Any) -> Any:
        if not isinstance(value, dict):
            return value
        normalized = dict(value)
        if normalized.get("stt_provider_id") in {"mock", "local_speech"}:
            normalized["stt_provider_id"] = "local"
        if normalized.get("stt_channel_id") in {
            "mock_speech",
            "local_speech",
            "local_placeholder",
        }:
            normalized["stt_channel_id"] = "local_stt"
        if normalized.get("stt_model_id") == "mock_stt":
            normalized["stt_model_id"] = "sensevoice_zh_int8"
        if normalized.get("tts_provider_id") in {"mock", "local_speech"}:
            normalized["tts_provider_id"] = "local"
        if normalized.get("tts_channel_id") in {
            "mock_speech",
            "local_speech",
            "local_placeholder",
        }:
            normalized["tts_channel_id"] = "local_tts"
        if normalized.get("tts_model_id") == "mock_tts":
            normalized["tts_model_id"] = "vits_aishell3_zh_int8"
        if not isinstance(normalized.get("tts_voice_id"), str) or not re.fullmatch(
            r"speaker-(?:[0-9]|[1-9][0-9]|1[0-6][0-9]|17[0-3])",
            str(normalized.get("tts_voice_id") or ""),
        ):
            normalized["tts_voice_id"] = "speaker-66"
        return normalized


class NapCatMediaConfig(ContractModel):
    image_allowed_roots: list[str] = Field(default_factory=list)
    file_allowed_roots: list[str] = Field(default_factory=list)
    max_inline_bytes: int = Field(
        default=5 * 1024 * 1024,
        gt=0,
        le=20 * 1024 * 1024,
    )

    @field_validator("image_allowed_roots", "file_allowed_roots")
    @classmethod
    def validate_image_allowed_roots(cls, value: list[str]) -> list[str]:
        normalized: list[str] = []
        for item in value:
            path = Path(item).expanduser()
            if not path.is_absolute():
                raise ValueError("NapCat media roots must be absolute paths")
            text = str(path)
            if text not in normalized:
                normalized.append(text)
        return normalized


class NapCatForwardConfig(ContractModel):
    max_images: int = Field(default=20, ge=0)
    rich_text_parse_depth: int = Field(default=3, ge=0)
    nested_parse_depth: int = Field(default=2, ge=0)
    recursive_fetch_limit: int = Field(default=100, ge=0)


class NapCatWhitelistConfig(ContractModel):
    enabled: bool = False
    allowed_ids: list[str] = Field(default_factory=list)
    log_rejected: bool = True


class NapCatRateLimitConfig(ContractModel):
    enabled: bool = True
    window_seconds: float = Field(default=30.0, gt=0)
    max_events: int = Field(default=20, ge=1)
    cooldown_seconds: float = Field(default=10.0, ge=0)


class NapCatContentSafetyConfig(ContractModel):
    enabled: bool = False
    keyword_patterns: list[str] = Field(default_factory=list)


class NapCatSegmentationConfig(ContractModel):
    enabled: bool = False
    only_llm_result: bool = True
    interval_method: str = "fixed"
    interval_seconds: float = Field(default=0.8, ge=0)
    log_base: float = Field(default=2.0, gt=1)
    min_interval_seconds: float = Field(default=0.3, ge=0)
    text_threshold: int = Field(default=800, ge=1)
    mode: str = "newline"


class NapCatAgentOutputConfig(ContractModel):
    merge_intermediate_messages: bool = True


class NapCatOutboundTarget(ContractModel):
    target_kind: Literal["private", "group"]
    target_id: str = Field(min_length=1, max_length=128)
    label: str = Field(min_length=1, max_length=128)
    enabled: bool = True
    revision: int = Field(default=1, ge=1)

    @field_validator("target_id")
    @classmethod
    def _validate_target_id(cls, value: str) -> str:
        normalized = value.strip()
        if not re.fullmatch(r"[1-9][0-9]{4,19}", normalized):
            raise ValueError("QQ outbound target ID must be a positive QQ or group number")
        return normalized

    @field_validator("label")
    @classmethod
    def _validate_label(cls, value: str) -> str:
        normalized = value.strip()
        if not normalized:
            raise ValueError("QQ outbound target requires a human-written label")
        return normalized


class NapCatWorkModeOverride(ContractModel):
    target_id: str = Field(min_length=1)
    work_mode_id: int = Field(ge=1)
    label: str | None = None


class NapCatQQSettings(ContractModel):
    reverse_websocket: NapCatReverseWebSocketConfig = Field(
        default_factory=NapCatReverseWebSocketConfig
    )
    bot_qq: str | None = None
    channel_id: str | None = Field(default=None, exclude=True, repr=False)
    model_id: str | None = Field(default=None, exclude=True, repr=False)
    work_mode_id: int = Field(default=1, ge=1)
    control_mode: str = "project"
    reply: NapCatReplyConfig = Field(default_factory=NapCatReplyConfig)
    speech: NapCatSpeechConfig = Field(default_factory=NapCatSpeechConfig)
    media: NapCatMediaConfig = Field(default_factory=NapCatMediaConfig)
    forward: NapCatForwardConfig = Field(default_factory=NapCatForwardConfig)
    whitelist: NapCatWhitelistConfig = Field(default_factory=NapCatWhitelistConfig)
    rate_limit: NapCatRateLimitConfig = Field(default_factory=NapCatRateLimitConfig)
    content_safety: NapCatContentSafetyConfig = Field(
        default_factory=NapCatContentSafetyConfig
    )
    segmentation: NapCatSegmentationConfig = Field(
        default_factory=NapCatSegmentationConfig
    )
    agent_output: NapCatAgentOutputConfig = Field(
        default_factory=NapCatAgentOutputConfig
    )
    outbound_targets: list[NapCatOutboundTarget] = Field(default_factory=list)
    work_mode_overrides: list[NapCatWorkModeOverride] = Field(default_factory=list)

    @model_validator(mode="after")
    def _validate_unique_outbound_targets(self) -> "NapCatQQSettings":
        for field_name in ("bot_qq",):
            value = getattr(self, field_name)
            if value is not None and (
                not value.isascii()
                or not value.isdigit()
                or not 5 <= len(value) <= 20
                or value.startswith("0")
            ):
                raise ValueError(f"{field_name} must be a valid QQ number")
        seen: set[tuple[str, str]] = set()
        for target in self.outbound_targets:
            key = (target.target_kind, target.target_id)
            if key in seen:
                raise ValueError("duplicate QQ outbound target")
            seen.add(key)
        return self


@dataclass(frozen=True)
class NapCatSettingsSnapshot:
    settings: NapCatQQSettings
    revision: str
    exists: bool


@dataclass(frozen=True)
class NapCatSettingsCandidate:
    settings: NapCatQQSettings
    base_revision: str
    revision: str


class NapCatSettingsStore:
    def __init__(
        self,
        path: str | Path,
        route_provider,
        speech_health_provider=None,
    ) -> None:
        self._path = Path(path)
        self._route_provider = route_provider
        self._speech_health_provider = speech_health_provider
        self._lock = threading.RLock()

    def load(self) -> NapCatQQSettings:
        with self._lock:
            return self._snapshot().settings

    def snapshot(self) -> NapCatSettingsSnapshot:
        """Return the current settings and an opaque revision for safe commits."""

        with self._lock:
            return self._snapshot()

    def get(self) -> dict[str, Any]:
        with self._lock:
            return self._result(self._snapshot())

    def update(self, payload: dict[str, Any]) -> dict[str, Any]:
        """Compatibility helper for callers that do not need staged activation."""

        return self.commit(self.prepare_update(payload))

    def prepare_update(self, payload: dict[str, Any]) -> NapCatSettingsCandidate:
        """Validate a settings change without writing it to disk."""

        with self._lock:
            if not isinstance(payload, dict):
                raise ValueError("NapCat settings update must be an object")
            self._reject_legacy_update_fields(payload)
            current = self._snapshot()
            updated = self._build_updated_settings(current.settings, payload)
            return NapCatSettingsCandidate(
                settings=updated,
                base_revision=current.revision,
                revision=self._revision_for(updated, exists=True),
            )

    def commit(self, candidate: NapCatSettingsCandidate) -> dict[str, Any]:
        """Persist a previously prepared candidate only if its base is current."""

        if not isinstance(candidate, NapCatSettingsCandidate):
            raise TypeError("NapCat settings commit requires a prepared candidate")
        with self._lock:
            current = self._snapshot()
            if current.revision != candidate.base_revision:
                raise NapCatSettingsRevisionConflictError(
                    expected_revision=candidate.base_revision,
                    actual_revision=current.revision,
                )
            self._write(candidate.settings)
            return self._result(
                NapCatSettingsSnapshot(
                    settings=candidate.settings,
                    revision=candidate.revision,
                    exists=True,
                )
            )

    def restore(
        self,
        snapshot: NapCatSettingsSnapshot,
        *,
        expected_revision: str,
    ) -> dict[str, Any]:
        """Restore a known snapshot only if no later configuration replaced it."""

        if not isinstance(snapshot, NapCatSettingsSnapshot):
            raise TypeError("NapCat settings restore requires a settings snapshot")
        with self._lock:
            current = self._snapshot()
            if current.revision != expected_revision:
                raise NapCatSettingsRevisionConflictError(
                    expected_revision=expected_revision,
                    actual_revision=current.revision,
                )
            if snapshot.exists:
                self._write(snapshot.settings)
            else:
                self._remove_file()
            return self._result(snapshot)

    def _snapshot(self) -> NapCatSettingsSnapshot:
        try:
            self._path.stat()
        except FileNotFoundError:
            exists = False
        except OSError as exc:
            raise NapCatSettingsCorruptError(
                path=self._path,
                reason="unreadable",
            ) from exc
        else:
            exists = True
        if not exists:
            settings = NapCatQQSettings()
            return NapCatSettingsSnapshot(
                settings=settings,
                revision=self._revision_for(settings, exists=False),
                exists=False,
            )
        try:
            raw = self._path.read_text(encoding="utf-8")
        except (OSError, UnicodeError) as exc:
            raise NapCatSettingsCorruptError(
                path=self._path,
                reason="unreadable",
            ) from exc
        try:
            payload = json.loads(raw)
        except json.JSONDecodeError as exc:
            raise NapCatSettingsCorruptError(
                path=self._path,
                reason="invalid_json",
            ) from exc
        if not isinstance(payload, dict):
            raise NapCatSettingsCorruptError(
                path=self._path,
                reason="invalid_document",
            )
        try:
            settings = NapCatQQSettings.model_validate(
                self._discard_legacy_persisted_fields(payload)
            )
        except ValidationError as exc:
            raise NapCatSettingsCorruptError(
                path=self._path,
                reason="invalid_schema",
            ) from exc
        return NapCatSettingsSnapshot(
            settings=settings,
            revision=self._revision_for(settings, exists=True),
            exists=True,
        )

    def _build_updated_settings(
        self,
        current: NapCatQQSettings,
        payload: dict[str, Any],
    ) -> NapCatQQSettings:
        reverse = self._merged_model(
            current.reverse_websocket,
            payload.get("reverse_websocket"),
        )
        reply = self._merged_model(current.reply, payload.get("reply"))
        speech = self._merged_model(current.speech, payload.get("speech"))
        media = self._merged_model(current.media, payload.get("media"))
        forward = self._merged_model(current.forward, payload.get("forward"))
        whitelist = self._merged_model(
            current.whitelist,
            payload.get("whitelist"),
        )
        rate_limit = self._merged_model(
            current.rate_limit,
            payload.get("rate_limit"),
        )
        content_safety = self._merged_model(
            current.content_safety,
            payload.get("content_safety"),
        )
        segmentation = self._merged_model(
            current.segmentation,
            payload.get("segmentation"),
        )
        agent_output = self._merged_model(
            current.agent_output,
            payload.get("agent_output"),
        )
        outbound_targets = payload.get(
            "outbound_targets",
            [item.model_dump(mode="json") for item in current.outbound_targets],
        )
        updated = NapCatQQSettings(
            reverse_websocket=NapCatReverseWebSocketConfig.model_validate(reverse),
            bot_qq=self._optional_text(payload.get("bot_qq", current.bot_qq)),
            channel_id=self._optional_text(
                payload.get("channel_id", current.channel_id)
            ),
            model_id=self._optional_text(payload.get("model_id", current.model_id)),
            work_mode_id=int(payload.get("work_mode_id", current.work_mode_id)),
            control_mode=str(payload.get("control_mode", current.control_mode)),
            reply=NapCatReplyConfig.model_validate(reply),
            speech=NapCatSpeechConfig.model_validate(speech),
            media=NapCatMediaConfig.model_validate(media),
            forward=NapCatForwardConfig.model_validate(forward),
            whitelist=NapCatWhitelistConfig.model_validate(whitelist),
            rate_limit=NapCatRateLimitConfig.model_validate(rate_limit),
            content_safety=NapCatContentSafetyConfig.model_validate(content_safety),
            segmentation=NapCatSegmentationConfig.model_validate(segmentation),
            agent_output=NapCatAgentOutputConfig.model_validate(agent_output),
            outbound_targets=[
                NapCatOutboundTarget.model_validate(item)
                for item in (outbound_targets or [])
            ],
            work_mode_overrides=[
                NapCatWorkModeOverride.model_validate(item)
                for item in (
                    payload.get(
                        "work_mode_overrides",
                        [
                            item.model_dump(mode="json")
                            for item in current.work_mode_overrides
                        ],
                    )
                    or []
                )
            ],
        )
        return updated

    def _result(self, snapshot: NapCatSettingsSnapshot) -> dict[str, Any]:
        settings = snapshot.settings
        routes = self._usable_routes()
        return {
            "settings": settings.model_dump(mode="json"),
            "revision": snapshot.revision,
            "routes": routes,
            "speech_models": {
                "stt": self._speech_model_options("speech_to_text"),
                "tts": self._speech_model_options("text_to_speech"),
            },
            "speech_health": (
                self._speech_health_provider()
                if self._speech_health_provider is not None
                else {"status": "unknown"}
            ),
            "selected_route_valid": self._matches_route(
                settings.channel_id,
                settings.model_id,
                routes,
            ),
        }

    @staticmethod
    def _revision_for(settings: NapCatQQSettings, *, exists: bool) -> str:
        encoded = json.dumps(
            settings.model_dump(mode="json"),
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ).encode("utf-8")
        state = b"present\0" if exists else b"missing\0"
        return hashlib.sha256(state + encoded).hexdigest()

    @staticmethod
    def _discard_legacy_persisted_fields(payload: dict[str, Any]) -> dict[str, Any]:
        normalized = dict(payload)
        normalized.pop("identity", None)
        whitelist = normalized.get("whitelist")
        if isinstance(whitelist, dict):
            sanitized_whitelist = dict(whitelist)
            sanitized_whitelist.pop("admin_group_bypass", None)
            sanitized_whitelist.pop("admin_private_bypass", None)
            normalized["whitelist"] = sanitized_whitelist
        return normalized

    @staticmethod
    def _reject_legacy_update_fields(payload: dict[str, Any]) -> None:
        legacy_fields: list[str] = []
        if "identity" in payload:
            legacy_fields.append("identity")
        if "admin_ids" in payload:
            legacy_fields.append("admin_ids")
        whitelist = payload.get("whitelist")
        if isinstance(whitelist, dict):
            for field in ("admin_group_bypass", "admin_private_bypass"):
                if field in whitelist:
                    legacy_fields.append(f"whitelist.{field}")
        if legacy_fields:
            raise ValueError(
                "NapCat settings no longer accepts legacy fields: "
                + ", ".join(legacy_fields)
            )

    def _write(self, settings: NapCatQQSettings) -> None:
        self._path.parent.mkdir(parents=True, exist_ok=True)
        temporary = self._path.with_name(f".{self._path.name}.{uuid4().hex}.tmp")
        try:
            with temporary.open("w", encoding="utf-8", newline="\n") as file:
                json.dump(
                    settings.model_dump(mode="json"),
                    file,
                    ensure_ascii=False,
                    indent=2,
                )
                file.write("\n")
            temporary.replace(self._path)
        finally:
            if temporary.exists():
                temporary.unlink()

    def _remove_file(self) -> None:
        try:
            self._path.unlink()
        except FileNotFoundError:
            pass

    def _usable_routes(self) -> list[dict[str, Any]]:
        return [
            route
            for route in self._route_provider()
            if route["enabled"] and "chat" in route["operations"]
        ]

    def _speech_model_options(self, operation: str) -> list[dict[str, Any]]:
        options: list[dict[str, Any]] = []
        for route in self._route_provider():
            if not route.get("enabled") or operation not in route.get("operations", []):
                continue
            options.append(
                {
                    "provider_id": route.get("provider_id") or "llm_core",
                    "channel_id": route.get("channel_id"),
                    "model_id": route.get("model_id"),
                    "display_name": (
                        route.get("display_name")
                        or route.get("route_name")
                        or f"{route.get('channel_id')} / {route.get('model_id')}"
                    ),
                    "operation": operation,
                }
            )
        return options

    @staticmethod
    def _matches_route(
        channel_id: str | None,
        model_id: str | None,
        routes: list[dict[str, Any]],
    ) -> bool:
        if channel_id is None or model_id is None:
            return False
        return any(
            route["channel_id"] == channel_id and route["model_id"] == model_id
            for route in routes
        )

    @staticmethod
    def _optional_text(value: Any) -> str | None:
        if value is None:
            return None
        text = str(value).strip()
        return text or None

    @staticmethod
    def _merged_model(model: ContractModel, value: Any) -> dict[str, Any]:
        merged = dict(model.model_dump(mode="json"))
        if isinstance(value, dict):
            merged.update(value)
        return merged

class NapCatQQConnector:
    connector_id = NAPCAT_CONNECTOR_ID

    def __init__(
        self,
        *,
        bridge: ConnectorRuntimeBridge | None = None,
        reverse_ws: NapCatReverseWebSocketConfig | None = None,
        settings: NapCatQQSettings | None = None,
        runtime_instance_id: str = "napcat-main",
    ) -> None:
        self.bridge = bridge or ConnectorRuntimeBridge()
        self.settings = settings or NapCatQQSettings(
            reverse_websocket=reverse_ws or NapCatReverseWebSocketConfig()
        )
        self.reverse_ws = self.settings.reverse_websocket
        self.runtime_instance_id = runtime_instance_id
        self._rate_lock = threading.RLock()
        self._rate_state: dict[str, dict[str, Any]] = {}
        self.meme_asset_reader = None
        self.meme_enabled = lambda: self.settings.reply.meme_enabled

    def update_settings(self, settings: NapCatQQSettings) -> None:
        self.settings = settings
        self.reverse_ws = settings.reverse_websocket

    def manifest(self) -> ConnectorManifest:
        return ConnectorManifest(
            connector_id=self.connector_id,
            connector_name="NapCat QQ OneBot v11 connector",
            connector_type=ConnectorType.CHAT_PLATFORM,
            connector_version="0.1.0",
            supported_platform="qq",
            supported_modalities=[
                PayloadPartType.TEXT,
                PayloadPartType.IMAGE,
                PayloadPartType.AUDIO,
                PayloadPartType.VOICE,
                PayloadPartType.VIDEO,
                PayloadPartType.FILE,
                PayloadPartType.EMOJI,
                PayloadPartType.MENTION,
                PayloadPartType.REPLY_REF,
            ],
            trust_level=ConnectorTrustLevel.MEDIUM,
            official_reference=[
                "https://napneko.github.io/",
                "https://github.com/botuniverse/onebot-11",
                "https://github.com/AstrBotDevs/AstrBot/blob/master/docs/zh/platform/aiocqhttp.md",
            ],
            default_reply_policy=ReplyPolicy.MAY_REPLY,
            default_memory_policy=MemoryPolicy.WRITE,
            frontend_fields={
                "reverse_websocket": {
                    "host": self.reverse_ws.host,
                    "port": self.reverse_ws.port,
                    "path": self.reverse_ws.path,
                    "url_hint": self.reverse_ws.url_hint,
                    "astrbot_compatible": True,
                },
                "reply": self.settings.reply.model_dump(mode="json"),
                "speech": self.settings.speech.model_dump(mode="json"),
                "forward": self.settings.forward.model_dump(mode="json"),
                "whitelist": self.settings.whitelist.model_dump(mode="json"),
                "rate_limit": self.settings.rate_limit.model_dump(mode="json"),
                "content_safety": self.settings.content_safety.model_dump(mode="json"),
                "segmentation": self.settings.segmentation.model_dump(mode="json"),
                "agent_output": self.settings.agent_output.model_dump(mode="json"),
            },
        )

    def information_from_onebot_event(
        self,
        event: dict[str, Any],
        *,
        channel_id: str | None = None,
        model_id: str | None = None,
        work_mode_id: int | None = None,
    ) -> StandardInformation:
        # Legacy callers may still pass a route while migrating, but a channel
        # adapter no longer selects Beichen's personality model. The LLM core
        # resolves the single current route after admission.
        del channel_id, model_id
        post_type = str(event.get("post_type", "message"))
        message_type = str(event.get("message_type", "private"))
        is_group = message_type == "group" or "group_id" in event
        raw_session_id = event.get("group_id") if is_group else event.get("user_id")
        is_system_source = raw_session_id is None and post_type != "message"
        session_scope = (
            "group" if is_group else ("system" if is_system_source else "private")
        )
        session_id = str(raw_session_id or "system")
        actor_id = str(event.get("user_id") or event.get("self_id") or "unknown")
        raw_sender = event.get("sender")
        sender: dict[str, Any] = raw_sender if isinstance(raw_sender, dict) else {}
        payload_parts = self._payload_parts(event.get("message", []))
        reply_decision = self._reply_decision(
            event,
            message_type=message_type,
            payload_parts=payload_parts,
        )
        direct_user_interaction = self._direct_user_interaction(
            event,
            message_type=message_type,
            payload_parts=payload_parts,
        )
        should_reply = reply_decision.should_reply
        information_type = self._information_type(post_type, should_reply)
        memory_policy = (
            MemoryPolicy.AUDIT_ONLY
            if information_type == InformationType.SYSTEM
            else MemoryPolicy.WRITE
        )
        return StandardInformation(
            information_type=information_type,
            connector_id=self.connector_id,
            source=ConnectorSource(
                platform="qq",
                channel="onebot_v11_reverse_ws",
                external_event_id=str(
                    event.get("message_id")
                    or event.get("event_id")
                    or event.get("time")
                    or ""
                )
                or None,
                metadata={
                    "instance_id": self.runtime_instance_id,
                    "protocol_family": "onebot_v11",
                    "post_type": post_type,
                    "message_type": message_type,
                },
            ),
            actor=StandardActor(
                kind=(
                    StandardActorKind.CONNECTOR
                    if is_system_source
                    else StandardActorKind.USER
                ),
                external_id=actor_id,
                display_name=str(
                    self.connector_id
                    if is_system_source
                    else (sender.get("card") or sender.get("nickname") or actor_id)
                ),
                metadata={
                    "self_id": str(event.get("self_id", "")),
                    "sender": sender,
                },
            ),
            target=StandardTarget(
                kind=(
                    StandardTargetKind.GROUP_SESSION
                    if is_group
                    else (
                        StandardTargetKind.DIRECT_SESSION
                        if raw_session_id is not None
                        else StandardTargetKind.SYSTEM
                    )
                ),
                target_id=session_id,
                address=(
                    {"group_id": session_id, "scope": "group"}
                    if is_group
                    else (
                        {"user_id": session_id, "scope": "direct"}
                        if raw_session_id is not None
                        else {"scope": "system"}
                    )
                ),
            ),
            payload_parts=payload_parts,
            direct_user_interaction=direct_user_interaction,
            reply_policy=(
                ReplyPolicy.SHOULD_REPLY if should_reply else ReplyPolicy.NO_REPLY
            ),
            reply_decision=reply_decision,
            memory_policy=memory_policy,
            routing_policy=RoutingPolicy(
                session_id=f"qq:{session_scope}:{session_id}",
                control_mode=self.settings.control_mode,
                work_mode_id=(
                    work_mode_id
                    or self._work_mode_for_target(session_id)
                    or self.settings.work_mode_id
                ),
                model_route=None,
            ),
            tool_hint=self._tool_hint(event.get("message", [])),
            tags=["napcat", "qq", "onebot_v11"],
            metadata={
                "runtime_adapter": self.connector_id,
                "runtime_instance_id": self.runtime_instance_id,
                "raw_payload": event,
                "napcat_reply": reply_decision.model_dump(mode="json"),
                "sender": sender,
                "group_id": str(event.get("group_id", "")),
                "user_id": str(event.get("user_id", "")),
            },
        )

    def reply_output_action(self, response: HubResponse) -> StandardOutputAction:
        action = self.bridge.response_to_output_action(response)
        actor = qq_reply_mention_actor(response.reply_target)
        if response.kind != HubResponseKind.FINAL or actor is None or not action.payload_parts:
            return action
        first, *rest = action.payload_parts
        if first.part_type != PayloadPartType.TEXT or first.content is None:
            return action
        match = _QQ_REPLY_MENTION.match(first.content)
        if match is None or match[1] != actor or not self._meaningful_text(first.content[match.end():]):
            return action
        body = first.model_copy(update={"content": first.content[match.end():]})
        return action.model_copy(update={"payload_parts": [qq_outbound_mention_part(actor), body, *rest]})

    def onebot_action_from_output(
        self,
        action: StandardOutputAction,
    ) -> dict[str, Any]:
        return self.onebot_actions_from_output(action)[0]

    def onebot_actions_from_output(
        self,
        action: StandardOutputAction,
    ) -> list[dict[str, Any]]:
        generated_tts_voice_parts = [
            part
            for part in action.payload_parts
            if (
                part.part_type == PayloadPartType.VOICE
                and part.metadata.get("beichen_generated_tts") is True
            )
        ]
        split_tts_voice_parts = (
            generated_tts_voice_parts
            if generated_tts_voice_parts
            and any(
                part.part_type in {PayloadPartType.TEXT, PayloadPartType.MENTION}
                for part in action.payload_parts
            )
            else []
        )
        split_tts_voice_part_ids = {
            part.part_id for part in split_tts_voice_parts
        }
        message_parts = [
            part
            for part in action.payload_parts
            if part.part_id not in split_tts_voice_part_ids
        ]
        target = action.target.address
        is_group = action.target.kind == StandardTargetKind.GROUP_SESSION
        upload_actions = [
            upload
            for part in message_parts
            for upload in self._file_upload_actions(action, target, part)
        ]
        message = []
        has_interaction_notice = False
        mention_account: str | None = None
        for part in message_parts:
            if part.part_type == PayloadPartType.MENTION:
                account = part.metadata.get("external_id")
                if (not is_group or action.connector_id != self.connector_id
                        or target.get("scope", "group") != "group"
                        or not _QQ_MENTION_ACCOUNT.fullmatch(str(target.get("group_id") or ""))
                        or part.metadata.get("target_kind") != "user"
                        or not isinstance(account, str) or not _QQ_MENTION_ACCOUNT.fullmatch(account)
                        or (part.content is not None and part.content != account)
                        or (mention_account is not None and mention_account != account)):
                    raise ValueError("beichen.qq.mention_target_invalid")
                if mention_account is None:
                    message.append({"type": "at", "data": {"qq": account}})
                    mention_account = account
                continue
            message.extend(self._output_part_segments(part))
            if action.output_type != OutputType.SHOW_UI_CARD or part.part_type != PayloadPartType.UI_EVENT:
                continue
            options = part.metadata.get("options")
            notice = render_interaction_notice(
                str(part.metadata.get("kind", "")),
                str(part.metadata.get("interaction_id", "")),
                options if isinstance(options, list) and all(isinstance(item, str) for item in options) else (),
            )
            if notice is not None:
                has_interaction_notice = True
                message.append({"type": "text", "data": {"text": notice}})
        if self.settings.reply.text_prefix:
            message.insert(
                0,
                {
                    "type": "text",
                    "data": {"text": self.settings.reply.text_prefix},
                },
            )
        actor = str(target.get("actor_id") or "")
        if (self.settings.reply.at_sender_on_reply and is_group
                and mention_account is None and _QQ_MENTION_ACCOUNT.fullmatch(actor)):
            message.insert(
                0,
                {"type": "at", "data": {"qq": actor}},
            )
        if (
            self.settings.reply.quote_sender_on_reply
            and action.metadata.get("inbound_event_id")
            and action.target.address.get("reply_to_external_message_id")
        ):
            message.insert(
                0,
                {
                    "type": "reply",
                    "data": {
                        "id": str(action.target.address["reply_to_external_message_id"])
                    },
                },
            )
        # The persona's request and its controls share one platform receipt.
        message_chunks = [message] if has_interaction_notice else self._split_message(
            message, prefix_text=self.settings.reply.text_prefix or None,
        )
        message_actions = [
            self._onebot_action_with_message(action, target, part)
            for part in message_chunks
            if part
        ]
        tts_voice_actions = [
            self._onebot_action_with_message(
                action,
                target,
                segments,
            )
            for part in split_tts_voice_parts
            for segments in [self._output_part_segments(part)]
            if segments
        ]
        return [*message_actions, *tts_voice_actions, *upload_actions]

    def segment_delay_seconds(self, segment_index: int) -> float:
        config = self.settings.segmentation
        if not config.enabled or segment_index <= 0:
            return 0.0
        method = config.interval_method.strip().lower()
        if method in {"none", "off", "disabled"}:
            return 0.0
        if method in {"log", "logarithmic"}:
            delay = math.log(segment_index + 1, config.log_base)
            return max(config.min_interval_seconds, delay)
        return config.interval_seconds

    def _onebot_action_with_message(
        self,
        action: StandardOutputAction,
        target: dict[str, Any],
        message: list[dict[str, Any]],
    ) -> dict[str, Any]:
        if action.target.kind == StandardTargetKind.GROUP_SESSION:
            return {
                "action": "send_group_msg",
                "params": {
                    "group_id": int(target["group_id"]),
                    "message": message,
                },
            }
        return {
            "action": "send_private_msg",
            "params": {
                "user_id": int(target["user_id"]),
                "message": message,
            },
        }

    def _split_message(
        self,
        message: list[dict[str, Any]],
        *,
        prefix_text: str | None = None,
    ) -> list[list[dict[str, Any]]]:
        config = self.settings.segmentation
        if not config.enabled:
            return [message]
        threshold = config.text_threshold

        # The prefix is a formatting part, not a paragraph. Keep it on the
        # first physical message instead of allowing it to become a message
        # by itself when the first paragraph is long.
        prefix_segment: dict[str, Any] | None = None
        segments = message
        if prefix_text:
            for index, segment in enumerate(message):
                if segment.get("type") != "text":
                    continue
                data = segment.get("data")
                if isinstance(data, dict) and str(data.get("text") or "") == prefix_text:
                    prefix_segment = segment
                    segments = [
                        item for item_index, item in enumerate(message) if item_index != index
                    ]
                break

        result: list[list[dict[str, Any]]] = []
        current: list[dict[str, Any]] = []
        current_has_text = False
        text_run: list[tuple[dict[str, Any], str]] = []

        def flush_current() -> None:
            nonlocal current, current_has_text
            if current:
                result.append(current)
            current = []
            current_has_text = False

        def flush_text_run() -> None:
            """Split one consecutive text run, preserving surrounding parts."""

            nonlocal text_run, current_has_text
            if not text_run:
                return
            combined = "\n\n".join(text for _, text in text_run)
            pieces = self._natural_text_pieces(combined, threshold)
            template = text_run[0][0]
            for piece_index, piece in enumerate(pieces):
                # A text run after a non-text part belongs after that part;
                # additional pieces start their own physical message.
                if current_has_text:
                    flush_current()
                piece_segment = template
                original_text = text_run[0][1]
                if (
                    len(text_run) != 1
                    or len(pieces) != 1
                    or piece != original_text
                ):
                    piece_segment = dict(template)
                    piece_data = (
                        dict(template.get("data"))
                        if isinstance(template.get("data"), dict)
                        else {}
                    )
                    piece_data["text"] = piece
                    piece_segment["data"] = piece_data
                current.append(piece_segment)
                current_has_text = True
                if piece_index < len(pieces) - 1:
                    flush_current()
            text_run = []

        for segment in segments:
            if segment.get("type") == "text":
                data = segment.get("data")
                text = str(data.get("text") or "") if isinstance(data, dict) else ""
                if self._meaningful_text(text):
                    text_run.append((segment, text.strip()))
                continue
            flush_text_run()
            current.append(segment)
        flush_text_run()
        if current:
            result.append(current)

        if not result:
            # Do not send a prefix or a blank/format-only text part as a
            # standalone OneBot message. Non-text parts are still preserved.
            result = [list(segments)] if any(
                segment.get("type") != "text" for segment in segments
            ) else []
        if prefix_segment is not None:
            if not result:
                return []
            else:
                first = result[0]
                first_text_index = next(
                    (
                        index
                        for index, segment in enumerate(first)
                        if segment.get("type") == "text"
                    ),
                    len(first),
                )
                first.insert(first_text_index, prefix_segment)
        return result

    @classmethod
    def _natural_text_pieces(cls, text: str, threshold: int) -> list[str]:
        # Treat headings as part of the following paragraph. A standalone
        # Markdown marker has no useful delivery value and is discarded.
        blocks: list[str] = []
        pending_heading: str | None = None
        for raw_line in re.split(r"\r?\n+", text):
            line = raw_line.strip()
            if not cls._meaningful_text(line):
                continue
            if cls._markdown_marker_only(line):
                continue
            heading = re.match(r"^#{1,6}\s+(.+?)\s*$", line)
            if heading:
                if pending_heading is not None:
                    blocks.append(pending_heading)
                pending_heading = line
                continue
            if pending_heading is not None:
                blocks.append(f"{pending_heading}\n\n{line}")
                pending_heading = None
            else:
                blocks.append(line)
        if pending_heading is not None:
            blocks.append(pending_heading)
        if not blocks:
            return []

        pieces: list[str] = []
        current = ""
        for block in blocks:
            for piece in cls._natural_block_pieces(block, threshold):
                if not cls._meaningful_text(piece):
                    continue
                separator = "\n\n" if current else ""
                # The configured threshold is a short-paragraph merge target,
                # not a knife that chops ordinary sentences into fixed-width
                # messages. Once a natural paragraph reaches the target, keep
                # the next paragraph as its own physical message.
                if (
                    current
                    and len(current) < threshold
                    and len(current) + len(separator) + len(piece)
                    <= cls._segmentation_soft_limit(threshold)
                ):
                    current += separator + piece
                    continue
                if current:
                    pieces.append(current)
                current = piece
        if current:
            pieces.append(current)
        return [piece.strip() for piece in pieces if cls._meaningful_text(piece)]

    @classmethod
    def _natural_block_pieces(cls, block: str, threshold: int) -> list[str]:
        block = block.strip()
        if not block:
            return []
        soft_limit = cls._segmentation_soft_limit(threshold)
        if len(block) <= soft_limit:
            return [block]
        sentences = cls._sentences(block)
        pieces: list[str] = []
        current = ""
        for sentence in sentences:
            sentence = sentence.strip()
            if not cls._meaningful_text(sentence):
                continue
            if len(sentence) > soft_limit:
                if current:
                    pieces.append(current)
                    current = ""
                pieces.extend(cls._hard_split_text(sentence, soft_limit))
                continue
            if current and len(current) + len(sentence) > soft_limit:
                pieces.append(current)
                current = ""
            current += sentence
        if current:
            pieces.append(current)
        return pieces

    @staticmethod
    def _segmentation_soft_limit(threshold: int) -> int:
        # Preserve normal sentences and paragraphs even when a user chooses a
        # very small short-paragraph merge target. Truly oversized text still
        # has a deterministic bound for OneBot delivery.
        return max(240, threshold * 4)

    @staticmethod
    def _meaningful_text(text: str) -> bool:
        return any(
            not character.isspace()
            and unicodedata.category(character)[0] not in {"P", "C"}
            for character in text
        )

    @staticmethod
    def _markdown_marker_only(text: str) -> bool:
        stripped = text.strip()
        return bool(
            re.fullmatch(r"[\s#>*_~`|:=-]+", stripped)
            or re.fullmatch(r"\d{1,9}[.)]", stripped)
            or re.fullmatch(r"[-+*]\s+\[[ xX]\]", stripped)
        )

    @staticmethod
    def _sentences(text: str) -> list[str]:
        sentences: list[str] = []
        start = 0
        index = 0
        closing = set(" \t\"'”’）)]】》」』〕〉")
        while index < len(text):
            character = text[index]
            is_sentence_end = character in "。！？!?"
            if character == ".":
                previous = text[index - 1] if index else ""
                following = text[index + 1] if index + 1 < len(text) else ""
                is_sentence_end = (
                    not (previous.isdigit() and following.isdigit())
                    and (not following or following.isspace() or following in closing)
                )
            if not is_sentence_end:
                index += 1
                continue
            index += 1
            while index < len(text) and text[index] in "。！？!?….":
                index += 1
            while index < len(text) and text[index] in closing:
                index += 1
            sentences.append(text[start:index])
            start = index
        if start < len(text):
            sentences.append(text[start:])
        return sentences or [text]

    @staticmethod
    def _hard_split_text(text: str, threshold: int) -> list[str]:
        pieces: list[str] = []
        remaining = text
        while len(remaining) > threshold:
            cut = threshold
            boundary = max(
                remaining.rfind(" ", 1, threshold + 1),
                remaining.rfind("\t", 1, threshold + 1),
            )
            if boundary >= max(1, threshold // 2):
                cut = boundary
            pieces.append(remaining[:cut])
            remaining = remaining[cut:]
        if remaining:
            pieces.append(remaining)
        return pieces

    def _payload_parts(self, message: Any) -> list[PayloadPart]:
        if isinstance(message, str):
            return [PayloadPart(part_type=PayloadPartType.TEXT, content=message)]
        if not isinstance(message, list):
            return [
                PayloadPart(
                    part_type=PayloadPartType.SYSTEM_HINT,
                    content="unsupported onebot message payload",
                    metadata={"raw_type": type(message).__name__},
                )
            ]
        parts: list[PayloadPart] = []
        for segment in message:
            if not isinstance(segment, dict):
                continue
            segment_type = str(segment.get("type", "unknown"))
            raw_data = segment.get("data")
            data: dict[str, Any] = raw_data if isinstance(raw_data, dict) else {}
            parts.extend(self._segment_parts(segment_type, data))
        if not parts:
            return [
                PayloadPart(
                    part_type=PayloadPartType.SYSTEM_HINT,
                    content="empty onebot message",
                )
            ]
        return parts

    def _segment_parts(
        self,
        segment_type: str,
        data: dict[str, Any],
    ) -> list[PayloadPart]:
        if segment_type == "text":
            text = str(data.get("text", "")).strip()
            return (
                [PayloadPart(part_type=PayloadPartType.TEXT, content=text)]
                if text
                else []
            )
        if segment_type == "at":
            return [
                PayloadPart(
                    part_type=PayloadPartType.MENTION,
                    content=str(data.get("qq", "")),
                    metadata={
                        "target_kind": "everyone"
                        if data.get("qq") == "all"
                        else "user",
                        "external_id": str(data.get("qq", "")),
                    },
                )
            ]
        if segment_type == "reply":
            return [
                PayloadPart(
                    part_type=PayloadPartType.REPLY_REF,
                    content=str(data.get("id", "")),
                    metadata=data,
                )
            ]
        if segment_type in {"image", "record", "video", "file"}:
            return [
                PayloadPart(
                    part_type={
                        "image": PayloadPartType.IMAGE,
                        "record": PayloadPartType.VOICE,
                        "video": PayloadPartType.VIDEO,
                        "file": PayloadPartType.FILE,
                    }[segment_type],
                    asset_ref=AssetRef(
                        asset_id=str(data.get("file_id") or data.get("file") or data),
                        media_type=segment_type,
                        uri=data.get("url"),
                        mime_type=data.get("mime_type"),
                        filename=data.get("file_name")
                        or data.get("name")
                        or data.get("file"),
                        size_bytes=data.get("size_bytes", data.get("file_size")),
                        temporary=bool(data.get("beichen_materialized", False)),
                    ),
                    metadata=data,
                )
            ]
        return [
            PayloadPart(
                part_type=PayloadPartType.EMOJI
                if segment_type in {"face", "mface"}
                else PayloadPartType.SYSTEM_HINT,
                content=str(data.get("id") or segment_type),
                metadata={"segment_type": segment_type, "data": data},
            )
        ]

    @staticmethod
    def _tool_hint(message: Any) -> ToolHint:
        if not isinstance(message, list):
            return ToolHint.NONE
        types = {str(item.get("type")) for item in message if isinstance(item, dict)}
        if "image" in types:
            return ToolHint.VISUAL_UNDERSTANDING_POSSIBLE
        if "record" in types:
            return ToolHint.SPEECH_TO_TEXT_POSSIBLE
        if "file" in types:
            return ToolHint.FILE_READER_POSSIBLE
        return ToolHint.NONE

    def _reply_decision(
        self,
        event: dict[str, Any],
        *,
        message_type: str,
        payload_parts: list[PayloadPart],
    ) -> ReplyDecision:
        if str(event.get("post_type", "message")) != "message":
            return ReplyDecision(
                should_reply=False,
                reason=ReplyDecisionReason.NOT_MESSAGE,
            )
        self_id = str(event.get("self_id") or self.settings.bot_qq or "")
        if (
            self_id
            and str(event.get("user_id")) == self_id
        ):
            return ReplyDecision(
                should_reply=False,
                reason=ReplyDecisionReason.SELF_MESSAGE,
            )
        if self._blocked_by_whitelist(event):
            return ReplyDecision(
                should_reply=False,
                reason=ReplyDecisionReason.WHITELIST,
            )
        if self._blocked_by_content_safety(payload_parts):
            return ReplyDecision(
                should_reply=False,
                reason=ReplyDecisionReason.CONTENT_SAFETY,
            )
        refused = str(event.get("user_id") or "") in set(
            self.settings.reply.refused_qq_ids
        )
        reason = ReplyDecisionReason.NO_TRIGGER
        should_reply = False
        if message_type == "private":
            should_reply = self.settings.reply.private_always_reply and not refused
            if should_reply:
                reason = ReplyDecisionReason.PRIVATE_ALWAYS
        elif message_type == "group" or "group_id" in event:
            trigger_reason = (
                None if refused else self._group_trigger_reason(event, payload_parts)
            )
            if trigger_reason is not None:
                should_reply = True
                reason = self._group_reply_decision_reason(trigger_reason)
            else:
                rate = self.settings.reply.group_random_reply_rate
                should_reply = rate > 0 and random.random() < rate
                if should_reply:
                    reason = ReplyDecisionReason.GROUP_RANDOM
        if refused and not should_reply:
            reason = ReplyDecisionReason.REFUSED_QQ_ID
        if should_reply and self._blocked_by_rate_limit(
            event,
            message_type=message_type,
        ):
            return ReplyDecision(
                should_reply=False,
                reason=ReplyDecisionReason.RATE_LIMITED,
                annotation="已拒收" if refused else None,
                forced_trigger_suppressed=refused,
            )
        return ReplyDecision(
            should_reply=should_reply,
            reason=reason,
            annotation="已拒收" if refused else None,
            forced_trigger_suppressed=refused,
        )

    def _direct_user_interaction(
        self,
        event: dict[str, Any],
        *,
        message_type: str,
        payload_parts: list[PayloadPart],
    ) -> bool:
        if str(event.get("post_type", "message")) != "message":
            return False
        self_id = str(event.get("self_id") or self.settings.bot_qq or "")
        if self_id and str(event.get("user_id")) == self_id:
            return False
        if message_type == "private":
            return True
        if message_type == "group" or "group_id" in event:
            if str(event.get("user_id") or "") in set(
                self.settings.reply.refused_qq_ids
            ):
                return False
            return self._group_trigger_reason(event, payload_parts) is not None
        return False

    def _should_reply(
        self,
        event: dict[str, Any],
        *,
        message_type: str,
        payload_parts: list[PayloadPart],
    ) -> bool:
        """Compatibility helper for callers that only need the boolean result."""

        return self._reply_decision(
            event,
            message_type=message_type,
            payload_parts=payload_parts,
        ).should_reply

    @staticmethod
    def _group_reply_decision_reason(trigger_reason: str) -> ReplyDecisionReason:
        if trigger_reason == "mention_bot":
            return ReplyDecisionReason.GROUP_MENTION
        if trigger_reason.startswith("regex:"):
            return ReplyDecisionReason.GROUP_REGEX
        return ReplyDecisionReason.GROUP_WAKE_WORD

    def _group_trigger_reason(
        self,
        event: dict[str, Any],
        payload_parts: list[PayloadPart],
    ) -> str | None:
        if self.settings.reply.ignore_at_all and any(
            part.part_type == PayloadPartType.MENTION
            and str(part.metadata.get("external_id")) == "all"
            for part in payload_parts
        ):
            return None
        if self.settings.reply.group_reply_on_mention:
            self_id = str(event.get("self_id") or self.settings.bot_qq or "")
            if self_id and any(
                part.part_type == PayloadPartType.MENTION
                and str(part.metadata.get("external_id")) == self_id
                for part in payload_parts
            ):
                return "mention_bot"
        text = "\n".join(
            part.content or ""
            for part in payload_parts
            if part.part_type == PayloadPartType.TEXT
        )
        for pattern in self.settings.reply.group_regex_triggers:
            if pattern in {"\u0040\u673a\u5668\u4eba", "@鏈哄櫒浜?"}:
                continue
            try:
                matched = re.search(pattern, text)
            except re.error:
                continue
            if matched:
                return f"regex:{pattern}"
        for word in self.settings.reply.wake_words:
            word = word.strip()
            if word and word in text:
                return f"wake:{word}"
        return None

    def _blocked_by_whitelist(
        self,
        event: dict[str, Any],
    ) -> bool:
        config = self.settings.whitelist
        if not config.enabled:
            return False
        actor_id = str(event.get("user_id") or "")
        group_id = str(event.get("group_id") or "")
        allowed = set(config.allowed_ids)
        if actor_id in allowed or group_id in allowed:
            return False
        return True

    def _blocked_by_content_safety(
        self,
        payload_parts: list[PayloadPart],
    ) -> bool:
        config = self.settings.content_safety
        if not config.enabled:
            return False
        text = "\n".join(
            part.content or ""
            for part in payload_parts
            if part.part_type == PayloadPartType.TEXT
        )
        for pattern in config.keyword_patterns:
            try:
                if re.search(pattern, text):
                    return True
            except re.error:
                continue
        return False

    def _blocked_by_rate_limit(
        self,
        event: dict[str, Any],
        *,
        message_type: str,
    ) -> bool:
        config = self.settings.rate_limit
        if not config.enabled:
            return False
        if message_type == "group" or "group_id" in event:
            key = f"group:{event.get('group_id') or 'unknown'}"
        else:
            key = f"private:{event.get('user_id') or 'unknown'}"
        now = time.monotonic()
        with self._rate_lock:
            state = self._rate_state.setdefault(
                key,
                {"events": [], "cooldown_until": 0.0},
            )
            if now < float(state.get("cooldown_until", 0.0)):
                return True
            recent = [
                value
                for value in state.get("events", [])
                if now - float(value) <= config.window_seconds
            ]
            if len(recent) >= config.max_events:
                state["events"] = []
                state["cooldown_until"] = now + config.cooldown_seconds
                return True
            recent.append(now)
            state["events"] = recent
            state["cooldown_until"] = 0.0
        return False

    def _work_mode_for_target(self, target_id: str) -> int | None:
        for item in self.settings.work_mode_overrides:
            if item.target_id == target_id:
                return item.work_mode_id
        return None

    @staticmethod
    def _information_type(
        post_type: str,
        should_reply: bool,
    ) -> InformationType:
        del should_reply
        if post_type == "message":
            return InformationType.MESSAGE
        return {
            "notice": InformationType.NOTICE,
            "request": InformationType.REQUEST,
        }.get(post_type, InformationType.SYSTEM)

    def _file_upload_actions(
        self,
        action: StandardOutputAction,
        target: dict[str, Any],
        part: PayloadPart,
    ) -> list[dict[str, Any]]:
        if part.part_type != PayloadPartType.FILE:
            return []
        file_value = self._output_part_file_value(part)
        if not file_value:
            return []
        filename = self._output_part_filename(part)
        if action.target.kind == StandardTargetKind.GROUP_SESSION:
            return [
                {
                    "action": "upload_group_file",
                    "params": {
                        "group_id": int(target["group_id"]),
                        "file": file_value,
                        "name": filename,
                    },
                }
            ]
        return [
            {
                "action": "upload_private_file",
                "params": {
                    "user_id": int(target["user_id"]),
                    "file": file_value,
                    "name": filename,
                },
            }
        ]

    def _output_part_segments(self, part: PayloadPart) -> list[dict[str, Any]]:
        if part.part_type == PayloadPartType.TEXT:
            return [{"type": "text", "data": {"text": part.content or ""}}]
        if part.part_type == PayloadPartType.IMAGE:
            if part.attachment is not None and isinstance(part.attachment.metadata.get("meme"), dict):
                if not self.meme_enabled():
                    raise ValueError("beichen.memes.channel_disabled")
                if self.meme_asset_reader is None:
                    raise ValueError("beichen.memes.resolver_unavailable")
                value = "base64://" + base64.b64encode(self.meme_asset_reader(part.attachment)).decode("ascii")
                return [{"type": "image", "data": {"file": value, "sub_type": 1, "summary": "[表情包]"}}]
            value = self._output_part_file_value(part)
            return [{"type": "image", "data": {"file": value or part.part_id}}]
        if part.part_type in {PayloadPartType.AUDIO, PayloadPartType.VOICE}:
            value = self._output_part_file_value(part)
            return [{"type": "record", "data": {"file": value or part.part_id}}]
        if part.part_type == PayloadPartType.VIDEO:
            value = self._output_part_file_value(part)
            return [{"type": "video", "data": {"file": value or part.part_id}}]
        if part.part_type == PayloadPartType.FILE:
            return []
        if part.part_type == PayloadPartType.EMOJI:
            segment_type = str(part.metadata.get("segment_type") or "face")
            if segment_type.strip().lower() == "at":
                raise ValueError("beichen.qq.mention_requires_typed_payload")
            data = dict(part.metadata.get("data") or {})
            if part.content and "id" not in data:
                data["id"] = part.content
            return [{"type": segment_type, "data": data}]
        return [{"type": "text", "data": {"text": part.content or ""}}]

    @staticmethod
    def _output_part_file_value(part: PayloadPart) -> str | None:
        if part.asset_ref is not None:
            if part.asset_ref.uri:
                return part.asset_ref.uri
            for key in ("local_path", "path", "file"):
                value = part.asset_ref.metadata.get(key)
                if value:
                    return str(value)
        if part.attachment is not None:
            local = next(
                (
                    locator.value
                    for locator in part.attachment.locators
                    if locator.kind == AttachmentLocatorKind.LOCAL_PATH
                ),
                None,
            )
            if local:
                return local
            url = next(
                (
                    locator.value
                    for locator in part.attachment.locators
                    if locator.kind == AttachmentLocatorKind.URL
                ),
                None,
            )
            if url:
                return url
        return None

    @staticmethod
    def _output_part_filename(part: PayloadPart) -> str:
        if part.asset_ref is not None:
            if part.asset_ref.filename:
                return part.asset_ref.filename
            if part.asset_ref.uri:
                return Path(part.asset_ref.uri).name or part.asset_ref.asset_id
            return part.asset_ref.asset_id
        if part.attachment is not None:
            if part.attachment.filename:
                return part.attachment.filename
            for locator in part.attachment.locators:
                if locator.kind in {
                    AttachmentLocatorKind.LOCAL_PATH,
                    AttachmentLocatorKind.URL,
                }:
                    return Path(locator.value).name or part.attachment.attachment_id
            return part.attachment.attachment_id
        return part.part_id
