from __future__ import annotations

import hashlib
import json
import os
import tempfile
import threading
from contextlib import contextmanager
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Annotated, ClassVar, Literal

import regex
from pydantic import BaseModel, ConfigDict, Field, field_validator, model_validator

from ..contracts import (
    ConnectorManifest, ConnectorSource, ConnectorTrustLevel, ConnectorType,
    InformationType, MemoryPolicy, PayloadPart, PayloadPartType,
    ReplyPolicy, RoutingPolicy, StandardActor,
    StandardActorKind, StandardInformation, StandardTarget, StandardTargetKind,
)
from ..contracts.connector import InteractionInputModality, ReplyDecision, ReplyDecisionReason
from .bridge import ConnectorRuntimeBridge


FRAMEWORK_CONNECTOR_ID = "yichen.framework.main"
FRAMEWORK_ADAPTER = "yichen_framework"
FRAMEWORK_REGEX_TIMEOUT = "framework.group_regex_timeout"


def framework_mentions_display_name(text: str, display_name: str) -> bool:
    # Framework mentions are textual. Do not match a display name inside an address or longer handle.
    return bool(display_name and regex.search(
        r"(?<![\w@./+\\-])@" + regex.escape(display_name) + r"(?![\w@]|[./+-]+\w)",
        text,
    ))


class FrameworkMessage(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    _managed_personal: ClassVar[bool] = False

    workspace_id: str = Field(pattern=r"^[0-9a-f]{32}$")
    transport: Literal["server", "personal"]
    account_id: str = Field(pattern=r"^(?:[0-9a-f]{32}|[0-9a-f]{64})$")
    account_name: str = Field(min_length=1, max_length=256)
    actor_kind: Literal["user", "bot"] = "user"
    conversation_id: str = Field(pattern=r"^(?:[0-9a-f]{32}|[0-9a-f]{64})$")
    conversation_kind: Literal["group", "direct"]
    message_id: str = Field(min_length=1, max_length=256)
    text: str = Field(min_length=1, max_length=4000)
    timestamp_ms: int = Field(gt=0, lt=253402300800000)
    channel_role_id: str | None = Field(default=None, min_length=1, max_length=128)
    channel_role_label: str | None = Field(default=None, min_length=1, max_length=128)
    channel_role_kind: Literal["core_administrator", "administrator", "member", "custom"] | None = None

    @model_validator(mode="after")
    def validate_scope(self):
        role_fields = (self.channel_role_id, self.channel_role_label, self.channel_role_kind)
        if any(value is not None for value in role_fields):
            if self.transport != "server" or not all(value is not None for value in role_fields):
                raise ValueError("framework.channel_role_scope_invalid")
        if self._managed_personal and self.transport != "personal":
            raise ValueError("framework.personal_scope_invalid")
        if self.transport == "personal":
            valid_selector = (len(self.conversation_id) == 32 if self._managed_personal
                              else self.conversation_id == self.account_id)
            if (self.actor_kind != "user" or len(self.account_id) != 64 or self.conversation_kind != "direct"
                    or not valid_selector):
                raise ValueError("framework.personal_scope_invalid")
        elif len(self.account_id) != 32 or len(self.conversation_id) != 32:
            raise ValueError("framework.server_scope_invalid")
        if not self.text.strip() or len(self.text.encode("utf-8")) > 16000:
            raise ValueError("framework.message_text_invalid")
        return self


class FrameworkPersonalSessionMessage(FrameworkMessage):
    _managed_personal = True


class FrameworkNativePrincipalBinding(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True, frozen=True)
    person_id: str = Field(pattern=r"^[0-9a-f]{64}$")
    device_id: str = Field(pattern=r"^[0-9a-f]{32}$")
    source_workspace_id: str = Field(min_length=1, max_length=512)
    native_principal_id: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_native_binding(self):
        if (any(char.isspace() or ord(char) < 32 for char in self.source_workspace_id)
                or self.native_principal_id != hashlib.sha256(b"yichen.native-device-principal.v1\0"
                    + self.person_id.encode("utf-8") + b"\0" + self.device_id.encode("utf-8")).hexdigest()):
            raise ValueError("framework.native_creator_binding_invalid")
        return self


class FrameworkNativeServerOrigin(BaseModel):
    """Data from the host-only native creator path, never wire authority by itself."""
    model_config = ConfigDict(extra="forbid", strict=True, frozen=True)
    version: Literal[1]
    kind: Literal["server"]
    server_id: str = Field(pattern=r"^[0-9a-f]{32}$")
    workspace_id: str = Field(pattern=r"^[0-9a-f]{32}$")
    actor_ref: str = Field(pattern=r"^[0-9a-f]{32}$")
    verified_native_owner: FrameworkNativePrincipalBinding
    source_ref: None


class FrameworkNativeServerMessage(FrameworkMessage):
    """Only this separate strict native branch admits a creator64 Server account."""
    transport: Literal["server"]
    actor_kind: Literal["user"]
    account_id: str = Field(pattern=r"^[0-9a-f]{64}$")
    conversation_id: str = Field(pattern=r"^[0-9a-f]{32}$")
    origin: FrameworkNativeServerOrigin

    @model_validator(mode="after")
    def validate_scope(self):
        role_fields = (self.channel_role_id, self.channel_role_label, self.channel_role_kind)
        if (any(value is not None for value in role_fields) and not all(value is not None for value in role_fields)
                or self.origin.workspace_id != self.workspace_id
                or self.origin.verified_native_owner.native_principal_id != self.account_id
                or not self.account_name.strip() or not self.text.strip()
                or len(self.text.encode("utf-8")) > 16000):
            raise ValueError("framework.native_creator_scope_invalid")
        return self


class FrameworkNativeServerOriginV2(FrameworkNativeServerOrigin):
    version: Literal[2]

    @field_validator("version", mode="before")
    @classmethod
    def validate_version(cls, value):
        if type(value) is not int or value != 2:
            raise ValueError("framework.native_creator_version_invalid")
        return value


class FrameworkNativeServerMessageV2(FrameworkNativeServerMessage):
    """A public person account is data, not the native admission proof."""
    origin: FrameworkNativeServerOriginV2

    @model_validator(mode="after")
    def validate_scope(self):
        role_fields = (self.channel_role_id, self.channel_role_label, self.channel_role_kind)
        if (any(value is not None for value in role_fields) and not all(value is not None for value in role_fields)
                or self.origin.workspace_id != self.workspace_id
                or self.origin.verified_native_owner.person_id != self.account_id
                or not self.account_name.strip() or not self.text.strip()
                or len(self.text.encode("utf-8")) > 16000):
            raise ValueError("framework.native_creator_scope_invalid")
        return self


@dataclass(frozen=True)
class _NativeServerAdmission:
    proof_ref: str
    message: FrameworkNativeServerMessageV2


def native_server_origin_from_value(value: object) -> FrameworkNativeServerOrigin | FrameworkNativeServerOriginV2:
    if not isinstance(value, dict) or type(value.get("version")) is not int:
        raise ValueError("framework.native_creator_version_invalid")
    version = value["version"]
    if version == 1:
        return FrameworkNativeServerOrigin.model_validate(value)
    if version == 2:
        return FrameworkNativeServerOriginV2.model_validate(value)
    raise ValueError("framework.native_creator_version_invalid")


class FrameworkPdiMessage(BaseModel):
    """Host-only canonical event, separate from the legacy personal route."""

    model_config = ConfigDict(extra="forbid", strict=True)
    route_version: Literal["pdi.desktop.v1"]
    workspace_id: str = Field(pattern=r"^[0-9a-f]{32}$")
    host_device_id: str = Field(pattern=r"^[0-9a-f]{32}$")
    source_workspace_id: str = Field(min_length=1, max_length=512)
    source_device_id: str = Field(pattern=r"^[0-9a-f]{32}$")
    account_id: str = Field(pattern=r"^(?:[0-9a-f]{32}|[0-9a-f]{64})$")
    account_name: str = Field(min_length=1, max_length=256)
    actor_kind: Literal["user", "bot"]
    conversation_id: str = Field(pattern=r"^[0-9a-f]{32}$")
    conversation_kind: Literal["group", "direct"]
    event_id: str = Field(pattern=r"^[0-9a-f]{32}$")
    text: str = Field(min_length=1, max_length=4000)
    timestamp_ms: int = Field(gt=0, lt=253402300800000)

    @model_validator(mode="after")
    def validate_scope(self):
        if (len(self.account_id) != (64 if self.actor_kind == "user" else 32)
                or any(char.isspace() or ord(char) < 32 for char in self.source_workspace_id)
                or not self.account_name.strip() or not self.text.strip()
                or len(self.text.encode("utf-8")) > 16000
                or len(self.text.encode("utf-16-le")) // 2 > 4000):
            raise ValueError("framework.pdi_scope_invalid")
        return self

    @property
    def transport(self):
        return "personal"

    @property
    def message_id(self):
        return self.event_id

    @property
    def channel_role_kind(self):
        return None


@dataclass(frozen=True)
class _NativePdiAdmission:
    proof_ref: str
    message: FrameworkPdiMessage | FrameworkPdiMessageV2


@dataclass(frozen=True, slots=True)
class _NativePdiWorkbenchFeedbackAdmission:
    proof_ref: str
    task_id: str
    owner_run_id: str
    owner_event: object


class PdiHostSourceRef(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True, frozen=True)
    person_id: str = Field(pattern=r"^[0-9a-f]{64}$")
    device_id: str = Field(pattern=r"^[0-9a-f]{32}$")
    source_workspace_id: str = Field(min_length=1,max_length=512)

    @field_validator("source_workspace_id")
    @classmethod
    def validate_workspace(cls,value):
        if any(c.isspace() or ord(c)<32 for c in value):
            raise ValueError("framework.pdi_source_invalid")
        return value


class PdiSoftwareSourceRef(PdiHostSourceRef):
    software_id: Literal["beichen"]


class PdiPersonalScope(BaseModel):
    model_config = ConfigDict(extra="forbid",strict=True,frozen=True)
    kind: Literal["personal"]
    workspace_id: str = Field(min_length=1,max_length=512)

    @field_validator("workspace_id")
    @classmethod
    def validate_workspace(cls,value):
        return PdiHostSourceRef.validate_workspace(value)


class PdiServerScope(BaseModel):
    model_config = ConfigDict(extra="forbid",strict=True,frozen=True)
    kind: Literal["server"]
    server_id: str = Field(pattern=r"^[0-9a-f]{32}$")
    workspace_id: str = Field(pattern=r"^[0-9a-f]{32}$")


PdiScope = Annotated[PdiPersonalScope | PdiServerScope, Field(discriminator="kind")]


class PdiPersonalOrigin(PdiPersonalScope):
    version: int = Field(ge=1,le=1)
    actor_ref: str = Field(pattern=r"^[0-9a-f]{32}$")
    native_author: FrameworkNativePrincipalBinding | None
    source_ref: PdiSoftwareSourceRef | None


class PdiServerOrigin(PdiServerScope):
    version: int = Field(ge=1,le=1)
    actor_ref: str = Field(pattern=r"^[0-9a-f]{32}$")
    verified_native_owner: FrameworkNativePrincipalBinding | None
    source_ref: PdiSoftwareSourceRef | None


PdiOrigin = Annotated[PdiPersonalOrigin | PdiServerOrigin, Field(discriminator="kind")]


class PdiDeliveryRef(BaseModel):
    model_config = ConfigDict(extra="forbid",strict=True,frozen=True)
    scope: PdiScope
    recipient_actor_ref: str = Field(pattern=r"^[0-9a-f]{32}$")
    target_source_ref: PdiSoftwareSourceRef
    event_id: str = Field(pattern=r"^[0-9a-f]{32}$")
    event_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    origin_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")


class FrameworkPdiMessageV2(BaseModel):
    """Strict v3 issued data; native capture supplies its actual authority."""
    model_config = ConfigDict(extra="forbid",strict=True,frozen=True)
    route_version: Literal["pdi.desktop.v2"]
    workspace_id: str = Field(min_length=1,max_length=512)
    host_source_ref: PdiHostSourceRef
    account_id: str = Field(pattern=r"^(?:[0-9a-f]{32}|[0-9a-f]{64})$")
    account_name: str = Field(min_length=1,max_length=128)
    actor_kind: Literal["user","bot"]
    conversation_id: str = Field(pattern=r"^[0-9a-f]{32}$")
    conversation_kind: Literal["direct","group"]
    event_id: str = Field(pattern=r"^[0-9a-f]{32}$")
    text: str = Field(min_length=1,max_length=4000)
    timestamp_ms: int = Field(gt=0,lt=253402300800000)
    origin: PdiOrigin
    delivery: PdiDeliveryRef

    @model_validator(mode="after")
    def validate_issued(self):
        origin=self.origin
        proof=(origin.native_author if isinstance(origin,PdiPersonalOrigin) else origin.verified_native_owner)
        if (not self.text.strip() or not self.account_name.strip() or any(ord(c)<32 for c in self.account_name)
                or len(self.text.encode("utf-8"))>16000
                or len(self.text.encode("utf-16-le"))//2>4000 or origin.workspace_id!=self.workspace_id
                or self.delivery.event_id!=self.event_id
                or self.delivery.scope.model_dump()!=origin.model_dump(include={"kind","workspace_id","server_id"})):
            raise ValueError("framework.pdi_issued_scope_invalid")
        if self.actor_kind=="user":
            if origin.source_ref is not None or (isinstance(origin,PdiPersonalOrigin) and proof is None):
                raise ValueError("framework.pdi_human_origin_invalid")
            expected=proof.person_id if proof is not None else origin.actor_ref
            if self.account_id!=expected:
                raise ValueError("framework.pdi_human_account_invalid")
        elif (proof is not None or origin.source_ref is None or self.account_id!=origin.actor_ref
                or self.conversation_kind=="direct" or origin.source_ref==self.delivery.target_source_ref):
            raise ValueError("framework.pdi_bot_origin_invalid")
        def sha(value):
            return hashlib.sha256(json.dumps(value,ensure_ascii=False,sort_keys=True,separators=(",",":"),allow_nan=False).encode()).hexdigest()
        original={"event_id":self.event_id,"actor":{"kind":self.actor_kind,"account_id":self.account_id,"display_name":self.account_name},
            "conversation":{"id":self.conversation_id,"kind":self.conversation_kind},"text":self.text,"timestamp_ms":self.timestamp_ms,
            "origin":origin.model_dump(mode="json")}
        if self.delivery.event_sha256!=sha(original) or self.delivery.origin_sha256!=sha(original["origin"]):
            raise ValueError("framework.pdi_issued_hash_invalid")
        return self

    @property
    def transport(self): return self.origin.kind
    @property
    def message_id(self): return self.event_id
    @property
    def channel_role_kind(self): return None


class FrameworkSettings(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    revision: int = Field(default=0, ge=0)
    # Legacy wire and disk key; there is no longer an unconditional group mode.
    group_require_trigger: bool = True
    join_connected_servers: bool = False
    meme_enabled: bool = True
    group_regex_triggers: list[str] = Field(default_factory=list, max_length=16)
    tts_reply_policy: Literal[
        "voice_input_only", "always_voice", "always_text", "automatic"
    ] = "voice_input_only"

    def should_synthesize_reply(self, input_modality: InteractionInputModality | None) -> bool:
        if self.tts_reply_policy == "always_voice":
            return True
        if self.tts_reply_policy == "always_text":
            return False
        # Automatic is a reserved choice, not a model decision.
        return input_modality is InteractionInputModality.VOICE

    @field_validator("group_require_trigger")
    @classmethod
    def require_group_trigger(cls, _value: bool) -> bool:
        return True

    @field_validator("group_regex_triggers")
    @classmethod
    def validate_patterns(cls, values):
        for value in values:
            if not value or len(value) > 256:
                raise ValueError("framework.group_regex_invalid")
            try:
                regex.compile(value)
            except regex.error as error:
                raise ValueError("framework.group_regex_invalid") from error
        return values


class FrameworkSettingsStore:
    def __init__(self, path: Path) -> None:
        self.path = path
        self._lock = threading.RLock()
        self._pdi_activation_hosts: set[tuple[str, str]] = set()
        self._pdi_resume_hosts: dict[tuple[str,str],str] = {}

    def load(self) -> FrameworkSettings:
        with self._lock:
            if not self.path.exists():
                return FrameworkSettings()
            return FrameworkSettings.model_validate_json(self.path.read_text("utf-8"))

    @contextmanager
    def native_receive_admission(self, *, host: tuple[str, str] | None = None, route_version: str = "pdi.desktop.v1"):
        with self._lock:
            current = self.load()
            if not current.join_connected_servers:
                raise ValueError("framework.pdi_receiving_disabled")
            if route_version == "pdi.desktop.v1" and host is not None and host in self._pdi_activation_hosts:
                raise ValueError("framework.pdi_activation_blocked")
            if route_version=="pdi.desktop.v2" and host is not None and host in self._pdi_resume_hosts:
                raise ValueError("framework.pdi_activation_blocked")
            yield current

    def freeze_pdi_admission(self, host: tuple[str, str]) -> None:
        with self._lock:
            self._pdi_activation_hosts.add(host)

    def pdi_admission_frozen(self, host: tuple[str, str]) -> bool:
        with self._lock:
            return host in self._pdi_activation_hosts

    def resume_pdi_v2(self, host:tuple[str,str], reference:str) -> None:
        with self._lock:
            if self._pdi_resume_hosts.get(host)!=reference:
                raise ValueError("framework.pdi_resume_evidence_mismatch")
            self._pdi_activation_hosts.discard(host)
            del self._pdi_resume_hosts[host]

    def freeze_pdi_resume(self,host:tuple[str,str],reference:str) -> None:
        with self._lock:
            self._pdi_activation_hosts.add(host)
            self._pdi_resume_hosts[host]=reference

    def update(self, payload: dict) -> dict:
        with self._lock:
            required = {"expected_revision", "group_regex_triggers"}
            if (not isinstance(payload, dict) or not required.issubset(payload)
                    or set(payload) - required - {"group_require_trigger", "join_connected_servers",
                                                  "tts_reply_policy", "meme_enabled"}):
                raise ValueError("framework.settings_request_invalid")
            current = self.load()
            if type(payload["expected_revision"]) is not int or payload["expected_revision"] != current.revision:
                raise ValueError("framework.settings_conflict")
            settings = FrameworkSettings.model_validate({
                "revision": current.revision + 1,
                "group_require_trigger": payload.get("group_require_trigger", True),
                "join_connected_servers": payload.get("join_connected_servers", current.join_connected_servers),
                "group_regex_triggers": payload["group_regex_triggers"],
                "tts_reply_policy": payload.get("tts_reply_policy", current.tts_reply_policy),
                "meme_enabled": payload.get("meme_enabled", current.meme_enabled),
            })
            self.path.parent.mkdir(parents=True, exist_ok=True)
            descriptor, temporary = tempfile.mkstemp(dir=self.path.parent, suffix=".tmp")
            try:
                with os.fdopen(descriptor, "w", encoding="utf-8") as stream:
                    json.dump(settings.model_dump(), stream, ensure_ascii=False)
                    stream.flush()
                    os.fsync(stream.fileno())
                os.replace(temporary, self.path)
            finally:
                if os.path.exists(temporary):
                    os.unlink(temporary)
        return settings.model_dump()


class FrameworkConnector:
    connector_id = FRAMEWORK_CONNECTOR_ID

    def __init__(self) -> None:
        self.bridge = ConnectorRuntimeBridge()

    def manifest(self) -> ConnectorManifest:
        return ConnectorManifest(
            connector_id=self.connector_id, connector_name="Yichen Framework",
            connector_type=ConnectorType.CHAT_PLATFORM, connector_version="0.1.0",
            supported_platform=FRAMEWORK_ADAPTER,
            supported_modalities=[PayloadPartType.TEXT],
            trust_level=ConnectorTrustLevel.HIGH, official_reference=[],
            default_reply_policy=ReplyPolicy.NO_REPLY,
            default_memory_policy=MemoryPolicy.WRITE,
        )

    def information(self, message: FrameworkMessage | FrameworkPdiMessage | FrameworkPdiMessageV2, *, display_name: str,
                    settings: FrameworkSettings) -> StandardInformation:
        reason = ReplyDecisionReason.NO_TRIGGER
        diagnostic = None
        if message.conversation_kind == "direct":
            reason = ReplyDecisionReason.PRIVATE_ALWAYS
        elif framework_mentions_display_name(message.text, display_name):
            reason = ReplyDecisionReason.GROUP_MENTION
        else:
            for pattern in settings.group_regex_triggers:
                try:
                    if regex.search(pattern, message.text, timeout=0.02):
                        reason = ReplyDecisionReason.GROUP_REGEX
                        break
                except TimeoutError:
                    diagnostic = FRAMEWORK_REGEX_TIMEOUT
                    break
        should_reply = reason != ReplyDecisionReason.NO_TRIGGER
        session_id = f"framework:{message.workspace_id}:{message.conversation_kind}:{message.conversation_id}"
        return StandardInformation(
            information_type=InformationType.MESSAGE,
            connector_id=self.connector_id,
            timestamp=datetime.fromtimestamp(message.timestamp_ms / 1000, timezone.utc),
            source=ConnectorSource(
                platform=FRAMEWORK_ADAPTER, channel=message.transport,
                external_event_id=f"{message.workspace_id}:"
                    f"{message.origin.actor_ref if isinstance(message, FrameworkNativeServerMessage) else message.account_id}:"
                    f"{message.message_id}",
                metadata={"instance_id": message.workspace_id, "workspace_id": message.workspace_id},
            ),
            actor=StandardActor(kind=(StandardActorKind.BOT if message.actor_kind == "bot" else StandardActorKind.USER),
                                external_id=message.account_id, display_name=message.account_name,
                                metadata=({"channel_role": message.channel_role_label,
                                           "channel_role_id": message.channel_role_id,
                                           "channel_role_kind": message.channel_role_kind}
                                          if message.channel_role_kind is not None else {})),
            target=StandardTarget(
                kind=(StandardTargetKind.GROUP_SESSION if message.conversation_kind == "group"
                      else StandardTargetKind.DIRECT_SESSION),
                target_id=message.conversation_id,
                address={"workspace_id": message.workspace_id, "transport": message.transport,
                         "conversation_id": message.conversation_id, "account_id": message.account_id,
                         "session_id": session_id, "scope": message.conversation_kind},
            ),
            payload_parts=[PayloadPart(part_type=PayloadPartType.TEXT, content=message.text)],
            direct_user_interaction=should_reply,
            reply_policy=ReplyPolicy.SHOULD_REPLY if should_reply else ReplyPolicy.NO_REPLY,
            reply_decision=ReplyDecision(should_reply=should_reply, reason=reason),
            memory_policy=MemoryPolicy.WRITE,
            routing_policy=RoutingPolicy(session_id=session_id),
            metadata={"runtime_adapter": FRAMEWORK_ADAPTER,
                      "runtime_instance_id": message.workspace_id,
                      **({"authenticated_server_origin": message.origin.model_dump(mode="json")}
                         if isinstance(message, FrameworkNativeServerMessage) else {}),
                      **({"authenticated_pdi_origin": message.origin.model_dump(mode="json")}
                         if isinstance(message, FrameworkPdiMessageV2) else {}),
                      **({"diagnostic_code": diagnostic} if diagnostic else {})},
        )
