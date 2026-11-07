from __future__ import annotations

import hashlib
import json
import re
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass, field
from enum import StrEnum
from types import MappingProxyType
from typing import Annotated, Any, Literal, Protocol, Self
from urllib.parse import SplitResult, urlsplit, urlunsplit

from pydantic import BaseModel, Field, JsonValue, ValidationInfo, WrapValidator, field_validator, model_validator

from .contracts import (
    ArtifactRef,
    AgentExecutionOwner,
    ProvenanceRef,
    ProvenanceSourceKind,
    WorkbenchV2Contract,
    canonical_json_bytes,
    canonical_sha256,
    _freeze_json_containers,
    _is_runtime_accepted_contract,
)
from .timing_diagnostics import timed
from .generated_digests import create_with_digests, set_or_check_digest


ARTIFACT_PIPELINE_SCHEMA_VERSION: Literal["1.0"] = "1.0"
DEFAULT_MODEL_PROJECTION_BYTES = 32 * 1024
DEFAULT_LEDGER_PROJECTION_BYTES = 8 * 1024
DEFAULT_UI_PROJECTION_BYTES = 16 * 1024
DEFAULT_SECONDARY_MODEL_BYTES = 8 * 1024
OUTPUT_PROJECTION_MEDIA_TYPE = "application/vnd.yichen.output-projection+json"


_SHA256_PATTERN = r"^[0-9a-f]{64}$"
_REFERENCE_PATTERN = r"^[A-Za-z0-9][A-Za-z0-9._:@/-]{0,191}$"
_SENSITIVE_KEY = re.compile(
    r"(?:secret|password|passwd|cookie|authorization|api[_-]?key|access[_-]?token|"
    r"refresh[_-]?token|profile|user[_-]?data|person|persona|path|home[_-]?dir)",
    re.IGNORECASE,
)
_AUTHORIZATION_VALUE = re.compile(
    r"(?:"
    r"\bAuthorization\s*[:=]\s*(?:"
    r"Bearer\s+[A-Za-z0-9._~+/:=-]+"
    r"|Basic\s+[A-Za-z0-9+/=]+"
    r"|Digest\s+[A-Za-z][A-Za-z0-9_-]*\s*=[^\r\n]*"
    r")"
    r"|\b(?:"
    r"Bearer\s+[A-Za-z0-9._~+/:=-]{8,}"
    r"|Basic\s+[A-Za-z0-9+/=]{8,}"
    r"|Digest\s+[A-Za-z][A-Za-z0-9_-]*\s*=[^\r\n]*"
    r")"
    r")",
    re.IGNORECASE,
)
_KEY_VALUE = re.compile(
    r"(?i)\b(api[_-]?key|access[_-]?token|refresh[_-]?token|token|secret|"
    r"password|passwd|cookie|authorization|credential|private[_-]?key|"
    r"client[_-]?secret)\s*[:=]\s*(?P<sensitive_value>[^\s,;]+)"
)
_WINDOWS_PATH = re.compile(r"(?<![A-Za-z0-9])[A-Za-z]:[\\/][^\r\n\"']+")
_UNC_PATH = re.compile(r"\\\\[^\\/\s]+[\\/][^\r\n\"']+")
_POSIX_LOCAL_PATH = re.compile(
    r"(?:~/(?=[^\s\"'<>])|(?<![A-Za-z0-9:/])/(?!/))[^\s\"'<>]+"
)
_FILE_URI = re.compile(r"\bfile://", re.IGNORECASE)
_FORBIDDEN_MODEL_KEYS = {
    "access_token",
    "account_id",
    "account_name",
    "agent_authority_namespace",
    "agent_id",
    "agent_identity",
    "agent_identity_ref",
    "agent_name",
    "api_key",
    "auth_token",
    "authorization",
    "bearer_token",
    "child_agent_id",
    "client_secret",
    "committed_by",
    "controller_authority",
    "controller_commit",
    "cookie",
    "credential",
    "credential_generation",
    "credentials",
    "display_name",
    "display_title",
    "en_us_name",
    "english_name_key",
    "execution_id",
    "generation_fence",
    "b04_head_sequence",
    "b04_head_transaction_sha256",
    "identity",
    "identity_ref",
    "lease_id",
    "lease_deadline_unix_ms",
    "locale",
    "main_agent_id",
    "model_option_ref",
    "owner_identity",
    "parent_main_agent",
    "passwd",
    "password",
    "person_id",
    "private_key",
    "private_route_fingerprint",
    "private_route_fingerprint_sha256",
    "provider_ref",
    "profile_id",
    "proposed_by",
    "proxy_authorization",
    "reasoning_option_ref",
    "refresh_token",
    "secret",
    "session_id",
    "session_token",
    "set_cookie",
    "source_authority_ref",
    "source_authority",
    "settings_revision",
    "route_topology_revision",
    "admission_request_sha256",
    "request_sha256",
    "title",
    "title_excerpt",
    "token",
    "user_name",
    "username",
    "zh_cn_name",
}
_FORBIDDEN_MODEL_KEY_SUFFIXES = (
    "_access_token",
    "_api_key",
    "_auth_token",
    "_bearer_token",
    "_client_secret",
    "_cookie",
    "_credential",
    "_credentials",
    "_password",
    "_passwd",
    "_private_key",
    "_refresh_token",
    "_session_token",
)


class ArtifactPipelineError(RuntimeError):
    pass


class ArtifactIntegrityError(ArtifactPipelineError):
    pass


class ArtifactPolicyError(ArtifactPipelineError):
    pass


class ProjectorNotRegisteredError(ArtifactPipelineError):
    def __init__(self, descriptor: ArtifactDescriptor) -> None:
        super().__init__(
            f"no OutputProjector is registered for {descriptor.projector_ref} "
            f"revision {descriptor.projector_revision}"
        )
        self.descriptor = descriptor
        self.canonical_artifact = descriptor.artifact


class ProjectionTooLargeError(ArtifactPipelineError):
    pass


class ArtifactSourceKind(StrEnum):
    TOOL_RESULT = "tool_result"
    WEB_RESULT = "web_result"
    CHILD_RESULT = "child_result"
    PROVIDER_RESULT = "provider_result"
    FILE_RESULT = "file_result"
    MODULE_RESULT = "module_result"


class ArtifactEncoding(StrEnum):
    UTF8 = "utf-8"
    CANONICAL_JSON = "canonical-json"
    BINARY = "binary"


class ArtifactTerminalState(StrEnum):
    SUCCEEDED = "succeeded"
    FAILED = "failed"
    CANCELLED = "cancelled"
    OUTCOME_UNKNOWN = "outcome_unknown"
    REPORT_MISSING = "report_missing"


class SourceUriRedactionPolicy(StrEnum):
    ORIGIN_AND_DIGEST = "origin_and_digest"
    DIGEST_ONLY = "digest_only"


class ProjectionSurface(StrEnum):
    MODEL = "model"
    LEDGER = "ledger"
    UI_DIAGNOSTIC = "ui_diagnostic"


_PROVENANCE_SOURCE_KIND = {
    ArtifactSourceKind.TOOL_RESULT: ProvenanceSourceKind.TOOL,
    ArtifactSourceKind.WEB_RESULT: ProvenanceSourceKind.WEB_OPEN,
    ArtifactSourceKind.CHILD_RESULT: ProvenanceSourceKind.CHILD,
    ArtifactSourceKind.PROVIDER_RESULT: ProvenanceSourceKind.MODULE,
    ArtifactSourceKind.FILE_RESULT: ProvenanceSourceKind.FILE,
    ArtifactSourceKind.MODULE_RESULT: ProvenanceSourceKind.MODULE,
}


class SourceUriEvidence(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = ARTIFACT_PIPELINE_SCHEMA_VERSION
    policy: SourceUriRedactionPolicy
    source_uri_sha256: str = Field(pattern=_SHA256_PATTERN)
    redacted_uri: str = Field(min_length=1, max_length=512)

    @field_validator("redacted_uri")
    @classmethod
    def reject_sensitive_uri_parts(cls, value: str) -> str:
        if any(marker in value for marker in ("?", "#", "@", "\\")):
            raise ValueError("redacted URI contains credentials, query, fragment, or path")
        if _SENSITIVE_KEY.search(value):
            raise ValueError("redacted URI contains a sensitive label")
        return value


def redact_source_uri(
    source_uri: str,
    *,
    policy: SourceUriRedactionPolicy = SourceUriRedactionPolicy.ORIGIN_AND_DIGEST,
) -> SourceUriEvidence:
    if not source_uri or source_uri != source_uri.strip():
        raise ValueError("source URI must be non-blank and already trimmed")
    digest = hashlib.sha256(source_uri.encode("utf-8")).hexdigest()
    if policy is SourceUriRedactionPolicy.DIGEST_ONLY:
        redacted = f"uri-sha256:{digest}"
    else:
        parsed = urlsplit(source_uri)
        if parsed.scheme.lower() not in {"http", "https"} or not parsed.hostname:
            redacted = f"uri-sha256:{digest}"
        else:
            hostname = parsed.hostname.encode("idna").decode("ascii").lower()
            port = parsed.port
            display_host = f"[{hostname}]" if ":" in hostname else hostname
            netloc = display_host if port is None else f"{display_host}:{port}"
            origin = SplitResult(parsed.scheme.lower(), netloc, "", "", "")
            redacted = urlunsplit(origin)
    return SourceUriEvidence(
        policy=policy,
        source_uri_sha256=digest,
        redacted_uri=redacted,
    )


class ArtifactIngress(WorkbenchV2Contract):
    """Authority-bound declaration for bytes before any model/UI projection."""

    schema_version: Literal["1.0"] = ARTIFACT_PIPELINE_SCHEMA_VERSION
    execution_id: str = Field(min_length=1, max_length=192, pattern=_REFERENCE_PATTERN)
    owner: AgentExecutionOwner
    source_kind: ArtifactSourceKind
    generation: int = Field(ge=1)
    created_sequence: int = Field(ge=1)
    call_ref: str = Field(min_length=1, max_length=192, pattern=_REFERENCE_PATTERN)
    attempt_ref: str = Field(min_length=1, max_length=192, pattern=_REFERENCE_PATTERN)
    result_ref: str = Field(min_length=1, max_length=192, pattern=_REFERENCE_PATTERN)
    terminal_state: ArtifactTerminalState
    route_fingerprint_sha256: str | None = Field(
        default=None, pattern=_SHA256_PATTERN
    )
    tool_descriptor_ref: str | None = Field(
        default=None, min_length=1, max_length=192, pattern=_REFERENCE_PATTERN
    )
    child_assignment_id: str | None = Field(
        default=None, min_length=1, max_length=192, pattern=_REFERENCE_PATTERN
    )
    child_result_record_id: str | None = Field(
        default=None, min_length=1, max_length=192, pattern=_REFERENCE_PATTERN
    )
    source_uri: SourceUriEvidence | None = None
    media_type: str = Field(min_length=3, max_length=160)
    encoding: ArtifactEncoding
    size_bytes: int = Field(ge=0)
    content_sha256: str = Field(pattern=_SHA256_PATTERN)
    receipt_ref: str | None = Field(
        default=None, min_length=1, max_length=192, pattern=_REFERENCE_PATTERN
    )
    provenance_ref: str = Field(
        min_length=1, max_length=192, pattern=_REFERENCE_PATTERN
    )
    projector_ref: str = Field(
        min_length=1, max_length=192, pattern=_REFERENCE_PATTERN
    )
    projector_revision: int = Field(ge=1)
    acquired_at_unix_ms: int = Field(ge=0)

    @field_validator(
        "call_ref",
        "attempt_ref",
        "result_ref",
        "tool_descriptor_ref",
        "child_assignment_id",
        "child_result_record_id",
        "receipt_ref",
        "provenance_ref",
        "projector_ref",
    )
    @classmethod
    def reject_sensitive_references(cls, value: str | None) -> str | None:
        if value is not None and _SENSITIVE_KEY.search(value):
            raise ValueError("artifact reference contains a sensitive authority label")
        return value

    @model_validator(mode="after")
    def validate_authority_and_pairing(self) -> Self:
        if self.owner.task_execution_id != self.execution_id:
            raise ValueError("artifact owner belongs to another TaskExecution")
        _validate_artifact_shape(
            source_kind=self.source_kind,
            terminal_state=self.terminal_state,
            route_fingerprint_sha256=self.route_fingerprint_sha256,
            tool_descriptor_ref=self.tool_descriptor_ref,
            child_assignment_id=self.child_assignment_id,
            child_result_record_id=self.child_result_record_id,
            receipt_ref=self.receipt_ref,
            encoding=self.encoding,
            media_type=self.media_type,
        )
        return self


class ArtifactDescriptor(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = ARTIFACT_PIPELINE_SCHEMA_VERSION
    execution_id: str = Field(min_length=1, max_length=192, pattern=_REFERENCE_PATTERN)
    owner: AgentExecutionOwner
    source_kind: ArtifactSourceKind
    generation: int = Field(ge=1)
    created_sequence: int = Field(ge=1)
    call_ref: str = Field(min_length=1, max_length=192, pattern=_REFERENCE_PATTERN)
    attempt_ref: str = Field(min_length=1, max_length=192, pattern=_REFERENCE_PATTERN)
    result_ref: str = Field(min_length=1, max_length=192, pattern=_REFERENCE_PATTERN)
    terminal_state: ArtifactTerminalState
    route_fingerprint_sha256: str | None = Field(
        default=None, pattern=_SHA256_PATTERN
    )
    tool_descriptor_ref: str | None = Field(
        default=None, min_length=1, max_length=192, pattern=_REFERENCE_PATTERN
    )
    child_assignment_id: str | None = Field(
        default=None, min_length=1, max_length=192, pattern=_REFERENCE_PATTERN
    )
    child_result_record_id: str | None = Field(
        default=None, min_length=1, max_length=192, pattern=_REFERENCE_PATTERN
    )
    source_uri: SourceUriEvidence | None = None
    encoding: ArtifactEncoding
    artifact: ArtifactRef
    receipt_ref: str | None = Field(
        default=None, min_length=1, max_length=192, pattern=_REFERENCE_PATTERN
    )
    provenance: ProvenanceRef
    projector_ref: str = Field(
        min_length=1, max_length=192, pattern=_REFERENCE_PATTERN
    )
    projector_revision: int = Field(ge=1)
    descriptor_sha256: str = Field(pattern=_SHA256_PATTERN)

    @field_validator(
        "call_ref",
        "attempt_ref",
        "result_ref",
        "tool_descriptor_ref",
        "child_assignment_id",
        "child_result_record_id",
        "receipt_ref",
        "projector_ref",
    )
    @classmethod
    def reject_sensitive_references(cls, value: str | None) -> str | None:
        if value is not None and _SENSITIVE_KEY.search(value):
            raise ValueError("artifact descriptor contains a sensitive authority label")
        return value

    @model_validator(mode="after")
    def validate_descriptor(self, info: ValidationInfo) -> Self:
        if self.owner.task_execution_id != self.execution_id:
            raise ValueError("artifact descriptor owner belongs to another execution")
        _validate_artifact_shape(
            source_kind=self.source_kind,
            terminal_state=self.terminal_state,
            route_fingerprint_sha256=self.route_fingerprint_sha256,
            tool_descriptor_ref=self.tool_descriptor_ref,
            child_assignment_id=self.child_assignment_id,
            child_result_record_id=self.child_result_record_id,
            receipt_ref=self.receipt_ref,
            encoding=self.encoding,
            media_type=self.artifact.media_type,
        )
        if (
            self.provenance.content_sha256 != self.artifact.sha256
            or self.provenance.acquired_at_unix_ms < 0
        ):
            raise ValueError("artifact provenance does not bind canonical content")
        if self.artifact.artifact_ref != f"artifact:{self.artifact.sha256}":
            raise ValueError("artifact descriptor is not B03 content-addressed")
        if self.provenance.source_kind is not _PROVENANCE_SOURCE_KIND[self.source_kind]:
            raise ValueError("artifact provenance source kind disagrees with descriptor")
        expected_source_ref = _provenance_source_ref(
            execution_id=self.execution_id,
            source_kind=self.source_kind,
            call_ref=self.call_ref,
            attempt_ref=self.attempt_ref,
            result_ref=self.result_ref,
            source_uri=self.source_uri,
        )
        if self.provenance.source_ref != expected_source_ref:
            raise ValueError("artifact provenance source identity disagrees with descriptor")
        if _SENSITIVE_KEY.search(self.provenance.provenance_ref):
            raise ValueError("artifact provenance reference contains a sensitive label")
        unsigned = self.model_dump(mode="json", exclude={"descriptor_sha256"})
        set_or_check_digest(self, info, "descriptor_sha256", canonical_sha256(unsigned),
                            "artifact descriptor digest does not match")
        return self


class OutputProjectionPolicy(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = ARTIFACT_PIPELINE_SCHEMA_VERSION
    policy_ref: str = Field(
        min_length=1, max_length=192, pattern=_REFERENCE_PATTERN
    )
    policy_revision: int = Field(ge=1)
    model_max_bytes: int = Field(
        default=DEFAULT_MODEL_PROJECTION_BYTES, ge=256, le=1024 * 1024
    )
    secondary_model_max_bytes: int = Field(
        default=DEFAULT_SECONDARY_MODEL_BYTES, ge=256, le=1024 * 1024
    )
    ledger_max_bytes: int = Field(
        default=DEFAULT_LEDGER_PROJECTION_BYTES, ge=256, le=1024 * 1024
    )
    ui_max_bytes: int = Field(
        default=DEFAULT_UI_PROJECTION_BYTES, ge=256, le=1024 * 1024
    )
    text_head_characters: int = Field(default=1024, ge=0, le=32_768)
    text_tail_characters: int = Field(default=512, ge=0, le=32_768)
    policy_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_policy(self) -> Self:
        if self.secondary_model_max_bytes > self.model_max_bytes:
            raise ValueError("secondary model projection cannot exceed its primary limit")
        unsigned = self.model_dump(mode="json", exclude={"policy_sha256"})
        if canonical_sha256(unsigned) != self.policy_sha256:
            raise ValueError("projection policy digest does not match")
        return self

    @classmethod
    def create(cls, **values: Any) -> Self:
        payload = {
            "schema_version": ARTIFACT_PIPELINE_SCHEMA_VERSION,
            **values,
        }
        payload["policy_sha256"] = canonical_sha256(payload)
        return cls.model_validate(payload)


class ProjectionDraft(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = ARTIFACT_PIPELINE_SCHEMA_VERSION
    model: dict[str, JsonValue]
    ledger: dict[str, JsonValue]
    ui_diagnostic: dict[str, JsonValue]


@dataclass(frozen=True, slots=True)
class _PreparedProjectionPayload:
    """One projection's short-lived validated payload and persistence bytes."""

    payload: Mapping[str, JsonValue]
    encoded: bytes = field(init=False)
    digest: str = field(init=False)

    def __post_init__(self) -> None:
        payload = _freeze_json_containers(self.payload)
        encoded = canonical_json_bytes(payload)
        object.__setattr__(self, "payload", payload)
        object.__setattr__(self, "encoded", encoded)
        object.__setattr__(self, "digest", hashlib.sha256(encoded).hexdigest())


@dataclass(frozen=True, slots=True)
class _PreparedArtifactPayload:
    payload: object
    encoding: ArtifactEncoding
    encoded: bytes = field(init=False)
    digest: str = field(init=False)

    @property
    def source(self) -> object:
        return self.payload

    def __post_init__(self) -> None:
        payload = self.payload
        if isinstance(payload, BaseModel) and not _is_runtime_accepted_contract(payload):
            payload = payload.model_dump(mode="json", by_alias=True, exclude_none=False)
        if self.encoding is ArtifactEncoding.CANONICAL_JSON and isinstance(payload, (bytes, str)):
            payload = json.loads(payload)
        payload = _freeze_json_containers(payload)
        encoded = canonicalize_artifact_payload(payload, encoding=self.encoding)
        object.__setattr__(self, "payload", payload)
        object.__setattr__(self, "encoded", encoded)
        object.__setattr__(self, "digest", hashlib.sha256(encoded).hexdigest())


def prepare_artifact_payload(payload: object, *, encoding: ArtifactEncoding) -> _PreparedArtifactPayload:
    if type(payload) is _PreparedArtifactPayload:
        if payload.encoding is not encoding:
            raise ArtifactIntegrityError("prepared artifact encoding does not match ingress")
        return payload
    return _PreparedArtifactPayload(payload, encoding)


@dataclass(frozen=True, slots=True)
class _ProjectionAcceptance:
    target: object
    prepared: _PreparedProjectionPayload


def _accept_prepared_projection(value: object, handler: Any, info: ValidationInfo) -> object:
    context = info.context
    if type(context) is _ProjectionAcceptance and value is context.prepared.payload:
        return value
    return handler(value)


class OutputProjector(Protocol):
    def project(
        self,
        *,
        descriptor: ArtifactDescriptor,
        canonical_payload: bytes,
        policy: OutputProjectionPolicy,
    ) -> ProjectionDraft: ...


@dataclass(frozen=True)
class _ProjectorRegistration:
    projector_ref: str
    projector_revision: int
    projector: OutputProjector
    policy: OutputProjectionPolicy


class OutputProjectorRegistry:
    """Explicit, sealable registry; media-type guessing is intentionally absent."""

    def __init__(self) -> None:
        self._registrations: Mapping[tuple[str, int], _ProjectorRegistration] = {}
        self._sealed = False
        self._registry_sha256: str | None = None

    def register(
        self,
        *,
        projector_ref: str,
        projector_revision: int,
        projector: OutputProjector,
        policy: OutputProjectionPolicy,
    ) -> None:
        if self._sealed:
            raise ArtifactPolicyError("OutputProjector registry is sealed")
        key = (projector_ref, projector_revision)
        registration = _ProjectorRegistration(
            projector_ref=projector_ref,
            projector_revision=projector_revision,
            projector=projector,
            policy=policy,
        )
        existing = self._registrations.get(key)
        if existing is not None and existing != registration:
            raise ArtifactPolicyError("OutputProjector registration conflicts")
        assert isinstance(self._registrations, dict)
        self._registrations[key] = registration

    def seal(self) -> str:
        if self._sealed:
            return self.registry_sha256
        self._registry_sha256 = self.registry_sha256
        self._registrations = MappingProxyType(dict(self._registrations))
        self._sealed = True
        return self._registry_sha256

    @property
    def registry_sha256(self) -> str:
        if self._registry_sha256 is not None:
            return self._registry_sha256
        rows = [
            {
                "projector_ref": item.projector_ref,
                "projector_revision": item.projector_revision,
                "policy_ref": item.policy.policy_ref,
                "policy_sha256": item.policy.policy_sha256,
            }
            for item in sorted(
                self._registrations.values(),
                key=lambda value: (value.projector_ref, value.projector_revision),
            )
        ]
        return canonical_sha256(rows)

    def resolve(self, descriptor: ArtifactDescriptor) -> _ProjectorRegistration:
        registration = self._registrations.get(
            (descriptor.projector_ref, descriptor.projector_revision)
        )
        if registration is None:
            raise ProjectorNotRegisteredError(descriptor)
        return registration


class ProjectionArtifact(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = ARTIFACT_PIPELINE_SCHEMA_VERSION
    surface: ProjectionSurface
    artifact: ArtifactRef
    raw_artifact: ArtifactRef
    projector_ref: str = Field(
        min_length=1, max_length=192, pattern=_REFERENCE_PATTERN
    )
    projector_revision: int = Field(ge=1)
    policy_ref: str = Field(min_length=1, max_length=192, pattern=_REFERENCE_PATTERN)
    policy_sha256: str = Field(pattern=_SHA256_PATTERN)
    projection_sha256: str = Field(pattern=_SHA256_PATTERN)
    projection_size_bytes: int = Field(ge=0)
    secondary_projection: bool
    payload: Annotated[dict[str, JsonValue], WrapValidator(_accept_prepared_projection)]

    @model_validator(mode="after")
    def validate_projection(self, info: ValidationInfo) -> Self:
        context = info.context
        encoded = (
            context.prepared.encoded
            if type(context) is _ProjectionAcceptance and context.target is self
            and self.payload is context.prepared.payload
            else canonical_json_bytes(self.payload)
        )
        digest = (
            context.prepared.digest
            if type(context) is _ProjectionAcceptance and context.target is self
            and self.payload is context.prepared.payload
            else hashlib.sha256(encoded).hexdigest()
        )
        if (
            digest != self.projection_sha256
            or self.artifact.sha256 != digest
            or self.artifact.size_bytes != len(encoded)
            or self.projection_size_bytes != len(encoded)
        ):
            raise ValueError("projection bytes do not match their artifact descriptor")
        if self.artifact.artifact_ref != f"artifact:{self.artifact.sha256}":
            raise ValueError("projection artifact is not B03 content-addressed")
        if self.raw_artifact.artifact_ref != f"artifact:{self.raw_artifact.sha256}":
            raise ValueError("raw artifact is not B03 content-addressed")
        if self.artifact.media_type != OUTPUT_PROJECTION_MEDIA_TYPE:
            raise ValueError("projection artifact has an unregistered media type")
        if self.artifact == self.raw_artifact:
            raise ValueError("projection artifact cannot alias canonical raw content")
        if self.surface is ProjectionSurface.MODEL and not (
            type(context) is _ProjectionAcceptance and context.target is self
            and self.payload is context.prepared.payload
        ):
            _validate_registered_model_payload(
                projector_ref=self.projector_ref,
                projector_revision=self.projector_revision,
                payload=self.payload,
                secondary=self.secondary_projection,
            )
        return self


class ProjectedArtifactBundle(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = ARTIFACT_PIPELINE_SCHEMA_VERSION
    descriptor: ArtifactDescriptor
    model: ProjectionArtifact
    ledger: ProjectionArtifact
    ui_diagnostic: ProjectionArtifact
    lineage_artifact_refs: tuple[ArtifactRef, ...] = Field(min_length=4, max_length=8)
    call_result_atomic: Literal[True] = True
    bundle_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_bundle(self, info: ValidationInfo) -> Self:
        surfaces = (self.model, self.ledger, self.ui_diagnostic)
        if tuple(item.surface for item in surfaces) != (
            ProjectionSurface.MODEL,
            ProjectionSurface.LEDGER,
            ProjectionSurface.UI_DIAGNOSTIC,
        ):
            raise ValueError("projection bundle surfaces are incomplete or misordered")
        if any(item.raw_artifact != self.descriptor.artifact for item in surfaces):
            raise ValueError("projection bundle references another canonical artifact")
        if any(
            item.projector_ref != self.descriptor.projector_ref
            or item.projector_revision != self.descriptor.projector_revision
            for item in surfaces
        ):
            raise ValueError("projection bundle projector binding is inconsistent")
        policy_bindings = {
            (item.policy_ref, item.policy_sha256) for item in surfaces
        }
        if len(policy_bindings) != 1:
            raise ValueError("projection bundle policy binding is inconsistent")
        expected_refs = _unique_artifact_refs(
            (self.descriptor.artifact, *(item.artifact for item in surfaces))
        )
        if self.lineage_artifact_refs != expected_refs:
            raise ValueError("projection bundle lineage is incomplete")
        surface_digests = {item.projection_sha256 for item in surfaces}
        if len(surface_digests) != 3:
            raise ValueError("model, ledger, and UI projections must be distinct")
        unsigned = self.model_dump(mode="json", exclude={"bundle_sha256"})
        set_or_check_digest(self, info, "bundle_sha256", canonical_sha256(unsigned),
                            "projection bundle digest does not match")
        return self


class ArtifactStorePort(Protocol):
    def put_artifact(
        self,
        execution_id: str,
        content: bytes,
        *,
        media_type: str,
    ) -> ArtifactRef: ...

    def read_artifact(self, execution_id: str, artifact: ArtifactRef) -> bytes: ...


class DeterministicEnvelopeProjector:
    """Safe generic projector for text, JSON, and binary result envelopes."""

    def project(
        self,
        *,
        descriptor: ArtifactDescriptor,
        canonical_payload: bytes,
        policy: OutputProjectionPolicy,
    ) -> ProjectionDraft:
        return self.project_prepared(
            descriptor=descriptor,
            prepared=prepare_artifact_payload(canonical_payload, encoding=descriptor.encoding),
            policy=policy,
        )

    def project_prepared(
        self, *, descriptor: ArtifactDescriptor,
        prepared: _PreparedArtifactPayload, policy: OutputProjectionPolicy,
    ) -> ProjectionDraft:
        common: dict[str, JsonValue] = {
            "artifact_ref": descriptor.artifact.artifact_ref,
            "content_sha256": descriptor.artifact.sha256,
            "media_type": descriptor.artifact.media_type,
            "size_bytes": descriptor.artifact.size_bytes,
            "terminal_state": descriptor.terminal_state.value,
            "call_ref": descriptor.call_ref,
            "attempt_ref": descriptor.attempt_ref,
            "result_ref": descriptor.result_ref,
            "provenance_ref": descriptor.provenance.provenance_ref,
        }
        content_summary = _content_summary(
            prepared.encoded,
            encoding=descriptor.encoding,
            head_characters=policy.text_head_characters,
            tail_characters=policy.text_tail_characters,
            prepared=prepared,
        )
        return ProjectionDraft(
            model={
                "surface": ProjectionSurface.MODEL.value,
                "result": common,
                "content_summary": content_summary,
                "canonical_content_available_by_ref": True,
            },
            ledger={
                "surface": ProjectionSurface.LEDGER.value,
                "result": common,
                "descriptor_sha256": descriptor.descriptor_sha256,
                "receipt_ref": descriptor.receipt_ref,
            },
            ui_diagnostic={
                "surface": ProjectionSurface.UI_DIAGNOSTIC.value,
                "status": descriptor.terminal_state.value,
                "artifact_ref": descriptor.artifact.artifact_ref,
                "content_sha256": descriptor.artifact.sha256,
                "size_bytes": descriptor.artifact.size_bytes,
                "preview": content_summary,
            },
        )


class ArtifactIngressService:
    """Persists and verifies canonical bytes before creating any projection."""

    def __init__(
        self,
        *,
        artifact_store: ArtifactStorePort,
        projector_registry: OutputProjectorRegistry,
        fault_injector: Callable[[str], None] | None = None,
    ) -> None:
        self._artifact_store = artifact_store
        self._projector_registry = projector_registry
        self._fault_injector = fault_injector

    def ingest(
        self,
        ingress: ArtifactIngress,
        payload: bytes | str | JsonValue,
    ) -> ArtifactDescriptor:
        prepared = prepare_artifact_payload(payload, encoding=ingress.encoding)
        canonical, digest = prepared.encoded, prepared.digest
        if len(canonical) != ingress.size_bytes or digest != ingress.content_sha256:
            raise ArtifactIntegrityError(
                "canonical payload size/digest does not match ArtifactIngress"
            )
        artifact = self._artifact_store.put_artifact(
            ingress.execution_id,
            canonical,
            media_type=ingress.media_type,
        )
        persisted = self._artifact_store.read_artifact(ingress.execution_id, artifact)
        if (
            persisted != canonical
            or artifact.sha256 != digest
            or artifact.size_bytes != len(canonical)
            or artifact.media_type != ingress.media_type
            or artifact.artifact_ref != f"artifact:{digest}"
        ):
            raise ArtifactIntegrityError("artifact store did not preserve canonical bytes")
        provenance = _build_provenance(ingress)
        descriptor = create_with_digests(ArtifactDescriptor, digest_fields=("descriptor_sha256",),
            execution_id=ingress.execution_id,
            owner=ingress.owner,
            source_kind=ingress.source_kind,
            generation=ingress.generation,
            created_sequence=ingress.created_sequence,
            call_ref=ingress.call_ref,
            attempt_ref=ingress.attempt_ref,
            result_ref=ingress.result_ref,
            terminal_state=ingress.terminal_state,
            route_fingerprint_sha256=ingress.route_fingerprint_sha256,
            tool_descriptor_ref=ingress.tool_descriptor_ref,
            child_assignment_id=ingress.child_assignment_id,
            child_result_record_id=ingress.child_result_record_id,
            source_uri=ingress.source_uri,
            encoding=ingress.encoding,
            artifact=artifact,
            receipt_ref=ingress.receipt_ref,
            provenance=provenance,
            projector_ref=ingress.projector_ref,
            projector_revision=ingress.projector_revision,
        )
        self._inject_fault("artifact_committed")
        return descriptor

    def project(self, descriptor: ArtifactDescriptor) -> ProjectedArtifactBundle:
        canonical = self._artifact_store.read_artifact(descriptor.execution_id, descriptor.artifact)
        return self._project_prepared(
            descriptor, prepare_artifact_payload(canonical, encoding=descriptor.encoding),
        )

    def _project_prepared(
        self, descriptor: ArtifactDescriptor, prepared: _PreparedArtifactPayload,
    ) -> ProjectedArtifactBundle:
        registration = self._projector_registry.resolve(descriptor)
        project_prepared = (
            getattr(registration.projector, "project_prepared", None)
            if "project_prepared" in type(registration.projector).__dict__ else None
        )
        if callable(project_prepared):
            draft = project_prepared(descriptor=descriptor, prepared=prepared, policy=registration.policy)
        else:
            draft = registration.projector.project(
                descriptor=descriptor, canonical_payload=prepared.encoded, policy=registration.policy,
            )
        model_payload = draft.model
        ledger_payload, _ = _bound_projection(
            draft.ledger,
            max_bytes=registration.policy.ledger_max_bytes,
            secondary_bytes=registration.policy.ledger_max_bytes,
            surface=ProjectionSurface.LEDGER,
        )
        ui_payload, _ = _bound_projection(
            draft.ui_diagnostic,
            max_bytes=registration.policy.ui_max_bytes,
            secondary_bytes=registration.policy.ui_max_bytes,
            surface=ProjectionSurface.UI_DIAGNOSTIC,
        )
        projections = (
            self._persist_projection(
                descriptor,
                registration,
                ProjectionSurface.MODEL,
                model_payload,
                secondary=False,
            ),
            self._persist_projection(
                descriptor,
                registration,
                ProjectionSurface.LEDGER,
                ledger_payload,
                secondary=False,
            ),
            self._persist_projection(
                descriptor,
                registration,
                ProjectionSurface.UI_DIAGNOSTIC,
                ui_payload,
                secondary=False,
            ),
        )
        self._inject_fault("projections_committed")
        lineage = _unique_artifact_refs(
            (descriptor.artifact, *(item.artifact for item in projections))
        )
        bundle = create_with_digests(ProjectedArtifactBundle, digest_fields=("bundle_sha256",),
            descriptor=descriptor,
            model=projections[0],
            ledger=projections[1],
            ui_diagnostic=projections[2],
            lineage_artifact_refs=lineage,
            call_result_atomic=True,
        )
        self._inject_fault("lineage_ready")
        return bundle

    def ingest_and_project(
        self,
        ingress: ArtifactIngress,
        payload: bytes | str | JsonValue,
    ) -> ProjectedArtifactBundle:
        prepared = prepare_artifact_payload(payload, encoding=ingress.encoding)
        return self._project_prepared(self.ingest(ingress, prepared), prepared)

    def _persist_projection(
        self,
        descriptor: ArtifactDescriptor,
        registration: _ProjectorRegistration,
        surface: ProjectionSurface,
        payload: dict[str, JsonValue] | _PreparedProjectionPayload,
        *,
        secondary: bool,
    ) -> ProjectionArtifact:
        prepared = payload if type(payload) is _PreparedProjectionPayload else _PreparedProjectionPayload(payload)
        plain_payload = prepared.payload
        encoded = prepared.encoded
        if surface is ProjectionSurface.MODEL:
            _validate_registered_model_payload(
                projector_ref=registration.projector_ref,
                projector_revision=registration.projector_revision,
                payload=plain_payload,
                secondary=secondary,
            )
            if secondary:
                primary_size = plain_payload.get("primary_projection_size_bytes")
                if (
                    len(encoded)
                    > min(
                        registration.policy.model_max_bytes,
                        registration.policy.secondary_model_max_bytes,
                    )
                    or (
                        primary_size is not None
                        and primary_size <= registration.policy.model_max_bytes
                    )
                ):
                    raise ArtifactPolicyError(
                        "secondary model projection violates its size limits"
                    )
        artifact = self._artifact_store.put_artifact(
            descriptor.execution_id,
            encoded,
            media_type=OUTPUT_PROJECTION_MEDIA_TYPE,
        )
        if (
            artifact.artifact_ref != f"artifact:{artifact.sha256}"
            or artifact.sha256 != prepared.digest
            or artifact.size_bytes != len(encoded)
            or artifact.media_type != OUTPUT_PROJECTION_MEDIA_TYPE
        ):
            raise ArtifactIntegrityError("projection artifact verification failed")
        if artifact == descriptor.artifact:
            raise ArtifactIntegrityError("projection artifact aliases canonical content")
        values = dict(
            surface=surface,
            artifact=artifact,
            raw_artifact=descriptor.artifact,
            projector_ref=registration.projector_ref,
            projector_revision=registration.projector_revision,
            policy_ref=registration.policy.policy_ref,
            policy_sha256=registration.policy.policy_sha256,
            projection_sha256=artifact.sha256,
            projection_size_bytes=artifact.size_bytes,
            secondary_projection=secondary,
            payload=plain_payload,
        )
        target = ProjectionArtifact.__new__(ProjectionArtifact)
        return ProjectionArtifact.__pydantic_validator__.validate_python(
            values, self_instance=target,
            context=_ProjectionAcceptance(target, prepared),
        )

    def _inject_fault(self, stage: str) -> None:
        if self._fault_injector is not None:
            self._fault_injector(stage)


def canonicalize_artifact_payload(
    payload: bytes | str | JsonValue,
    *,
    encoding: ArtifactEncoding,
) -> bytes:
    if encoding is ArtifactEncoding.BINARY:
        if not isinstance(payload, bytes):
            raise TypeError("binary artifact payload must be bytes")
        return bytes(payload)
    if encoding is ArtifactEncoding.UTF8:
        if isinstance(payload, str):
            return payload.encode("utf-8")
        if not isinstance(payload, bytes):
            raise TypeError("UTF-8 artifact payload must be bytes or text")
        payload.decode("utf-8", errors="strict")
        return bytes(payload)
    if isinstance(payload, bytes):
        try:
            parsed: JsonValue = json.loads(payload.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            raise ValueError("canonical JSON artifact is not valid UTF-8 JSON") from exc
        return canonical_json_bytes(parsed)
    if isinstance(payload, str):
        try:
            parsed = json.loads(payload)
        except json.JSONDecodeError as exc:
            raise ValueError("canonical JSON artifact is not valid JSON") from exc
        return canonical_json_bytes(parsed)
    return canonical_json_bytes(payload)


def artifact_payload_facts(
    payload: bytes | str | JsonValue,
    *,
    encoding: ArtifactEncoding,
) -> tuple[int, str]:
    canonical = canonicalize_artifact_payload(payload, encoding=encoding)
    return len(canonical), hashlib.sha256(canonical).hexdigest()


def _build_provenance(ingress: ArtifactIngress) -> ProvenanceRef:
    return ProvenanceRef(
        provenance_ref=ingress.provenance_ref,
        source_kind=_PROVENANCE_SOURCE_KIND[ingress.source_kind],
        source_ref=_provenance_source_ref(
            execution_id=ingress.execution_id,
            source_kind=ingress.source_kind,
            call_ref=ingress.call_ref,
            attempt_ref=ingress.attempt_ref,
            result_ref=ingress.result_ref,
            source_uri=ingress.source_uri,
        ),
        content_sha256=ingress.content_sha256,
        acquired_at_unix_ms=ingress.acquired_at_unix_ms,
    )


def _provenance_source_ref(
    *,
    execution_id: str,
    source_kind: ArtifactSourceKind,
    call_ref: str,
    attempt_ref: str,
    result_ref: str,
    source_uri: SourceUriEvidence | None,
) -> str:
    if source_uri is not None:
        return f"uri-sha256:{source_uri.source_uri_sha256}"
    source_basis = canonical_sha256(
        {
            "execution_id": execution_id,
            "source_kind": source_kind.value,
            "call_ref": call_ref,
            "attempt_ref": attempt_ref,
            "result_ref": result_ref,
        }
    )
    return f"source-sha256:{source_basis}"


def _validate_artifact_shape(
    *,
    source_kind: ArtifactSourceKind,
    terminal_state: ArtifactTerminalState,
    route_fingerprint_sha256: str | None,
    tool_descriptor_ref: str | None,
    child_assignment_id: str | None,
    child_result_record_id: str | None,
    receipt_ref: str | None,
    encoding: ArtifactEncoding,
    media_type: str,
) -> None:
    if terminal_state is ArtifactTerminalState.OUTCOME_UNKNOWN and receipt_ref is None:
        raise ValueError("outcome_unknown artifact requires a responsibility receipt")
    if source_kind is ArtifactSourceKind.CHILD_RESULT:
        if child_assignment_id is None or child_result_record_id is None:
            raise ValueError("child result artifact requires assignment/result identity")
    elif child_assignment_id is not None or child_result_record_id is not None:
        raise ValueError("non-child artifact cannot carry child identity")
    if source_kind in {
        ArtifactSourceKind.TOOL_RESULT,
        ArtifactSourceKind.WEB_RESULT,
    } and tool_descriptor_ref is None:
        raise ValueError("tool/web artifact requires a tool descriptor")
    if (
        source_kind is ArtifactSourceKind.PROVIDER_RESULT
        and route_fingerprint_sha256 is None
    ):
        raise ValueError("provider result artifact requires a route fingerprint")
    if encoding is ArtifactEncoding.BINARY and media_type.endswith("json"):
        raise ValueError("JSON media cannot be declared as binary encoding")
    if encoding is ArtifactEncoding.CANONICAL_JSON and not (
        media_type.endswith("json") or "+json" in media_type
    ):
        raise ValueError("canonical JSON encoding requires a JSON media type")


def _content_summary(
    content: bytes,
    *,
    encoding: ArtifactEncoding,
    head_characters: int,
    tail_characters: int,
    prepared: _PreparedArtifactPayload | None = None,
) -> dict[str, JsonValue]:
    if encoding is ArtifactEncoding.BINARY:
        return {
            "kind": "binary",
            "byte_count": len(content),
            "content_inlined": False,
        }
    if encoding is ArtifactEncoding.CANONICAL_JSON:
        parsed = json.loads(content) if prepared is None else prepared.payload
        if isinstance(parsed, WorkbenchV2Contract):
            parsed = parsed.model_dump(mode="json")
        safe_json = _model_safe_json_value(parsed)
        return {
            "kind": "json",
            "content": safe_json,
            "content_inlined": True,
        }
    text = sanitize_projection_text(content.decode("utf-8"))
    return {
        "kind": "text",
        "content": text,
        "content_inlined": True,
    }


def sanitize_projection_text(value: str) -> str:
    sanitized = _AUTHORIZATION_VALUE.sub("[redacted-authorization]", value)
    sanitized = _KEY_VALUE.sub(lambda match: f"{match.group(1)}=[redacted]", sanitized)
    sanitized = _WINDOWS_PATH.sub("[redacted-path]", sanitized)
    sanitized = _UNC_PATH.sub("[redacted-path]", sanitized)
    sanitized = _POSIX_LOCAL_PATH.sub("[redacted-path]", sanitized)
    sanitized = _FILE_URI.sub("[redacted-file-uri]", sanitized)
    return sanitized


def _model_safe_json_value(value: JsonValue) -> JsonValue:
    if isinstance(value, Mapping):
        projected: dict[str, JsonValue] = {}
        redacted_fields = 0
        for key in sorted(value, key=str):
            if _SENSITIVE_KEY.search(str(key)):
                redacted_fields += 1
                continue
            projected[str(key)] = _model_safe_json_value(value[key])
        if redacted_fields:
            projected["[redacted-fields]"] = redacted_fields
        return projected
    if isinstance(value, Sequence) and not isinstance(value, (str, bytes, bytearray)):
        return [_model_safe_json_value(item) for item in value]
    if isinstance(value, str):
        return sanitize_projection_text(value)
    return value


def _normalized_model_key(key: object) -> str:
    text = re.sub(r"(?<=[a-z0-9])(?=[A-Z])", "_", str(key))
    return re.sub(r"[^a-z0-9]+", "_", text.casefold()).strip("_")


def _resolve_local_schema_pointer(schema: Mapping[str, object], ref: object) -> None:
    if not isinstance(ref, str) or (ref != "#" and not ref.startswith("#/")):
        raise ValueError("model projection JSON Schema ref must be local")
    if ref == "#":
        return
    if "%" in ref:
        raise ValueError(
            "model projection JSON Schema ref must use a plain JSON Pointer"
        )

    target: object = schema
    for encoded_token in ref[2:].split("/"):
        if re.search(r"~(?:[^01]|$)", encoded_token):
            raise ValueError("model projection JSON Schema ref has an invalid escape")
        token = encoded_token.replace("~1", "/").replace("~0", "~")
        if isinstance(target, Mapping) and token in target:
            target = target[token]
            continue
        if isinstance(target, Sequence) and not isinstance(
            target, (str, bytes, bytearray)
        ):
            try:
                index = int(token)
            except ValueError as exc:
                raise ValueError(
                    "model projection JSON Schema ref is unresolved"
                ) from exc
            if str(index) == token and 0 <= index < len(target):
                target = target[index]
                continue
        raise ValueError("model projection JSON Schema ref is unresolved")
    if not isinstance(target, (Mapping, bool)):
        raise ValueError(
            "model projection JSON Schema ref does not resolve to a schema"
        )


def _validate_model_projection_string(item: str) -> None:
    _validate_model_projection_business_text(item)
    if (
        _WINDOWS_PATH.search(item)
        or _UNC_PATH.search(item)
        or _POSIX_LOCAL_PATH.search(item)
        or _FILE_URI.search(item)
    ):
        raise ValueError("model projection contains a local filesystem path")


def _validate_model_projection_business_text(item: str) -> None:
    has_unredacted_assignment = any(
        match.group("sensitive_value") != "[redacted]"
        for match in _KEY_VALUE.finditer(item)
    )
    if _AUTHORIZATION_VALUE.search(item) or has_unredacted_assignment:
        raise ValueError("model projection contains a secret")


def validate_model_projection_business_text(value: object) -> None:
    """Validate trusted business prose without interpreting prose as a file command."""

    if not isinstance(value, str):
        raise ValueError("model projection business text must be a string")
    _validate_model_projection_business_text(value)


def validate_model_projection_business_payload(value: object) -> None:
    """Validate provider-authored JSON while leaving path authority to tool ingress."""

    def visit(item: object) -> None:
        if isinstance(item, Mapping):
            for key, nested in item.items():
                normalized = _normalized_model_key(key)
                if normalized in _FORBIDDEN_MODEL_KEYS or normalized.endswith(
                    _FORBIDDEN_MODEL_KEY_SUFFIXES
                ):
                    raise ValueError(
                        f"model projection contains forbidden metadata: {key}"
                    )
                visit(nested)
            return
        if isinstance(item, str):
            _validate_model_projection_business_text(item)
            return
        if isinstance(item, Sequence) and not isinstance(
            item, (str, bytes, bytearray)
        ):
            for nested in item:
                visit(nested)

    visit(value)


def _visit_model_projection_payload(
    value: object,
    *,
    schema_root: Mapping[str, object] | None = None,
    trusted_schema_ids: frozenset[int] = frozenset(),
) -> None:
    def visit(item: object) -> None:
        if schema_root is None and id(item) in trusted_schema_ids:
            return
        if isinstance(item, Mapping):
            for key, nested in item.items():
                normalized = _normalized_model_key(key)
                if (
                    schema_root is not None
                    and key in {"$defs", "definitions"}
                    and isinstance(nested, Mapping)
                ):
                    for definition_name, definition in nested.items():
                        _validate_model_projection_string(str(definition_name))
                        visit(definition)
                    continue
                if normalized in _FORBIDDEN_MODEL_KEYS or normalized.endswith(
                    _FORBIDDEN_MODEL_KEY_SUFFIXES
                ):
                    raise ValueError(
                        f"model projection contains forbidden metadata: {key}"
                    )
                if schema_root is not None and key in {
                    "$ref",
                    "$dynamicRef",
                    "$recursiveRef",
                }:
                    _resolve_local_schema_pointer(schema_root, nested)
                    continue
                visit(nested)
            return
        if isinstance(item, str):
            _validate_model_projection_string(item)
            return
        if isinstance(item, Sequence) and not isinstance(
            item, (str, bytes, bytearray)
        ):
            for nested in item:
                visit(nested)

    visit(value)


def validate_model_projection_json_schema(value: object) -> None:
    """Safety-check one registered schema without mistaking local refs for paths."""

    if not isinstance(value, Mapping):
        raise ValueError("model projection input_schema must be an object")
    schema = dict(value)
    _visit_model_projection_payload(schema, schema_root=schema)


@timed("projection.validate-payload")
def validate_model_projection_payload(
    value: object,
    *,
    registered_json_schemas: Sequence[Mapping[str, object]] = (),
) -> None:
    """Fail closed on caller/projector metadata that cannot enter provider input."""

    for schema in registered_json_schemas:
        validate_model_projection_json_schema(schema)
    _visit_model_projection_payload(
        value,
        trusted_schema_ids=frozenset(id(schema) for schema in registered_json_schemas),
    )


def _validate_registered_model_payload(
    *,
    projector_ref: str,
    projector_revision: int,
    payload: object,
    secondary: bool,
) -> None:
    """Apply one built-in projector semantic check at live or cold boundaries."""

    if secondary:
        _validate_deterministic_secondary_payload(payload)
        return
    if (
        projector_ref == "workbench.provider-work-product.v1"
        and projector_revision == 1
    ):
        from .provider_work_products import validate_provider_work_product_projection

        validate_provider_work_product_projection(payload)
        return
    validate_model_projection_payload(payload)


def _validate_deterministic_secondary_payload(payload: object) -> None:
    full_keys = {
        "surface",
        "projection_kind",
        "primary_projection_sha256",
        "primary_projection_size_bytes",
        "top_level_fields",
        "truncated",
    }
    compact_keys = {
        "surface",
        "projection_kind",
        "primary_projection_sha256",
        "truncated",
    }
    if not isinstance(payload, Mapping):
        raise ValueError("secondary model projection shape is invalid")
    keys = set(payload)
    if keys != full_keys and keys != compact_keys:
        raise ValueError("secondary model projection shape is invalid")
    digest = payload["primary_projection_sha256"]
    if (
        payload["surface"] != ProjectionSurface.MODEL.value
        or payload["projection_kind"] != "deterministic_secondary"
        or payload["truncated"] is not True
        or not isinstance(digest, str)
        or re.fullmatch(_SHA256_PATTERN, digest) is None
    ):
        raise ValueError("secondary model projection metadata is invalid")
    if keys == full_keys:
        size = payload["primary_projection_size_bytes"]
        fields = payload["top_level_fields"]
        if (
            not isinstance(size, int)
            or isinstance(size, bool)
            or size <= len(canonical_json_bytes(payload))
            or not isinstance(fields, Sequence)
            or isinstance(fields, (str, bytes, bytearray))
            or len(fields) > 32
            or not all(isinstance(item, str) for item in fields)
            or list(fields) != sorted(set(fields))
        ):
            raise ValueError("secondary model projection metadata is invalid")
    validate_model_projection_payload(payload)


def _non_full_excerpt(value: str, limit: int, *, from_tail: bool) -> str:
    if limit <= 0 or not value:
        return ""
    if len(value) <= limit:
        if len(value) <= 4:
            return "[content omitted]"
        retained = max(1, len(value) - 1)
        return ("..." + value[-retained:]) if from_tail else (value[:retained] + "...")
    if from_tail:
        return "..." + value[-limit:]
    return value[:limit] + "..."


def _bound_projection(
    payload: Mapping[str, JsonValue],
    *,
    max_bytes: int,
    secondary_bytes: int,
    surface: ProjectionSurface,
) -> tuple[_PreparedProjectionPayload, bool]:
    prepared = _PreparedProjectionPayload(payload)
    plain, encoded = prepared.payload, prepared.encoded
    if len(encoded) <= max_bytes:
        return prepared, False
    bounded: dict[str, JsonValue] = {
        "surface": surface.value,
        "projection_kind": "deterministic_secondary",
        "primary_projection_sha256": hashlib.sha256(encoded).hexdigest(),
        "primary_projection_size_bytes": len(encoded),
        "top_level_fields": sorted(str(key) for key in plain)[:32],
        "truncated": True,
    }
    prepared = _PreparedProjectionPayload(bounded)
    bounded_encoded = prepared.encoded
    effective_limit = min(max_bytes, secondary_bytes)
    if len(bounded_encoded) > effective_limit:
        bounded = {
            "surface": surface.value,
            "projection_kind": "deterministic_secondary",
            "primary_projection_sha256": hashlib.sha256(encoded).hexdigest(),
            "truncated": True,
        }
        prepared = _PreparedProjectionPayload(bounded)
        bounded_encoded = prepared.encoded
    if len(bounded_encoded) > effective_limit:
        raise ProjectionTooLargeError(
            f"{surface.value} projection metadata exceeds its hard byte limit"
        )
    return prepared, True


def _unique_artifact_refs(items: Sequence[ArtifactRef]) -> tuple[ArtifactRef, ...]:
    result: list[ArtifactRef] = []
    seen: set[tuple[str, str]] = set()
    for item in items:
        key = (item.artifact_ref, item.sha256)
        if key in seen:
            continue
        seen.add(key)
        result.append(item)
    return tuple(result)


__all__ = [
    "sanitize_projection_text",
    "ARTIFACT_PIPELINE_SCHEMA_VERSION",
    "ArtifactDescriptor",
    "ArtifactEncoding",
    "ArtifactIngress",
    "ArtifactIngressService",
    "ArtifactIntegrityError",
    "ArtifactPipelineError",
    "ArtifactPolicyError",
    "ArtifactSourceKind",
    "ArtifactStorePort",
    "ArtifactTerminalState",
    "DeterministicEnvelopeProjector",
    "OutputProjectionPolicy",
    "OUTPUT_PROJECTION_MEDIA_TYPE",
    "OutputProjector",
    "OutputProjectorRegistry",
    "ProjectedArtifactBundle",
    "ProjectionArtifact",
    "ProjectionDraft",
    "ProjectionSurface",
    "ProjectionTooLargeError",
    "ProjectorNotRegisteredError",
    "SourceUriEvidence",
    "SourceUriRedactionPolicy",
    "artifact_payload_facts",
    "canonicalize_artifact_payload",
    "prepare_artifact_payload",
    "redact_source_uri",
    "validate_model_projection_business_payload",
    "validate_model_projection_business_text",
    "validate_model_projection_json_schema",
    "validate_model_projection_payload",
]
