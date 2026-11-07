from __future__ import annotations

import hashlib
import json
import re
from datetime import datetime
from enum import StrEnum
from typing import Any
from urllib.parse import parse_qsl, urlencode, urlsplit, urlunsplit

from pydantic import Field, field_validator, model_validator

from ..contracts.common import (
    ContractModel,
    ExecutionId,
    InvocationId,
    LogicalWorkThreadId,
    RunId,
    ensure_json_serializable,
    ensure_utc,
)
from ..contracts.capability import (
    CapabilityInvocationGrant,
    ToolExecutionRequest,
    ToolExecutionResult,
)


EVIDENCE_RENDERER_VERSION = "m3.tool-evidence.v1"


class ToolExecutionOriginKind(StrEnum):
    MODEL = "model"
    UI = "ui"
    AUTOMATION = "automation"
    ABILITY_PROTOCOL = "ability_protocol"
    YICHEN = "yichen"
    SYSTEM = "system"
    LEGACY = "legacy"


class ToolExecutionCallerBinding(ContractModel):
    """Trusted caller identity stored beside the existing execution record."""

    origin_kind: ToolExecutionOriginKind
    run_id: RunId | None = None
    invocation_id: InvocationId | None = None
    source_adapter: str = Field(min_length=1, max_length=128)
    source_instance_id: str = Field(min_length=1, max_length=256)
    logical_thread_id: LogicalWorkThreadId | None = None
    logical_thread_generation: int | None = Field(default=None, ge=1)
    thread_bound: bool = False
    trusted_binding_ref: str | None = Field(default=None, min_length=1, max_length=512)
    origin_operation_id: str | None = Field(default=None, min_length=1, max_length=512)
    parent_operation_id: str | None = Field(default=None, min_length=1, max_length=512)
    protocol_invocation_id: str | None = Field(default=None, min_length=1, max_length=512)
    protocol_node_id: str | None = Field(default=None, min_length=1, max_length=256)

    @model_validator(mode="after")
    def validate_thread_binding(self) -> "ToolExecutionCallerBinding":
        has_thread = self.logical_thread_id is not None
        if has_thread != (self.logical_thread_generation is not None):
            raise ValueError("logical thread id and generation must be set together")
        if self.thread_bound and not has_thread:
            raise ValueError("thread-bound execution requires a logical thread")
        if self.origin_kind == ToolExecutionOriginKind.MODEL and (
            self.run_id is None or self.invocation_id is None
        ):
            raise ValueError("model execution requires run and invocation binding")
        if self.origin_kind == ToolExecutionOriginKind.ABILITY_PROTOCOL:
            if (
                self.parent_operation_id is None
                or self.protocol_invocation_id is None
                or self.protocol_node_id is None
            ):
                raise ValueError("ability protocol execution requires parent/node binding")
        if self.origin_kind in {
            ToolExecutionOriginKind.UI,
            ToolExecutionOriginKind.AUTOMATION,
            ToolExecutionOriginKind.YICHEN,
            ToolExecutionOriginKind.SYSTEM,
        } and self.trusted_binding_ref is None and self.origin_operation_id is None:
            raise ValueError("non-model execution requires a trusted binding reference")
        return self


class ToolEffectStage(StrEnum):
    LEGACY = "legacy"
    RESERVED = "reserved"
    NOT_APPLICABLE = "not_applicable"
    PREPARED = "prepared"
    STARTED = "started"
    RECEIPT_RECORDED = "receipt_recorded"
    RESULT_RECORDED = "result_recorded"
    UNCERTAIN = "uncertain"


class ToolEffectReceipt(ContractModel):
    """A provider/owner-issued reference, never a copy of effect payload data."""

    receipt_id: str = Field(min_length=1, max_length=512)
    owner_id: str = Field(min_length=1, max_length=256)
    effect_identity: str = Field(min_length=1, max_length=512)
    committed_at: datetime
    result_ref: str | None = Field(default=None, min_length=1, max_length=1_024)
    result_hash: str | None = Field(default=None, pattern=r"^[0-9a-f]{64}$")

    @field_validator("committed_at")
    @classmethod
    def validate_committed_at(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class ToolResultDeliveryReceipt(ContractModel):
    """Proof that a concrete result entered a later provider invocation."""

    receipt_id: str = Field(min_length=1, max_length=512)
    execution_id: ExecutionId
    source_run_id: RunId
    source_invocation_id: InvocationId
    delivered_run_id: RunId
    delivered_invocation_id: InvocationId
    provider_request_id: str = Field(min_length=1, max_length=512)
    delivered_at: datetime

    @field_validator("delivered_at")
    @classmethod
    def validate_delivered_at(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class ToolEvidenceTier(StrEnum):
    T0 = "t0"
    T1_CANDIDATE = "t1_candidate"
    T1 = "t1"
    T2 = "t2"
    T3 = "t3"
    T4 = "t4"


class ToolEvidenceProjection(ContractModel):
    execution_id: ExecutionId
    tier: ToolEvidenceTier
    renderer_version: str = EVIDENCE_RENDERER_VERSION
    content: Any
    content_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    offset: int = Field(default=0, ge=0)
    next_offset: int | None = Field(default=None, ge=0)
    total_bytes: int = Field(ge=0)
    complete: bool

    @field_validator("content")
    @classmethod
    def validate_content(cls, value: Any) -> Any:
        return ensure_json_serializable(value, field_name="content")


_SECRET_FRAGMENTS = (
    "authorization",
    "password",
    "passwd",
    "secret",
    "token",
    "cookie",
    "credential",
    "api_key",
    "apikey",
    "private_key",
)

_BEARER_PATTERN = re.compile(r"(?i)\bbearer\s+[a-z0-9._~+/=-]{8,}")
_AUTHORIZATION_PATTERN = re.compile(
    r"(?i)\bauthorization\s*[:=]\s*(?:basic|digest|bearer)?\s*[^\s,;]{6,}"
)
_API_KEY_PATTERN = re.compile(
    r"(?i)\b(?:sk|pk|api)[_-][a-z0-9_-]{12,}\b"
)
_COOKIE_PATTERN = re.compile(
    r"(?i)\b(?:session|sid|cookie|auth|token)=[^;\s]{6,}"
)
_PEM_PATTERN = re.compile(
    r"-----BEGIN [^-]*(?:PRIVATE KEY|CERTIFICATE)-----.*?"
    r"-----END [^-]*(?:PRIVATE KEY|CERTIFICATE)-----",
    re.DOTALL,
)
_WINDOWS_PATH_PATTERN = re.compile(r"(?i)(?<![a-z0-9_])[a-z]:\\[^\r\n\t\"']+")
_UNC_PATH_PATTERN = re.compile(r"\\\\[^\\\s]+\\[^\r\n\t\"']+")
_POSIX_PATH_PATTERN = re.compile(r"(?<![a-z0-9_])/(?:home|root|Users|var|tmp|etc)/[^\s\"']+")
_LONG_BLOB_PATTERN = re.compile(r"(?<![A-Za-z0-9+/=])[A-Za-z0-9+/]{160,}={0,2}(?![A-Za-z0-9+/=])")
_URL_PATTERN = re.compile(r"https?://[^\s\"'<>]+", re.IGNORECASE)


def build_safe_t0(
    request: ToolExecutionRequest,
    result: ToolExecutionResult,
    *,
    binding: ToolExecutionCallerBinding | None,
    effect_stage: ToolEffectStage,
    effect_receipt: ToolEffectReceipt | None,
    invocation_grant: CapabilityInvocationGrant | None = None,
    delivery_receipt: ToolResultDeliveryReceipt | None = None,
    late_result: Any = None,
) -> dict[str, Any]:
    """Build the single deterministic, secret-reduced evidence representation."""

    return _sanitize(
        {
            "renderer_version": EVIDENCE_RENDERER_VERSION,
            "execution_id": request.execution_id,
            "request": request.model_dump(mode="json"),
            "result": result.model_dump(mode="json"),
            "caller_binding": (
                binding.model_dump(mode="json") if binding is not None else None
            ),
            "invocation_grant": (
                invocation_grant.model_dump(mode="json")
                if invocation_grant is not None
                else None
            ),
            "effect": {
                "stage": effect_stage.value,
                "receipt": (
                    effect_receipt.model_dump(mode="json")
                    if effect_receipt is not None
                    else None
                ),
            },
            "late_result": late_result,
            "provider_delivery": (
                delivery_receipt.model_dump(mode="json")
                if delivery_receipt is not None
                else None
            ),
        }
    )


def render_projection(
    t0: dict[str, Any],
    tier: ToolEvidenceTier,
    *,
    max_bytes: int = 8_192,
    offset: int = 0,
) -> ToolEvidenceProjection:
    if max_bytes < 256:
        raise ValueError("max_bytes must be at least 256")
    if offset < 0:
        raise ValueError("offset cannot be negative")
    raw = _canonical_bytes(t0)
    execution_id = str(t0["execution_id"])
    projection_total_bytes = len(raw)
    if tier == ToolEvidenceTier.T0:
        content: Any = t0
        projection_offset = 0
        next_offset = None
        complete = True
    elif tier in {ToolEvidenceTier.T1_CANDIDATE, ToolEvidenceTier.T1}:
        if tier == ToolEvidenceTier.T1 and t0.get("provider_delivery") is None:
            raise ValueError("T1 requires a provider delivery receipt")
        delivered_content = dict(t0)
        # The receipt proves delivery; it was not itself part of what the
        # provider saw. Rebuild the same pre-delivery candidate exactly.
        delivered_content["provider_delivery"] = None
        delivered_raw = _canonical_bytes(delivered_content)
        delivered_hash = hashlib.sha256(delivered_raw).hexdigest()
        projection_total_bytes = len(delivered_raw)
        if len(delivered_raw) <= max_bytes:
            content = delivered_content
            complete = True
        else:
            result = t0.get("result") if isinstance(t0.get("result"), dict) else {}
            content = {
                "execution_id": execution_id,
                "status": result.get("status"),
                "capability_id": result.get("capability_id"),
                "evidence_ref": f"tool-execution:{execution_id}:{tier.value}",
                "full_content_hash": delivered_hash,
                "full_content_bytes": len(delivered_raw),
            }
            complete = False
        projection_offset = 0
        next_offset = None
    elif tier == ToolEvidenceTier.T2:
        result = t0.get("result") if isinstance(t0.get("result"), dict) else {}
        content = {
            "summary": (
                f"{result.get('llm_name', 'tool')} "
                f"{result.get('status', 'unknown')}"
            ),
            "execution_id": execution_id,
            "evidence_ref": f"tool-execution:{execution_id}:t4",
        }
        projection_offset = 0
        next_offset = None
        complete = True
    elif tier == ToolEvidenceTier.T3:
        request = t0.get("request") if isinstance(t0.get("request"), dict) else {}
        result = t0.get("result") if isinstance(t0.get("result"), dict) else {}
        effect = t0.get("effect") if isinstance(t0.get("effect"), dict) else {}
        content = {
            "execution_id": execution_id,
            "run_id": result.get("run_id") or request.get("run_id"),
            "invocation_id": result.get("invocation_id")
            or request.get("invocation_id"),
            "capability_id": result.get("capability_id")
            or request.get("capability_id"),
            "llm_name": result.get("llm_name") or request.get("llm_name"),
            "status": result.get("status"),
            "error_code": result.get("error_code"),
            "started_at": result.get("started_at"),
            "finished_at": result.get("finished_at"),
            "result_bytes": result.get("result_bytes"),
            "effect_stage": effect.get("stage"),
            "has_effect_receipt": effect.get("receipt") is not None,
            "evidence_ref": f"tool-execution:{execution_id}:t4",
        }
        projection_offset = 0
        next_offset = None
        complete = True
    else:
        start = _utf8_boundary(raw, min(offset, len(raw)), forward=True)
        end = _utf8_boundary(raw, min(len(raw), start + max_bytes), forward=False)
        if end <= start and start < len(raw):
            end = _utf8_boundary(raw, min(len(raw), start + max_bytes + 4), forward=True)
        chunk = raw[start:end]
        content = {
            "encoding": "utf-8",
            "text": chunk.decode("utf-8"),
        }
        projection_offset = start
        next_offset = end if end < len(raw) else None
        complete = start == 0 and end == len(raw)
    projection_bytes = _canonical_bytes(content)
    return ToolEvidenceProjection(
        execution_id=execution_id,
        tier=tier,
        content=content,
        content_hash=hashlib.sha256(projection_bytes).hexdigest(),
        offset=projection_offset,
        next_offset=next_offset,
        total_bytes=projection_total_bytes,
        complete=complete,
    )


def _sanitize(value: Any, *, key: str | None = None) -> Any:
    if key is not None and _is_secret_key(key):
        return "[REDACTED]"
    if isinstance(value, dict):
        return {str(k): _sanitize(v, key=str(k)) for k, v in value.items()}
    if isinstance(value, list):
        return [_sanitize(item) for item in value]
    if isinstance(value, str):
        return _sanitize_text(_sanitize_url(value))
    return value


def _is_secret_key(key: str) -> bool:
    normalized = key.casefold().replace("-", "_")
    return any(fragment in normalized for fragment in _SECRET_FRAGMENTS)


def _sanitize_url(value: str) -> str:
    try:
        parsed = urlsplit(value)
    except ValueError:
        return value
    if parsed.scheme not in {"http", "https"} or not parsed.netloc:
        return value
    query = [
        (name, "[REDACTED]" if _is_secret_key(name) else item)
        for name, item in parse_qsl(parsed.query, keep_blank_values=True)
    ]
    netloc = parsed.hostname or ""
    try:
        port = parsed.port
    except ValueError:
        port = None
    if port is not None:
        netloc = f"{netloc}:{port}"
    return urlunsplit((parsed.scheme, netloc, parsed.path, urlencode(query), ""))


def _sanitize_text(value: str) -> str:
    value = _PEM_PATTERN.sub("[CREDENTIAL_BLOB_REDACTED]", value)
    value = _URL_PATTERN.sub(lambda item: _sanitize_url(item.group(0)), value)
    value = _AUTHORIZATION_PATTERN.sub("Authorization: [REDACTED]", value)
    value = _BEARER_PATTERN.sub("Bearer [REDACTED]", value)
    value = _API_KEY_PATTERN.sub("[API_KEY_REDACTED]", value)
    value = _COOKIE_PATTERN.sub("[COOKIE_REDACTED]", value)
    value = _LONG_BLOB_PATTERN.sub("[BLOB_REDACTED]", value)
    value = _WINDOWS_PATH_PATTERN.sub("[ABSOLUTE_PATH_REDACTED]", value)
    value = _UNC_PATH_PATTERN.sub("[ABSOLUTE_PATH_REDACTED]", value)
    value = _POSIX_PATH_PATTERN.sub("[ABSOLUTE_PATH_REDACTED]", value)
    return value


def _canonical_bytes(value: Any) -> bytes:
    return json.dumps(
        value,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8")


def _utf8_boundary(raw: bytes, position: int, *, forward: bool) -> int:
    position = max(0, min(position, len(raw)))
    if position in {0, len(raw)}:
        return position
    if forward:
        while position < len(raw) and raw[position] & 0xC0 == 0x80:
            position += 1
    else:
        while position > 0 and raw[position] & 0xC0 == 0x80:
            position -= 1
    return position
