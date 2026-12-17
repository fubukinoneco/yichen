from __future__ import annotations

import hashlib
import hmac
import json
import os
import re
import secrets
import threading
import time
import weakref
from collections.abc import Callable, Hashable, Mapping, Sequence
from dataclasses import dataclass
from enum import StrEnum
from pathlib import Path
from typing import Any, Literal, Protocol, Self

from pydantic import Field, JsonValue, ValidationError, model_validator
from core.web_search.research_policy import PAGE_SIZE, SEARCH_FETCH_LIMIT, SEARCH_STRATEGY_GUIDANCE, SearchPageNotice, SearchPages

from ..generated_digests import create_with_digests

from ...contracts import WebSearchRequest
from ...search import (
    WEB_SEARCH_QUERY_CLUSTER_LIMIT,
    WebSearchDeclarationError,
    WebSearchError,
    WebSearchResearchIntent,
    WebSearchService,
    _claim_v2_web_search_service,
    _invoke_v2_web_search_service,
    _release_v2_web_search_service,
    _v2_web_search_service_owner_is_releasable,
    build_research_search_snapshot,
    validate_research_search_declaration,
)
from ...web_open import (
    ManagedProcessWebSupervisor,
    WebOpenRequest,
    WebOpenService,
    _claim_v2_web_open_service,
    _invoke_v2_web_open_service,
    _release_v2_web_open_service,
    _v2_web_open_service_owner_is_releasable,
)
from ...web_policy import (
    WebFailureStage,
    WebOpenLimits,
    WebOpenDisposition,
    WebPolicyError,
    WebWorkerOutcomeUnknownError,
    normalize_public_url,
)
from ..artifacts import (
    ArtifactEncoding,
    ArtifactDescriptor,
    ArtifactIngressService,
    ArtifactSourceKind,
    OutputProjectionPolicy,
    OutputProjectorRegistry,
    ProjectionDraft,
    ProjectionSurface,
)
from ..budget import BudgetLimitVector, ToolAttemptReservationProfile
from ..contracts import (
    ErrorEnvelope,
    ToolAttemptState,
    ToolExecutionDisposition,
    WorkbenchV2Contract,
    canonical_json_bytes,
    canonical_sha256,
)
from ..credential_store import CredentialNotConfigured, CredentialStore
from ..control_settings import ControlSettingsService
from ..measurements import (
    BudgetMeasurement,
    MeasuredBudgetVector,
    MeasurementProvenance,
    MeasurementSourceKind,
)
from ..store import (
    IdempotencyConflictError,
    LedgerConflictError,
    LedgerEvent,
    TaskExecutionStore,
)
from ..store.store import _B03SealedSecretPort, _B03SealedSecretRef
from .descriptors import (
    ToolAvailabilityState,
    ToolCancellationSemantics,
    ToolEffectClass,
    ToolHealthSnapshot,
    ToolIdempotencySemantics,
    ToolOriginDescriptor,
    ToolSecurityDescriptor,
    ToolSourceKind,
    UnifiedToolDescriptor,
    canonical_tool_sha256,
)
from .execution_gateway import (
    B04ToolEffectStartVerifier,
    B03DurableToolAttemptLedger,
    B06ToolBudgetAuthority,
    GatewayAttemptPhase,
    ToolBackendOutcome,
    ToolBackendRequest,
    ToolCallResultPair,
    ToolGatewayDormantError,
    UnifiedToolExecutionGateway,
)
from .execution_context import ToolBackendExecutionContext, ToolExecutionControl
from .execution_context import ToolExecutionCancelled
from .registry import UnifiedToolRegistry
from .result_projection import ToolResultProjector, tool_result_reservation_bytes


WEB_SEARCH_DESCRIPTOR_REF = "workbench.common.web.search.v1"
WEB_OPEN_DESCRIPTOR_REF = "workbench.common.web.open.v1"
WEB_SEARCH_PROJECTOR_REF = "workbench.web-search-projector.v1"
WEB_OPEN_PROJECTOR_REF = "workbench.web-open-projector.v1"
WEB_PROJECTOR_REVISION = 1
WEB_INITIAL_DISCLOSURE_TAG = "web.research.initial"
WEB_KERNEL_MANAGED_ASSET_REF = "web-kernel:workbench.web.execution.v1"


class WebToolAttemptConflictError(ValueError):
    """The durable Attempt identity was reused for different request bytes."""


WEB_ATTEMPT_SNAPSHOT_EVENT = "b12.web_attempt.snapshot"
_WEB_MEASUREMENT_METHOD_V2 = "managed-web-subcall-stream.v2"
_WEB_MEASUREMENT_METHOD_V3 = "managed-web-subcall-stream.v3"
_WEB_MEASUREMENT_METHOD_V4 = "managed-web-subcall-stream.v4"
_WEB_MAX_LOGICAL_OUTCOME_METADATA_BYTES = 16 * 1024
_WEB_OUTCOME_MEASUREMENT_FIELDS = frozenset({
    "cumulative_usage",
    "measurement_provenance",
    "outcome_sha256",
    "result_ref",
    "receipt_ref",
    "measurement_responsibility_receipt_ref",
})


class WebToolAttemptPhase(StrEnum):
    CLAIMED = "claimed"
    OUTCOME_UNKNOWN = "outcome_unknown"
    COMMITTED = "committed"


class WebPhysicalSubcallKind(StrEnum):
    SEARCH_PROVIDER = "search_provider"
    SEARCH_PAGE_GET = "search_page_get"
    DNS_RESOLUTION = "dns_resolution"
    ROBOTS_POLICY = "robots_policy"
    PAGE_GET = "page_get"


class WebPhysicalSubcallState(StrEnum):
    ACTIVE = "active"
    COMPLETED = "completed"
    OUTCOME_UNKNOWN = "outcome_unknown"


class WebAttemptTransitionKind(StrEnum):
    INITIAL_CLAIMED = "initial_claimed"
    SUBCALL_STARTED = "subcall_started"
    SUBCALL_COMPLETED = "subcall_completed"
    CLAIM_RECOVERED = "claim_recovered"
    RETRY_CLAIMED = "retry_claimed"
    OUTCOME_COMMITTED = "outcome_committed"


class WebExecutionClaim(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    claim_generation: int = Field(ge=1, le=64)
    claim_ref: str = Field(min_length=1, max_length=192)
    owner_epoch: str = Field(min_length=1, max_length=192)
    lease_ref: str = Field(min_length=1, max_length=192)
    issued_at_unix_ms: int = Field(ge=0)
    lease_expires_at_unix_ms: int = Field(ge=1)
    backend_ref: str = Field(min_length=1, max_length=192)
    claim_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_claim(self) -> Self:
        if self.lease_expires_at_unix_ms <= self.issued_at_unix_ms:
            raise ValueError("web execution claim lease is not positive")
        unsigned = self.model_dump(mode="json", exclude={"claim_sha256"})
        if canonical_tool_sha256(unsigned) != self.claim_sha256:
            raise ValueError("web execution claim digest does not match")
        return self

    @classmethod
    def create(cls, **values: Any) -> Self:
        payload = {"schema_version": "1.0", **values}
        payload["claim_sha256"] = canonical_tool_sha256(payload)
        return cls.model_validate(payload)


class WebPhysicalSubcallReceipt(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    ordinal: int = Field(ge=1, le=4096)
    subcall_ref: str = Field(min_length=1, max_length=192)
    kind: WebPhysicalSubcallKind
    state: WebPhysicalSubcallState
    claim_generation: int = Field(ge=1, le=64)
    claim_ref: str = Field(min_length=1, max_length=192)
    owner_epoch: str = Field(min_length=1, max_length=192)
    target_identity_ref: str = Field(min_length=1, max_length=192)
    started_at_unix_ms: int = Field(ge=0)
    completed_at_unix_ms: int | None = Field(default=None, ge=0)
    wall_time_ms: int | None = Field(default=None, ge=0)
    active_time_ms: int | None = Field(default=None, ge=0)
    transfer_payload_bytes: int | None = Field(default=None, ge=0)
    decompressed_bytes: int | None = Field(default=None, ge=0)
    success: bool | None = None
    error_code: str | None = Field(default=None, min_length=1, max_length=192)
    receipt_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_receipt(self) -> Self:
        if self.state is WebPhysicalSubcallState.ACTIVE:
            if any(
                value is not None
                for value in (
                    self.completed_at_unix_ms,
                    self.wall_time_ms,
                    self.active_time_ms,
                    self.transfer_payload_bytes,
                    self.decompressed_bytes,
                    self.success,
                    self.error_code,
                )
            ):
                raise ValueError("active web subcall has terminal measurement")
        elif self.state is WebPhysicalSubcallState.COMPLETED:
            if (
                self.completed_at_unix_ms is None
                or self.wall_time_ms is None
                or self.active_time_ms is None
                or self.success is None
                or (self.success and self.error_code is not None)
                or (not self.success and self.error_code is None)
            ):
                raise ValueError("completed web subcall receipt is incomplete")
            if self.kind is WebPhysicalSubcallKind.SEARCH_PROVIDER and (
                self.transfer_payload_bytes is not None
                or self.decompressed_bytes is not None
            ):
                raise ValueError("search receipt cannot claim page byte measurement")
        elif any(
            value is not None
            for value in (
                self.completed_at_unix_ms,
                self.wall_time_ms,
                self.active_time_ms,
                self.transfer_payload_bytes,
                self.decompressed_bytes,
                self.success,
                self.error_code,
            )
        ):
            raise ValueError("unknown web subcall cannot claim measurements")
        unsigned = self.model_dump(mode="json", exclude={"receipt_sha256"})
        if canonical_tool_sha256(unsigned) != self.receipt_sha256:
            raise ValueError("web physical subcall receipt digest does not match")
        return self

    @classmethod
    def create(cls, **values: Any) -> Self:
        payload = {"schema_version": "1.0", **values}
        payload["receipt_sha256"] = canonical_tool_sha256(payload)
        return cls.model_validate(payload)


class WebClaimRecoveryEvidence(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    evidence_kind: Literal["lease_expired", "startup_owner_invalidated"]
    claim_ref: str = Field(min_length=1, max_length=192)
    owner_epoch: str = Field(min_length=1, max_length=192)
    lease_ref: str = Field(min_length=1, max_length=192)
    lease_expires_at_unix_ms: int = Field(ge=1)
    observed_at_unix_ms: int = Field(ge=0)
    evidence_ref: str = Field(min_length=1, max_length=192)
    evidence_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_evidence(self) -> Self:
        if (
            self.evidence_kind == "lease_expired"
            and self.observed_at_unix_ms < self.lease_expires_at_unix_ms
        ):
            raise ValueError("web claim lease has not expired")
        unsigned = self.model_dump(mode="json", exclude={"evidence_sha256"})
        if canonical_tool_sha256(unsigned) != self.evidence_sha256:
            raise ValueError("web claim recovery evidence digest does not match")
        return self

    @classmethod
    def create(cls, **values: Any) -> Self:
        payload = {"schema_version": "1.0", **values}
        payload["evidence_sha256"] = canonical_tool_sha256(payload)
        return cls.model_validate(payload)


class WebCumulativeMeasurementReceipt(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    attempt_ref: str = Field(min_length=1, max_length=192)
    claim_generation: int = Field(ge=1, le=64)
    physical_subcall_refs: tuple[str, ...] = Field(max_length=4096)
    physical_subcall_receipt_sha256s: tuple[str, ...] = Field(max_length=4096)
    physical_subcall_set_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    cumulative_usage: MeasuredBudgetVector
    transfer_payload_bytes: BudgetMeasurement
    decompressed_bytes: BudgetMeasurement
    measured_at_unix_ms: int = Field(ge=0)
    receipt_ref: str = Field(min_length=1, max_length=192)
    receipt_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_measurement(self) -> Self:
        if (
            len(self.physical_subcall_refs)
            != len(self.physical_subcall_receipt_sha256s)
            or len(set(self.physical_subcall_refs))
            != len(self.physical_subcall_refs)
            or canonical_tool_sha256(
                list(
                    zip(
                        self.physical_subcall_refs,
                        self.physical_subcall_receipt_sha256s,
                        strict=True,
                    )
                )
            )
            != self.physical_subcall_set_sha256
        ):
            raise ValueError("web cumulative subcall set is invalid")
        unsigned = self.model_dump(mode="json", exclude={"receipt_sha256"})
        if canonical_tool_sha256(unsigned) != self.receipt_sha256:
            raise ValueError("web cumulative measurement digest does not match")
        return self

    @classmethod
    def create(cls, **values: Any) -> Self:
        payload = {"schema_version": "1.0", **values}
        payload["receipt_sha256"] = canonical_tool_sha256(payload)
        return cls.model_validate(payload)


class WebBackendExecutionReceipt(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    attempt_ref: str = Field(min_length=1, max_length=192)
    descriptor_ref: str = Field(min_length=1, max_length=192)
    claim_generation: int = Field(ge=1, le=64)
    claim_ref: str = Field(min_length=1, max_length=192)
    owner_epoch: str = Field(min_length=1, max_length=192)
    measurement_receipt_ref: str = Field(min_length=1, max_length=192)
    measurement_receipt_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    outcome_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    completed_at_unix_ms: int = Field(ge=0)
    receipt_ref: str = Field(min_length=1, max_length=192)
    receipt_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_execution(self) -> Self:
        unsigned = self.model_dump(mode="json", exclude={"receipt_sha256"})
        if canonical_tool_sha256(unsigned) != self.receipt_sha256:
            raise ValueError("web backend execution receipt digest does not match")
        return self

    @classmethod
    def create(cls, **values: Any) -> Self:
        payload = {"schema_version": "1.0", **values}
        payload["receipt_sha256"] = canonical_tool_sha256(payload)
        return cls.model_validate(payload)


class WebToolAttemptRecord(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    execution_id: str = Field(min_length=1, max_length=192)
    descriptor_ref: str = Field(min_length=1, max_length=192)
    attempt_ref: str = Field(min_length=1, max_length=192)
    request_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    phase: WebToolAttemptPhase
    claim_generation: int = Field(ge=1, le=64)
    active_claim: WebExecutionClaim | None = None
    physical_subcalls: tuple[WebPhysicalSubcallReceipt, ...] = Field(
        default=(),
        max_length=4096,
    )
    recovery_evidence: tuple[WebClaimRecoveryEvidence, ...] = Field(
        default=(),
        max_length=64,
    )
    cumulative_measurement: WebCumulativeMeasurementReceipt | None = None
    backend_execution_receipt: WebBackendExecutionReceipt | None = None
    outcome: ToolBackendOutcome | None = None
    record_revision: int = Field(ge=1)
    updated_at_unix_ms: int = Field(ge=0)
    record_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_record(self) -> Self:
        if self.phase is WebToolAttemptPhase.CLAIMED:
            if (
                self.active_claim is None
                or self.active_claim.claim_generation != self.claim_generation
                or self.outcome is not None
                or self.cumulative_measurement is not None
                or self.backend_execution_receipt is not None
            ):
                raise ValueError("claimed web Attempt is inconsistent")
        elif self.phase is WebToolAttemptPhase.OUTCOME_UNKNOWN:
            if (
                self.active_claim is not None
                or self.outcome is not None
                or self.cumulative_measurement is not None
                or self.backend_execution_receipt is not None
                or not self.recovery_evidence
                or any(
                    item.state is WebPhysicalSubcallState.ACTIVE
                    for item in self.physical_subcalls
                )
            ):
                raise ValueError("unknown web Attempt is inconsistent")
        elif (
            self.active_claim is not None
            or self.outcome is None
            or self.outcome.attempt_ref != self.attempt_ref
            or self.cumulative_measurement is None
            or self.backend_execution_receipt is None
            or self.cumulative_measurement.attempt_ref != self.attempt_ref
            or self.cumulative_measurement.claim_generation
            != self.claim_generation
            or self.backend_execution_receipt.attempt_ref != self.attempt_ref
            or self.backend_execution_receipt.descriptor_ref
            != self.descriptor_ref
            or self.backend_execution_receipt.claim_generation
            != self.claim_generation
            or self.backend_execution_receipt.outcome_sha256
            != self.outcome.outcome_sha256
            or self.backend_execution_receipt.measurement_receipt_sha256
            != self.cumulative_measurement.receipt_sha256
            or self.backend_execution_receipt.measurement_receipt_ref
            != self.cumulative_measurement.receipt_ref
        ):
            raise ValueError("committed web Attempt is inconsistent")
        ordinals = [item.ordinal for item in self.physical_subcalls]
        refs = [item.subcall_ref for item in self.physical_subcalls]
        if ordinals != list(range(1, len(ordinals) + 1)) or len(refs) != len(set(refs)):
            raise ValueError("web physical subcall sequence is invalid")
        if self.cumulative_measurement is not None and (
            self.cumulative_measurement.physical_subcall_refs != tuple(refs)
            or self.cumulative_measurement.physical_subcall_receipt_sha256s
            != tuple(item.receipt_sha256 for item in self.physical_subcalls)
        ):
            raise ValueError("web cumulative measurement does not bind the subcall stream")
        if self.phase is WebToolAttemptPhase.COMMITTED and any(
            item.state is not WebPhysicalSubcallState.COMPLETED
            for item in self.physical_subcalls
        ):
            raise ValueError(
                "committed web Attempt retains an unsettled physical subcall"
            )
        unsigned = self.model_dump(mode="json", exclude={"record_sha256"})
        if canonical_tool_sha256(unsigned) != self.record_sha256:
            raise ValueError("web Attempt record digest does not match")
        return self

    @property
    def physical_attempt_count(self) -> int:
        """Compatibility projection; never used as physical I/O measurement."""

        return self.claim_generation

    @classmethod
    def create(cls, **values: Any) -> Self:
        payload = {"schema_version": "1.0", **values}
        payload["record_sha256"] = canonical_tool_sha256(payload)
        return cls.model_validate(payload)


def _web_store_root_binding_sha256(
    store: TaskExecutionStore,
    execution_id: str,
) -> str:
    if type(store) is not TaskExecutionStore or not execution_id:
        raise ToolGatewayDormantError("web Attempt root binding is invalid")
    try:
        task_root_stat = store.task_root.stat()
        task_directory_stat = store.task_path(execution_id).stat()
        data_root_text = os.path.normcase(str(store.data_root.absolute()))
    except OSError as error:
        raise ToolGatewayDormantError(
            "web Attempt root identity is unavailable"
        ) from error
    return canonical_tool_sha256(
        {
            "schema_version": "1.0",
            "execution_id": execution_id,
            "data_root_sha256": hashlib.sha256(
                data_root_text.encode("utf-8")
            ).hexdigest(),
            "task_root_device": str(task_root_stat.st_dev),
            "task_root_file_id": str(task_root_stat.st_ino),
            "task_directory_device": str(task_directory_stat.st_dev),
            "task_directory_file_id": str(task_directory_stat.st_ino),
        }
    )


def _build_web_attempt_authority_broker():
    """Keep the random issuer token and writer secrets outside module globals."""

    issuer = object()
    lock = threading.RLock()
    writer_secrets: weakref.WeakKeyDictionary[object, bytes] = (
        weakref.WeakKeyDictionary()
    )

    class WebAttemptDomainAuthority:
        __slots__ = (
            "authority_ref",
            "domain",
            "execution_id",
            "root_binding_sha256",
            "writer_epoch",
            "__weakref__",
        )

        def __init__(
            self,
            *,
            execution_id: str,
            domain: Literal["production"],
            root_binding_sha256: str,
            _secret: bytes,
            _issuer: object,
            authority_ref: str | None = None,
            writer_epoch: str | None = None,
        ) -> None:
            if _issuer is not issuer:
                raise PermissionError("web Attempt writer issuer is not trusted")
            if not re.fullmatch(r"[0-9a-f]{64}", root_binding_sha256):
                raise ValueError("web Attempt root binding is invalid")
            if type(_secret) is not bytes or len(_secret) != 32:
                raise PermissionError("web Attempt writer secret is invalid")
            if domain != "production":
                raise ValueError("web Attempt writer domain is invalid")
            object.__setattr__(self, "domain", domain)
            object.__setattr__(self, "execution_id", execution_id)
            object.__setattr__(self, "root_binding_sha256", root_binding_sha256)
            writer_nonce = secrets.token_hex(32) if authority_ref is None else None
            resolved_authority_ref = authority_ref or _stable_ref(
                f"workbench.web-attempt.{domain}-writer",
                execution_id,
                root_binding_sha256,
                writer_nonce,
            )
            resolved_writer_epoch = writer_epoch or _stable_ref(
                "workbench.web-attempt.writer-epoch",
                execution_id,
                domain,
                root_binding_sha256,
                writer_nonce,
            )
            if (
                not isinstance(resolved_authority_ref, str)
                or not 0 < len(resolved_authority_ref) <= 192
                or not isinstance(resolved_writer_epoch, str)
                or not 0 < len(resolved_writer_epoch) <= 192
            ):
                raise ValueError("web Attempt durable writer identity is invalid")
            object.__setattr__(
                self,
                "authority_ref",
                resolved_authority_ref,
            )
            object.__setattr__(
                self,
                "writer_epoch",
                resolved_writer_epoch,
            )
            with lock:
                writer_secrets[self] = _secret

        def sign(self, values: Mapping[str, object]) -> str:
            with lock:
                secret = writer_secrets.get(self)
            if secret is None:
                raise PermissionError("web Attempt writer authority is unavailable")
            return hmac.new(
                secret,
                canonical_json_bytes(dict(values)),
                hashlib.sha256,
            ).hexdigest()

        def verify(self, values: Mapping[str, object], signature: str) -> bool:
            return hmac.compare_digest(self.sign(values), signature)

        def __setattr__(self, name, value):
            del name, value
            raise TypeError("web Attempt writer authority is immutable")

        def __copy__(self):
            raise TypeError("web Attempt writer authority cannot be copied")

        def __deepcopy__(self, memo):
            del memo
            raise TypeError("web Attempt writer authority cannot be copied")

        def __reduce__(self):
            raise TypeError("web Attempt writer authority cannot be serialized")

    def reopen_production(
        *,
        store: TaskExecutionStore,
        execution_id: str,
        root_binding_sha256: str,
        authority_ref: str,
        writer_epoch: str,
        secret: bytes,
    ) -> WebAttemptDomainAuthority:
        if (
            type(store) is not TaskExecutionStore
            or _web_store_root_binding_sha256(store, execution_id)
            != root_binding_sha256
        ):
            raise ToolGatewayDormantError(
                "web Attempt durable writer belongs to another canonical root"
            )
        return WebAttemptDomainAuthority(
            execution_id=execution_id,
            domain="production",
            root_binding_sha256=root_binding_sha256,
            authority_ref=authority_ref,
            writer_epoch=writer_epoch,
            _secret=secret,
            _issuer=issuer,
        )

    return WebAttemptDomainAuthority, reopen_production


(
    _WebAttemptDomainAuthority,
    _reopen_production_web_attempt_domain_authority,
) = _build_web_attempt_authority_broker()


class _B12WebToolAttemptSnapshotFact(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = "2.0"
    execution_id: str = Field(min_length=1, max_length=192)
    attempt_ref: str = Field(min_length=1, max_length=192)
    transition_kind: WebAttemptTransitionKind
    authority_ref: str = Field(min_length=1, max_length=192)
    writer_epoch: str = Field(min_length=1, max_length=192)
    expected_record_sha256: str | None = Field(
        default=None,
        pattern=r"^[0-9a-f]{64}$",
    )
    record: WebToolAttemptRecord
    writer_mac_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    fact_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_fact(self) -> Self:
        if (
            self.record.execution_id != self.execution_id
            or self.record.attempt_ref != self.attempt_ref
        ):
            raise ValueError("web Attempt fact belongs to another execution")
        unsigned = self.model_dump(
            mode="json",
            exclude={"writer_mac_sha256", "fact_sha256"},
        )
        fact_values = {**unsigned, "writer_mac_sha256": self.writer_mac_sha256}
        if canonical_tool_sha256(fact_values) != self.fact_sha256:
            raise ValueError("web Attempt fact digest does not match")
        return self

    @classmethod
    def create_signed(
        cls,
        *,
        authority: _WebAttemptDomainAuthority,
        transition_kind: WebAttemptTransitionKind,
        expected_record_sha256: str | None,
        record: WebToolAttemptRecord,
    ) -> Self:
        unsigned: dict[str, object] = {
            "schema_version": "2.0",
            "execution_id": record.execution_id,
            "attempt_ref": record.attempt_ref,
            "transition_kind": transition_kind.value,
            "authority_ref": authority.authority_ref,
            "writer_epoch": authority.writer_epoch,
            "expected_record_sha256": expected_record_sha256,
            "record": record.model_dump(mode="json"),
        }
        writer_mac = authority.sign(unsigned)
        fact_values = {**unsigned, "writer_mac_sha256": writer_mac}
        return cls.model_validate(
            {
                **fact_values,
                "transition_kind": transition_kind,
                "record": record,
                "fact_sha256": canonical_tool_sha256(fact_values),
            }
        )

    def verify_writer(self, authority: _WebAttemptDomainAuthority) -> None:
        if (
            self.execution_id != authority.execution_id
            or self.authority_ref != authority.authority_ref
            or self.writer_epoch != authority.writer_epoch
        ):
            raise WebToolAttemptConflictError(
                "web Attempt snapshot writer authority is foreign"
            )
        unsigned = self.model_dump(
            mode="json",
            exclude={"writer_mac_sha256", "fact_sha256"},
        )
        if not authority.verify(unsigned, self.writer_mac_sha256):
            raise WebToolAttemptConflictError(
                "web Attempt snapshot writer signature is invalid"
            )


class _B12WebToolAttemptDeltaRecord(WorkbenchV2Contract):
    """Compact projection of one append-only web Attempt transition."""

    schema_version: Literal["1.0"] = "1.0"
    execution_id: str = Field(min_length=1, max_length=192)
    attempt_ref: str = Field(min_length=1, max_length=192)
    phase: WebToolAttemptPhase
    record_revision: int = Field(ge=2)
    updated_at_unix_ms: int = Field(ge=0)
    record_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    subcall: WebPhysicalSubcallReceipt | None = None
    recovery_evidence: WebClaimRecoveryEvidence | None = None
    cumulative_measurement: WebCumulativeMeasurementReceipt | None = None
    backend_execution_receipt: WebBackendExecutionReceipt | None = None
    outcome: ToolBackendOutcome | None = None


class _B12WebToolAttemptDeltaFact(WorkbenchV2Contract):
    """One signed mutation; the canonical projector reconstructs the record."""

    schema_version: Literal["3.0"] = "3.0"
    execution_id: str = Field(min_length=1, max_length=192)
    attempt_ref: str = Field(min_length=1, max_length=192)
    transition_kind: Literal[
        WebAttemptTransitionKind.SUBCALL_STARTED,
        WebAttemptTransitionKind.SUBCALL_COMPLETED,
        WebAttemptTransitionKind.CLAIM_RECOVERED,
        WebAttemptTransitionKind.OUTCOME_COMMITTED,
    ]
    authority_ref: str = Field(min_length=1, max_length=192)
    writer_epoch: str = Field(min_length=1, max_length=192)
    expected_record_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    record: _B12WebToolAttemptDeltaRecord
    writer_mac_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    fact_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_fact(self) -> Self:
        if (
            self.record.execution_id != self.execution_id
            or self.record.attempt_ref != self.attempt_ref
        ):
            raise ValueError("web Attempt delta belongs to another execution")
        subcall = self.record.subcall
        recovery = self.record.recovery_evidence
        measurement = self.record.cumulative_measurement
        receipt = self.record.backend_execution_receipt
        outcome = self.record.outcome
        if self.transition_kind is WebAttemptTransitionKind.SUBCALL_STARTED:
            valid_shape = (
                self.record.phase is WebToolAttemptPhase.CLAIMED
                and subcall is not None
                and subcall.state is WebPhysicalSubcallState.ACTIVE
                and recovery is None
                and measurement is None
                and receipt is None
                and outcome is None
            )
        elif self.transition_kind is WebAttemptTransitionKind.SUBCALL_COMPLETED:
            valid_shape = (
                self.record.phase is WebToolAttemptPhase.CLAIMED
                and subcall is not None
                and subcall.state is WebPhysicalSubcallState.COMPLETED
                and recovery is None
                and measurement is None
                and receipt is None
                and outcome is None
            )
        elif self.transition_kind is WebAttemptTransitionKind.CLAIM_RECOVERED:
            valid_shape = (
                self.record.phase is WebToolAttemptPhase.OUTCOME_UNKNOWN
                and subcall is None
                and recovery is not None
                and measurement is None
                and receipt is None
                and outcome is None
            )
        else:
            valid_shape = (
                self.record.phase is WebToolAttemptPhase.COMMITTED
                and subcall is None
                and recovery is None
                and measurement is not None
                and receipt is not None
                and outcome is not None
            )
        if not valid_shape:
            raise ValueError("web Attempt delta payload does not match its transition")
        unsigned = self.model_dump(
            mode="json",
            exclude={"writer_mac_sha256", "fact_sha256"},
        )
        fact_values = {**unsigned, "writer_mac_sha256": self.writer_mac_sha256}
        if canonical_tool_sha256(fact_values) != self.fact_sha256:
            raise ValueError("web Attempt delta digest does not match")
        return self

    @classmethod
    def create_signed(
        cls,
        *,
        authority: _WebAttemptDomainAuthority,
        transition_kind: WebAttemptTransitionKind,
        current: WebToolAttemptRecord,
        replacement: WebToolAttemptRecord,
    ) -> Self:
        _validate_b12_web_attempt_transition(current, replacement, transition_kind)
        if transition_kind is WebAttemptTransitionKind.SUBCALL_STARTED:
            subcall = replacement.physical_subcalls[-1]
            recovery = measurement = receipt = outcome = None
        elif transition_kind is WebAttemptTransitionKind.SUBCALL_COMPLETED:
            changed = [
                after
                for before, after in zip(
                    current.physical_subcalls,
                    replacement.physical_subcalls,
                    strict=True,
                )
                if before != after
            ]
            subcall = changed[0]
            recovery = measurement = receipt = outcome = None
        elif transition_kind is WebAttemptTransitionKind.CLAIM_RECOVERED:
            subcall = measurement = receipt = outcome = None
            recovery = replacement.recovery_evidence[-1]
        elif transition_kind is WebAttemptTransitionKind.OUTCOME_COMMITTED:
            subcall = recovery = None
            measurement = replacement.cumulative_measurement
            receipt = replacement.backend_execution_receipt
            outcome = replacement.outcome
        else:
            raise WebToolAttemptConflictError(
                "web Attempt transition requires a full snapshot"
            )
        delta_record = _B12WebToolAttemptDeltaRecord(
            execution_id=replacement.execution_id,
            attempt_ref=replacement.attempt_ref,
            phase=replacement.phase,
            record_revision=replacement.record_revision,
            updated_at_unix_ms=replacement.updated_at_unix_ms,
            record_sha256=replacement.record_sha256,
            subcall=subcall,
            recovery_evidence=recovery,
            cumulative_measurement=measurement,
            backend_execution_receipt=receipt,
            outcome=outcome,
        )
        unsigned: dict[str, object] = {
            "schema_version": "3.0",
            "execution_id": replacement.execution_id,
            "attempt_ref": replacement.attempt_ref,
            "transition_kind": transition_kind.value,
            "authority_ref": authority.authority_ref,
            "writer_epoch": authority.writer_epoch,
            "expected_record_sha256": current.record_sha256,
            "record": delta_record.model_dump(mode="json"),
        }
        writer_mac = authority.sign(unsigned)
        fact_values = {**unsigned, "writer_mac_sha256": writer_mac}
        return cls.model_validate(
            {
                **fact_values,
                "transition_kind": transition_kind,
                "record": delta_record,
                "fact_sha256": canonical_tool_sha256(fact_values),
            }
        )

    def verify_writer(self, authority: _WebAttemptDomainAuthority) -> None:
        if (
            self.execution_id != authority.execution_id
            or self.authority_ref != authority.authority_ref
            or self.writer_epoch != authority.writer_epoch
        ):
            raise WebToolAttemptConflictError(
                "web Attempt delta writer authority is foreign"
            )
        unsigned = self.model_dump(
            mode="json",
            exclude={"writer_mac_sha256", "fact_sha256"},
        )
        if not authority.verify(unsigned, self.writer_mac_sha256):
            raise WebToolAttemptConflictError(
                "web Attempt delta writer signature is invalid"
            )


_B12WebToolAttemptFact = (
    _B12WebToolAttemptSnapshotFact | _B12WebToolAttemptDeltaFact
)


def _parse_b12_web_attempt_fact(
    payload: Mapping[str, object],
) -> _B12WebToolAttemptFact:
    schema_version = payload.get("schema_version")
    encoded = canonical_json_bytes(payload)
    if schema_version == "2.0":
        return _B12WebToolAttemptSnapshotFact.model_validate_json(encoded)
    if schema_version == "3.0":
        return _B12WebToolAttemptDeltaFact.model_validate_json(encoded)
    raise ValueError("web Attempt fact schema is unsupported")


WEB_ATTEMPT_WRITER_AUTHORITY_EVENT = "b12.web_attempt.writer_authority.v1"
_WEB_ATTEMPT_WRITER_SECRET_NAMESPACE = "b12.web-attempt-writer.v1"


class _B12WebAttemptWriterAuthorityFact(WorkbenchV2Contract):
    """Durable production writer genesis in the canonical Task event stream."""

    schema_version: Literal["1.0"] = "1.0"
    execution_id: str = Field(min_length=1, max_length=192)
    root_binding_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    authority_ref: str = Field(min_length=1, max_length=192)
    writer_epoch: str = Field(min_length=1, max_length=192)
    sealed_secret_ref: str = Field(
        pattern=r"^b03-sealed-secret:[0-9a-f]{64}$"
    )
    sealed_secret_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    sealed_secret_size_bytes: Literal[32] = 32
    created_at_unix_ms: int = Field(ge=0, strict=True)
    fact_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_fact(self) -> Self:
        unsigned = self.model_dump(mode="json", exclude={"fact_sha256"})
        if canonical_tool_sha256(unsigned) != self.fact_sha256:
            raise ValueError("web Attempt writer authority digest does not match")
        return self

    @classmethod
    def create(
        cls,
        *,
        execution_id: str,
        root_binding_sha256: str,
        authority_ref: str,
        writer_epoch: str,
        sealed_secret: _B03SealedSecretRef,
        created_at_unix_ms: int,
    ) -> Self:
        values: dict[str, object] = {
            "schema_version": "1.0",
            "execution_id": execution_id,
            "root_binding_sha256": root_binding_sha256,
            "authority_ref": authority_ref,
            "writer_epoch": writer_epoch,
            "sealed_secret_ref": sealed_secret.secret_ref,
            "sealed_secret_sha256": sealed_secret.secret_sha256,
            "sealed_secret_size_bytes": sealed_secret.size_bytes,
            "created_at_unix_ms": created_at_unix_ms,
        }
        return cls.model_validate(
            {**values, "fact_sha256": canonical_tool_sha256(values)}
        )


def _scan_production_web_writer_authority(
    *,
    store: TaskExecutionStore,
    execution_id: str,
) -> tuple[_B12WebAttemptWriterAuthorityFact | None, int, int]:
    transactions = store.read_transactions(execution_id)
    facts: list[_B12WebAttemptWriterAuthorityFact] = []
    root_binding_sha256 = _web_store_root_binding_sha256(store, execution_id)
    for transaction in transactions:
        for event in transaction.events:
            if event.event_type != WEB_ATTEMPT_WRITER_AUTHORITY_EVENT:
                continue
            try:
                fact = _B12WebAttemptWriterAuthorityFact.model_validate_json(
                    canonical_json_bytes(event.payload)
                )
            except (TypeError, ValueError, ValidationError) as error:
                raise WebToolAttemptConflictError(
                    "web Attempt writer authority fact is not canonical"
                ) from error
            if (
                event.task_execution_id != execution_id
                or fact.execution_id != execution_id
                or fact.root_binding_sha256 != root_binding_sha256
                or event.artifact_refs
            ):
                raise WebToolAttemptConflictError(
                    "web Attempt writer authority belongs to another canonical Task"
                )
            facts.append(fact)
    if len(facts) > 1:
        raise WebToolAttemptConflictError(
            "web Attempt Task has more than one production writer epoch"
        )
    head = transactions[-1]
    return (facts[0] if facts else None), head.sequence, head.generation


def _reopen_production_web_writer_authority(
    *,
    store: TaskExecutionStore,
    execution_id: str,
    fact: _B12WebAttemptWriterAuthorityFact,
    sealed_secret_port: _B03SealedSecretPort,
    reopen_domain_authority,
) -> _WebAttemptDomainAuthority:
    try:
        store._verify_b03_sealed_secret_port(sealed_secret_port)
        secret = sealed_secret_port.read(
            _B03SealedSecretRef(
                execution_id=execution_id,
                namespace=_WEB_ATTEMPT_WRITER_SECRET_NAMESPACE,
                secret_ref=fact.sealed_secret_ref,
                secret_sha256=fact.sealed_secret_sha256,
                size_bytes=fact.sealed_secret_size_bytes,
            )
        )
    except Exception as error:
        raise WebToolAttemptConflictError(
            "web Attempt sealed writer key is unavailable"
        ) from error
    if type(secret) is not bytes or len(secret) != 32:
        raise WebToolAttemptConflictError(
            "web Attempt writer key artifact is invalid"
        )
    return reopen_domain_authority(
        store=store,
        execution_id=execution_id,
        root_binding_sha256=fact.root_binding_sha256,
        authority_ref=fact.authority_ref,
        writer_epoch=fact.writer_epoch,
        secret=secret,
    )


def _load_or_create_production_web_writer_authority(
    *,
    store: TaskExecutionStore,
    execution_id: str,
    sealed_secret_port: _B03SealedSecretPort,
    reopen_writer,
    reopen_domain_authority,
    max_cas_retries: int = 16,
) -> _WebAttemptDomainAuthority:
    """Reopen or atomically establish one Task-local writer in B03 itself."""

    if type(store) is not TaskExecutionStore or not execution_id:
        raise ToolGatewayDormantError(
            "web Attempt production writer requires one exact B03 Task"
        )
    store._verify_b03_sealed_secret_port(sealed_secret_port)
    root_binding_sha256 = _web_store_root_binding_sha256(store, execution_id)
    sealed_secret, secret = sealed_secret_port.get_or_create(
        execution_id=execution_id,
        namespace=_WEB_ATTEMPT_WRITER_SECRET_NAMESPACE,
        size_bytes=32,
    )
    for _attempt in range(max_cas_retries):
        existing, sequence, generation = _scan_production_web_writer_authority(
            store=store,
            execution_id=execution_id,
        )
        if existing is not None:
            return reopen_writer(
                store=store,
                execution_id=execution_id,
                fact=existing,
                sealed_secret_port=sealed_secret_port,
                reopen_domain_authority=reopen_domain_authority,
            )

        writer_nonce = secrets.token_hex(32)
        created_at_unix_ms = _system_clock_ms()
        fact = _B12WebAttemptWriterAuthorityFact.create(
            execution_id=execution_id,
            root_binding_sha256=root_binding_sha256,
            authority_ref=_stable_ref(
                "workbench.web-attempt.production-writer",
                execution_id,
                root_binding_sha256,
                writer_nonce,
            ),
            writer_epoch=_stable_ref(
                "workbench.web-attempt.writer-epoch",
                execution_id,
                "production",
                root_binding_sha256,
                writer_nonce,
            ),
            sealed_secret=sealed_secret,
            created_at_unix_ms=created_at_unix_ms,
        )
        event = LedgerEvent.create(
            event_id=_stable_ref(
                "b12-web-writer-authority",
                execution_id,
                root_binding_sha256,
            ),
            event_type=WEB_ATTEMPT_WRITER_AUTHORITY_EVENT,
            payload=fact.model_dump(mode="json"),
            task_execution_id=execution_id,
            occurred_at_unix_ms=created_at_unix_ms,
            artifact_refs=(),
        )
        try:
            store.commit(
                execution_id,
                (event,),
                expected_sequence=sequence,
                expected_generation=generation,
                idempotency_key=_stable_ref(
                    "b12-web-writer-authority-command",
                    execution_id,
                    root_binding_sha256,
                ),
                committed_at_unix_ms=created_at_unix_ms,
            )
        except (LedgerConflictError, IdempotencyConflictError):
            continue
        committed, _sequence, _generation = _scan_production_web_writer_authority(
            store=store,
            execution_id=execution_id,
        )
        if committed is None or committed.fact_sha256 != fact.fact_sha256:
            raise WebToolAttemptConflictError(
                "web Attempt writer authority commit was not canonical"
            )
        return reopen_writer(
            store=store,
            execution_id=execution_id,
            fact=committed,
            sealed_secret_port=sealed_secret_port,
            reopen_domain_authority=reopen_domain_authority,
        )
    raise WebToolAttemptConflictError(
        "web Attempt writer authority could not win the B03 CAS"
    )


@dataclass(frozen=True, slots=True)
class WebToolClaimDecision:
    record: WebToolAttemptRecord
    owns_claim: bool


class WebToolAttemptRepository(Protocol):
    durable: bool
    authority_ref: str
    execution_id: str | None

    def read(
        self,
        execution_id: str,
        descriptor_ref: str,
        attempt_ref: str,
    ) -> WebToolAttemptRecord | None: ...

    def claim_initial(
        self,
        execution_id: str,
        descriptor_ref: str,
        attempt_ref: str,
        request_sha256: str,
        claimed_at_unix_ms: int,
        *,
        owner_epoch: str,
        lease_duration_ms: int,
    ) -> WebToolClaimDecision: ...

    def mark_outcome_unknown(
        self,
        *,
        record: WebToolAttemptRecord,
        observed_at_unix_ms: int,
    ) -> WebToolAttemptRecord: ...

    def claim_retry(
        self,
        *,
        record: WebToolAttemptRecord,
        claimed_at_unix_ms: int,
        owner_epoch: str,
        lease_duration_ms: int,
    ) -> WebToolClaimDecision: ...

    def begin_subcall(
        self,
        *,
        record: WebToolAttemptRecord,
        claim_ref: str,
        kind: WebPhysicalSubcallKind,
        target_identity_ref: str,
        started_at_unix_ms: int,
    ) -> tuple[WebToolAttemptRecord, str]: ...

    def complete_subcall(
        self,
        *,
        record: WebToolAttemptRecord,
        claim_ref: str,
        subcall_ref: str,
        completed_at_unix_ms: int,
        wall_time_ms: int,
        success: bool,
        error_code: str | None,
        transfer_payload_bytes: int | None,
        decompressed_bytes: int | None,
    ) -> WebToolAttemptRecord: ...

    def commit_outcome(
        self,
        *,
        record: WebToolAttemptRecord,
        claim_ref: str,
        outcome: ToolBackendOutcome,
        measurement: WebCumulativeMeasurementReceipt,
        committed_at_unix_ms: int,
    ) -> WebToolAttemptRecord: ...


def _new_web_execution_claim(
    *,
    execution_id: str,
    descriptor_ref: str,
    attempt_ref: str,
    request_sha256: str,
    claim_generation: int,
    owner_epoch: str,
    issued_at_unix_ms: int,
    lease_duration_ms: int,
) -> WebExecutionClaim:
    if lease_duration_ms < 1:
        raise ValueError("web execution claim lease must be positive")
    nonce = secrets.token_hex(32)
    claim_ref = _stable_ref(
        "web-physical-claim",
        execution_id,
        attempt_ref,
        descriptor_ref,
        request_sha256,
        claim_generation,
        owner_epoch,
        nonce,
    )
    return WebExecutionClaim.create(
        claim_generation=claim_generation,
        claim_ref=claim_ref,
        owner_epoch=owner_epoch,
        lease_ref=_stable_ref("web-claim-lease", claim_ref, nonce),
        issued_at_unix_ms=issued_at_unix_ms,
        lease_expires_at_unix_ms=issued_at_unix_ms + lease_duration_ms,
        backend_ref=descriptor_ref,
    )


def _record_copy(
    record: WebToolAttemptRecord,
    *,
    exclude: set[str],
    **replacement: object,
) -> WebToolAttemptRecord:
    return WebToolAttemptRecord.create(
        **record.model_dump(
            mode="python",
            round_trip=True,
            exclude={"schema_version", "record_sha256", *exclude},
        ),
        **replacement,
    )


def _mark_active_web_subcalls_unknown(
    subcalls: Sequence[WebPhysicalSubcallReceipt],
) -> tuple[WebPhysicalSubcallReceipt, ...]:
    return tuple(
        WebPhysicalSubcallReceipt.create(
            **item.model_dump(
                mode="python",
                round_trip=True,
                exclude={
                    "schema_version",
                    "receipt_sha256",
                    "state",
                    "completed_at_unix_ms",
                    "wall_time_ms",
                    "active_time_ms",
                    "transfer_payload_bytes",
                    "decompressed_bytes",
                    "success",
                    "error_code",
                },
            ),
            state=WebPhysicalSubcallState.OUTCOME_UNKNOWN,
            completed_at_unix_ms=None,
            wall_time_ms=None,
            active_time_ms=None,
            transfer_payload_bytes=None,
            decompressed_bytes=None,
            success=None,
            error_code=None,
        )
        if item.state is WebPhysicalSubcallState.ACTIVE
        else item
        for item in subcalls
    )


def _apply_b12_web_attempt_fact(
    current: WebToolAttemptRecord | None,
    fact: _B12WebToolAttemptFact,
) -> WebToolAttemptRecord:
    """Deterministically fold legacy snapshots and compact delta facts."""

    if isinstance(fact, _B12WebToolAttemptSnapshotFact):
        if fact.expected_record_sha256 is None:
            if (
                current is not None
                or fact.transition_kind
                is not WebAttemptTransitionKind.INITIAL_CLAIMED
            ):
                raise WebToolAttemptConflictError(
                    "web Attempt first fact is not its deterministic claim"
                )
            _validate_b12_initial_web_attempt(fact.record)
            return fact.record
        if current is None or current.record_sha256 != fact.expected_record_sha256:
            raise WebToolAttemptConflictError(
                "web Attempt snapshot crossed a CAS gap"
            )
        _validate_b12_web_attempt_transition(
            current,
            fact.record,
            fact.transition_kind,
        )
        return fact.record

    if current is None or current.record_sha256 != fact.expected_record_sha256:
        raise WebToolAttemptConflictError("web Attempt delta crossed a CAS gap")
    delta = fact.record
    if (
        current.execution_id != fact.execution_id
        or current.attempt_ref != fact.attempt_ref
    ):
        raise WebToolAttemptConflictError(
            "web Attempt delta belongs to another record"
        )
    if fact.transition_kind is WebAttemptTransitionKind.SUBCALL_STARTED:
        assert delta.subcall is not None
        replacement = _record_copy(
            current,
            exclude={"physical_subcalls", "record_revision", "updated_at_unix_ms"},
            physical_subcalls=(*current.physical_subcalls, delta.subcall),
            record_revision=delta.record_revision,
            updated_at_unix_ms=delta.updated_at_unix_ms,
        )
    elif fact.transition_kind is WebAttemptTransitionKind.SUBCALL_COMPLETED:
        assert delta.subcall is not None
        matches = [
            item
            for item in current.physical_subcalls
            if item.subcall_ref == delta.subcall.subcall_ref
        ]
        if len(matches) != 1 or matches[0].state is not WebPhysicalSubcallState.ACTIVE:
            raise WebToolAttemptConflictError(
                "web Attempt delta subcall completion is not unique"
            )
        replacement = _record_copy(
            current,
            exclude={"physical_subcalls", "record_revision", "updated_at_unix_ms"},
            physical_subcalls=tuple(
                delta.subcall if item.subcall_ref == delta.subcall.subcall_ref else item
                for item in current.physical_subcalls
            ),
            record_revision=delta.record_revision,
            updated_at_unix_ms=delta.updated_at_unix_ms,
        )
    elif fact.transition_kind is WebAttemptTransitionKind.CLAIM_RECOVERED:
        assert delta.recovery_evidence is not None
        replacement = _record_copy(
            current,
            exclude={
                "phase",
                "active_claim",
                "physical_subcalls",
                "recovery_evidence",
                "record_revision",
                "updated_at_unix_ms",
            },
            phase=WebToolAttemptPhase.OUTCOME_UNKNOWN,
            active_claim=None,
            physical_subcalls=_mark_active_web_subcalls_unknown(
                current.physical_subcalls
            ),
            recovery_evidence=(
                *current.recovery_evidence,
                delta.recovery_evidence,
            ),
            record_revision=delta.record_revision,
            updated_at_unix_ms=delta.updated_at_unix_ms,
        )
    elif fact.transition_kind is WebAttemptTransitionKind.OUTCOME_COMMITTED:
        assert delta.cumulative_measurement is not None
        assert delta.backend_execution_receipt is not None
        assert delta.outcome is not None
        replacement = _record_copy(
            current,
            exclude={
                "phase",
                "active_claim",
                "cumulative_measurement",
                "backend_execution_receipt",
                "outcome",
                "record_revision",
                "updated_at_unix_ms",
            },
            phase=WebToolAttemptPhase.COMMITTED,
            active_claim=None,
            cumulative_measurement=delta.cumulative_measurement,
            backend_execution_receipt=delta.backend_execution_receipt,
            outcome=delta.outcome,
            record_revision=delta.record_revision,
            updated_at_unix_ms=delta.updated_at_unix_ms,
        )
    else:
        raise WebToolAttemptConflictError("web Attempt delta transition is unsupported")
    _validate_b12_web_attempt_transition(current, replacement, fact.transition_kind)
    if (
        replacement.execution_id != delta.execution_id
        or replacement.attempt_ref != delta.attempt_ref
        or replacement.phase is not delta.phase
        or replacement.record_revision != delta.record_revision
        or replacement.updated_at_unix_ms != delta.updated_at_unix_ms
        or replacement.record_sha256 != delta.record_sha256
    ):
        raise WebToolAttemptConflictError(
            "web Attempt delta does not reconstruct its signed record"
        )
    return replacement


class _B12RepositoryOperations:
    execution_id: str | None

    def _create_if_absent_b12(
        self,
        record: WebToolAttemptRecord,
    ) -> WebToolClaimDecision:
        raise NotImplementedError

    def _cas_b12(
        self,
        *,
        expected: WebToolAttemptRecord,
        replacement: WebToolAttemptRecord,
        transition_kind: WebAttemptTransitionKind,
    ) -> tuple[WebToolAttemptRecord, bool]:
        raise NotImplementedError

    @staticmethod
    def _validate_request_binding(
        record: WebToolAttemptRecord,
        *,
        descriptor_ref: str,
        request_sha256: str,
    ) -> None:
        if record.descriptor_ref != descriptor_ref:
            raise WebToolAttemptConflictError(
                "web Attempt descriptor conflicts with its frozen payload"
            )
        if record.request_sha256 != request_sha256:
            raise WebToolAttemptConflictError("web Attempt request digest conflict")

    def claim_initial(
        self,
        execution_id: str,
        descriptor_ref: str,
        attempt_ref: str,
        request_sha256: str,
        claimed_at_unix_ms: int,
        *,
        owner_epoch: str,
        lease_duration_ms: int,
    ) -> WebToolClaimDecision:
        if self.execution_id is not None and execution_id != self.execution_id:
            raise WebToolAttemptConflictError(
                "web Attempt belongs to another B03 task ledger"
            )
        claim = _new_web_execution_claim(
            execution_id=execution_id,
            descriptor_ref=descriptor_ref,
            attempt_ref=attempt_ref,
            request_sha256=request_sha256,
            claim_generation=1,
            owner_epoch=owner_epoch,
            issued_at_unix_ms=claimed_at_unix_ms,
            lease_duration_ms=lease_duration_ms,
        )
        initial = WebToolAttemptRecord.create(
                execution_id=execution_id,
                descriptor_ref=descriptor_ref,
                attempt_ref=attempt_ref,
                request_sha256=request_sha256,
                phase=WebToolAttemptPhase.CLAIMED,
                claim_generation=1,
                active_claim=claim,
                physical_subcalls=(),
                recovery_evidence=(),
                cumulative_measurement=None,
                backend_execution_receipt=None,
                outcome=None,
                record_revision=1,
                updated_at_unix_ms=claimed_at_unix_ms,
            )
        _validate_b12_initial_web_attempt(initial)
        decision = self._create_if_absent_b12(initial)
        self._validate_request_binding(
            decision.record,
            descriptor_ref=descriptor_ref,
            request_sha256=request_sha256,
        )
        return decision

    def mark_outcome_unknown(
        self,
        *,
        record: WebToolAttemptRecord,
        observed_at_unix_ms: int,
    ) -> WebToolAttemptRecord:
        if record.phase is not WebToolAttemptPhase.CLAIMED:
            return record
        claim = record.active_claim
        if claim is None:
            raise WebToolAttemptConflictError("web Attempt lacks an active claim")
        if observed_at_unix_ms < claim.lease_expires_at_unix_ms:
            return record
        evidence = WebClaimRecoveryEvidence.create(
            evidence_kind="lease_expired",
            claim_ref=claim.claim_ref,
            owner_epoch=claim.owner_epoch,
            lease_ref=claim.lease_ref,
            lease_expires_at_unix_ms=claim.lease_expires_at_unix_ms,
            observed_at_unix_ms=observed_at_unix_ms,
            evidence_ref=_stable_ref(
                "web-claim-recovery",
                claim.claim_ref,
                claim.lease_ref,
                observed_at_unix_ms,
            ),
        )
        subcalls = _mark_active_web_subcalls_unknown(record.physical_subcalls)
        replacement = _record_copy(
            record,
            exclude={
                "phase",
                "active_claim",
                "physical_subcalls",
                "recovery_evidence",
                "record_revision",
                "updated_at_unix_ms",
            },
            phase=WebToolAttemptPhase.OUTCOME_UNKNOWN,
            active_claim=None,
            physical_subcalls=subcalls,
            recovery_evidence=(*record.recovery_evidence, evidence),
            record_revision=record.record_revision + 1,
            updated_at_unix_ms=observed_at_unix_ms,
        )
        current, _won = self._cas_b12(
            expected=record,
            replacement=replacement,
            transition_kind=WebAttemptTransitionKind.CLAIM_RECOVERED,
        )
        return current

    def claim_retry(
        self,
        *,
        record: WebToolAttemptRecord,
        claimed_at_unix_ms: int,
        owner_epoch: str,
        lease_duration_ms: int,
    ) -> WebToolClaimDecision:
        if record.phase is not WebToolAttemptPhase.OUTCOME_UNKNOWN:
            return WebToolClaimDecision(record, False)
        # Any durable subcall proves physical I/O started. Lease expiry alone
        # cannot prove the remote read stopped or that its result had no effect,
        # so it must never authorize a second physical I/O.
        if record.physical_subcalls:
            return WebToolClaimDecision(record, False)
        generation = record.claim_generation + 1
        claim = _new_web_execution_claim(
            execution_id=record.execution_id,
            descriptor_ref=record.descriptor_ref,
            attempt_ref=record.attempt_ref,
            request_sha256=record.request_sha256,
            claim_generation=generation,
            owner_epoch=owner_epoch,
            issued_at_unix_ms=claimed_at_unix_ms,
            lease_duration_ms=lease_duration_ms,
        )
        replacement = _record_copy(
            record,
            exclude={
                "phase",
                "claim_generation",
                "active_claim",
                "record_revision",
                "updated_at_unix_ms",
            },
            phase=WebToolAttemptPhase.CLAIMED,
            claim_generation=generation,
            active_claim=claim,
            record_revision=record.record_revision + 1,
            updated_at_unix_ms=claimed_at_unix_ms,
        )
        current, won = self._cas_b12(
            expected=record,
            replacement=replacement,
            transition_kind=WebAttemptTransitionKind.RETRY_CLAIMED,
        )
        return WebToolClaimDecision(current, won)

    def begin_subcall(
        self,
        *,
        record: WebToolAttemptRecord,
        claim_ref: str,
        kind: WebPhysicalSubcallKind,
        target_identity_ref: str,
        started_at_unix_ms: int,
    ) -> tuple[WebToolAttemptRecord, str]:
        claim = record.active_claim
        if (
            record.phase is not WebToolAttemptPhase.CLAIMED
            or claim is None
            or claim.claim_ref != claim_ref
        ):
            raise WebToolAttemptConflictError("web subcall lacks its active claim")
        ordinal = len(record.physical_subcalls) + 1
        subcall_ref = _stable_ref(
            "web-physical-subcall",
            record.execution_id,
            record.attempt_ref,
            claim.claim_ref,
            ordinal,
            secrets.token_hex(32),
        )
        receipt = WebPhysicalSubcallReceipt.create(
            ordinal=ordinal,
            subcall_ref=subcall_ref,
            kind=kind,
            state=WebPhysicalSubcallState.ACTIVE,
            claim_generation=claim.claim_generation,
            claim_ref=claim.claim_ref,
            owner_epoch=claim.owner_epoch,
            target_identity_ref=target_identity_ref,
            started_at_unix_ms=started_at_unix_ms,
            completed_at_unix_ms=None,
            wall_time_ms=None,
            active_time_ms=None,
            transfer_payload_bytes=None,
            decompressed_bytes=None,
            success=None,
            error_code=None,
        )
        replacement = _record_copy(
            record,
            exclude={"physical_subcalls", "record_revision", "updated_at_unix_ms"},
            physical_subcalls=(*record.physical_subcalls, receipt),
            record_revision=record.record_revision + 1,
            updated_at_unix_ms=started_at_unix_ms,
        )
        current, won = self._cas_b12(
            expected=record,
            replacement=replacement,
            transition_kind=WebAttemptTransitionKind.SUBCALL_STARTED,
        )
        if not won:
            raise WebToolAttemptConflictError("web subcall start CAS lost")
        return current, subcall_ref

    def complete_subcall(
        self,
        *,
        record: WebToolAttemptRecord,
        claim_ref: str,
        subcall_ref: str,
        completed_at_unix_ms: int,
        wall_time_ms: int,
        success: bool,
        error_code: str | None,
        transfer_payload_bytes: int | None,
        decompressed_bytes: int | None,
    ) -> WebToolAttemptRecord:
        claim = record.active_claim
        if (
            record.phase is not WebToolAttemptPhase.CLAIMED
            or claim is None
            or claim.claim_ref != claim_ref
        ):
            raise WebToolAttemptConflictError("web subcall completion lost its claim")
        matches = [item for item in record.physical_subcalls if item.subcall_ref == subcall_ref]
        if len(matches) != 1 or matches[0].state is not WebPhysicalSubcallState.ACTIVE:
            raise WebToolAttemptConflictError("web subcall completion is not unique")
        active = matches[0]
        completed = WebPhysicalSubcallReceipt.create(
            **active.model_dump(
                mode="python",
                round_trip=True,
                exclude={
                    "schema_version",
                    "receipt_sha256",
                    "state",
                    "completed_at_unix_ms",
                    "wall_time_ms",
                    "active_time_ms",
                    "transfer_payload_bytes",
                    "decompressed_bytes",
                    "success",
                    "error_code",
                },
            ),
            state=WebPhysicalSubcallState.COMPLETED,
            completed_at_unix_ms=max(active.started_at_unix_ms, completed_at_unix_ms),
            wall_time_ms=max(0, wall_time_ms),
            active_time_ms=max(0, wall_time_ms),
            transfer_payload_bytes=transfer_payload_bytes,
            decompressed_bytes=decompressed_bytes,
            success=success,
            error_code=None if success else (error_code or "llm.web.subcall_failed"),
        )
        subcalls = tuple(
            completed if item.subcall_ref == subcall_ref else item
            for item in record.physical_subcalls
        )
        replacement = _record_copy(
            record,
            exclude={"physical_subcalls", "record_revision", "updated_at_unix_ms"},
            physical_subcalls=subcalls,
            record_revision=record.record_revision + 1,
            updated_at_unix_ms=max(record.updated_at_unix_ms, completed_at_unix_ms),
        )
        current, won = self._cas_b12(
            expected=record,
            replacement=replacement,
            transition_kind=WebAttemptTransitionKind.SUBCALL_COMPLETED,
        )
        if not won:
            raise WebToolAttemptConflictError("web subcall completion CAS lost")
        return current

    def commit_outcome(
        self,
        *,
        record: WebToolAttemptRecord,
        claim_ref: str,
        outcome: ToolBackendOutcome,
        measurement: WebCumulativeMeasurementReceipt,
        committed_at_unix_ms: int,
    ) -> WebToolAttemptRecord:
        claim = record.active_claim
        if (
            record.phase is not WebToolAttemptPhase.CLAIMED
            or claim is None
            or claim.claim_ref != claim_ref
            or outcome.attempt_ref != record.attempt_ref
            or outcome.cumulative_usage != measurement.cumulative_usage
            or (
                outcome.executed is False
                and outcome.receipt_ref is not None
                or outcome.executed is not False
                and outcome.receipt_ref != measurement.receipt_ref
            )
            or len(outcome.measurement_provenance) != 1
            or outcome.measurement_provenance[0].source_receipt_ref
            != measurement.receipt_ref
            or outcome.measurement_provenance[0].source_receipt_sha256
            != measurement.receipt_sha256
        ):
            raise WebToolAttemptConflictError(
                "web Attempt outcome lacks its exact execution evidence"
            )
        execution_receipt = WebBackendExecutionReceipt.create(
            attempt_ref=record.attempt_ref,
            descriptor_ref=record.descriptor_ref,
            claim_generation=claim.claim_generation,
            claim_ref=claim.claim_ref,
            owner_epoch=claim.owner_epoch,
            measurement_receipt_ref=measurement.receipt_ref,
            measurement_receipt_sha256=measurement.receipt_sha256,
            outcome_sha256=outcome.outcome_sha256,
            completed_at_unix_ms=committed_at_unix_ms,
            receipt_ref=_stable_ref(
                "web-backend-execution",
                record.execution_id,
                record.attempt_ref,
                claim.claim_ref,
                outcome.outcome_sha256,
            ),
        )
        replacement = _record_copy(
            record,
            exclude={
                "phase",
                "active_claim",
                "cumulative_measurement",
                "backend_execution_receipt",
                "outcome",
                "record_revision",
                "updated_at_unix_ms",
            },
            phase=WebToolAttemptPhase.COMMITTED,
            active_claim=None,
            cumulative_measurement=measurement,
            backend_execution_receipt=execution_receipt,
            outcome=outcome,
            record_revision=record.record_revision + 1,
            updated_at_unix_ms=committed_at_unix_ms,
        )
        current, won = self._cas_b12(
            expected=record,
            replacement=replacement,
            transition_kind=WebAttemptTransitionKind.OUTCOME_COMMITTED,
        )
        if current.phase is WebToolAttemptPhase.COMMITTED:
            if current.outcome != outcome:
                raise WebToolAttemptConflictError("web Attempt outcome commit conflicts")
            return current
        if not won:
            raise WebToolAttemptConflictError("web Attempt outcome CAS lost")
        return current


class InMemoryWebToolAttemptRepository(_B12RepositoryOperations):
    durable = False
    authority_ref = "workbench.web-attempt.memory-test.v2"
    execution_id = None

    def __init__(self) -> None:
        self._rows: dict[tuple[str, str], WebToolAttemptRecord] = {}
        self._lock = threading.RLock()

    @staticmethod
    def _key(execution_id: str, attempt_ref: str) -> tuple[str, str]:
        return execution_id, attempt_ref

    def read(
        self,
        execution_id: str,
        descriptor_ref: str,
        attempt_ref: str,
    ) -> WebToolAttemptRecord | None:
        with self._lock:
            record = self._rows.get(self._key(execution_id, attempt_ref))
            if record is not None and record.descriptor_ref != descriptor_ref:
                raise WebToolAttemptConflictError(
                    "web Attempt descriptor conflicts with its frozen payload"
                )
            return record

    def _create_if_absent_b12(
        self,
        record: WebToolAttemptRecord,
    ) -> WebToolClaimDecision:
        key = self._key(record.execution_id, record.attempt_ref)
        with self._lock:
            current = self._rows.get(key)
            if current is not None:
                self._validate_request_binding(
                    current,
                    descriptor_ref=record.descriptor_ref,
                    request_sha256=record.request_sha256,
                )
                return WebToolClaimDecision(current, False)
            self._rows[key] = record
            return WebToolClaimDecision(record, True)

    def _cas_b12(
        self,
        *,
        expected: WebToolAttemptRecord,
        replacement: WebToolAttemptRecord,
        transition_kind: WebAttemptTransitionKind,
    ) -> tuple[WebToolAttemptRecord, bool]:
        key = self._key(replacement.execution_id, replacement.attempt_ref)
        with self._lock:
            current = self._rows.get(key)
            if current is None:
                raise WebToolAttemptConflictError("web Attempt claim is missing")
            if current.record_sha256 != expected.record_sha256:
                return current, False
            _validate_b12_web_attempt_transition(current, replacement, transition_kind)
            self._rows[key] = replacement
            return replacement, True


class B03DurableWebToolAttemptRepository(_B12RepositoryOperations):
    """Authenticated B03 event stream for one global Task Attempt identity."""

    durable = True
    authority_ref = "workbench.web-attempt.b03.v2"

    def __init__(
        self,
        *,
        store: TaskExecutionStore,
        execution_id: str,
        _domain_authority: _WebAttemptDomainAuthority,
        max_cas_retries: int = 16,
    ) -> None:
        if type(store) is not TaskExecutionStore:
            raise TypeError("web Attempt repository requires the exact B03 store")
        if type(_domain_authority) is not _WebAttemptDomainAuthority:
            raise PermissionError("web Attempt repository lacks its writer capability")
        if not execution_id or max_cas_retries < 1:
            raise ValueError("web Attempt repository configuration is invalid")
        if (
            _domain_authority.execution_id != execution_id
            or _domain_authority.root_binding_sha256
            != _web_store_root_binding_sha256(store, execution_id)
        ):
            raise PermissionError(
                "web Attempt repository writer belongs to another root or Task"
            )
        self.store = store
        self.execution_id = execution_id
        self._domain_authority = _domain_authority
        self.test_only = ".test-writer:" in _domain_authority.authority_ref
        self._max_cas_retries = max_cas_retries
        self._lock = threading.RLock()

    @staticmethod
    def _key(execution_id: str, attempt_ref: str) -> tuple[str, str]:
        return execution_id, attempt_ref

    def _fold(self) -> tuple[int, int, dict[tuple[str, str], WebToolAttemptRecord]]:
        if (
            self._domain_authority.execution_id != self.execution_id
            or self._domain_authority.root_binding_sha256
            != _web_store_root_binding_sha256(self.store, self.execution_id)
        ):
            raise WebToolAttemptConflictError(
                "web Attempt repository authority binding changed"
            )
        transactions = self.store.read_transactions(self.execution_id)
        records: dict[tuple[str, str], WebToolAttemptRecord] = {}
        for transaction in transactions:
            for event in transaction.events:
                if event.event_type != WEB_ATTEMPT_SNAPSHOT_EVENT:
                    continue
                try:
                    fact = _parse_b12_web_attempt_fact(event.payload)
                except (ValidationError, ValueError) as error:
                    raise WebToolAttemptConflictError(
                        "web Attempt fact is not canonical"
                    ) from error
                fact.verify_writer(self._domain_authority)
                if (
                    event.task_execution_id != self.execution_id
                    or fact.execution_id != self.execution_id
                ):
                    raise WebToolAttemptConflictError(
                        "web Attempt event belongs to another execution"
                    )
                key = self._key(fact.execution_id, fact.attempt_ref)
                current = records.get(key)
                records[key] = _apply_b12_web_attempt_fact(current, fact)
        head = transactions[-1]
        return head.sequence, head.generation, records

    def read(
        self,
        execution_id: str,
        descriptor_ref: str,
        attempt_ref: str,
    ) -> WebToolAttemptRecord | None:
        if execution_id != self.execution_id:
            raise WebToolAttemptConflictError(
                "web Attempt belongs to another B03 task ledger"
            )
        with self._lock:
            _sequence, _generation, records = self._fold()
            record = records.get(self._key(execution_id, attempt_ref))
        if record is not None and record.descriptor_ref != descriptor_ref:
            raise WebToolAttemptConflictError(
                "web Attempt descriptor conflicts with its frozen payload"
            )
        return record

    def _commit_fact(
        self,
        *,
        fact: _B12WebToolAttemptFact,
        expected_sequence: int,
        expected_generation: int,
    ) -> None:
        event = LedgerEvent.create(
            event_id=_stable_ref(
                "b12-web-attempt-event",
                self.execution_id,
                fact.attempt_ref,
                fact.record.record_revision,
                fact.record.record_sha256,
            ),
            event_type=WEB_ATTEMPT_SNAPSHOT_EVENT,
            payload=fact.model_dump(mode="json"),
            task_execution_id=self.execution_id,
            occurred_at_unix_ms=fact.record.updated_at_unix_ms,
            artifact_refs=(),
        )
        self.store.commit(
            self.execution_id,
            (event,),
            expected_sequence=expected_sequence,
            expected_generation=expected_generation,
            idempotency_key=_stable_ref(
                "b12-web-attempt-command",
                self.execution_id,
                fact.attempt_ref,
                fact.record.record_revision,
                fact.record.record_sha256,
            ),
            committed_at_unix_ms=fact.record.updated_at_unix_ms,
        )

    def _create_if_absent_b12(
        self,
        record: WebToolAttemptRecord,
    ) -> WebToolClaimDecision:
        _validate_b12_initial_web_attempt(record)
        if record.execution_id != self.execution_id:
            raise WebToolAttemptConflictError(
                "web Attempt belongs to another B03 task ledger"
            )
        key = self._key(record.execution_id, record.attempt_ref)
        for _attempt in range(self._max_cas_retries):
            sequence, generation, records = self._fold()
            current = records.get(key)
            if current is not None:
                self._validate_request_binding(
                    current,
                    descriptor_ref=record.descriptor_ref,
                    request_sha256=record.request_sha256,
                )
                return WebToolClaimDecision(current, False)
            fact = _B12WebToolAttemptSnapshotFact.create_signed(
                authority=self._domain_authority,
                transition_kind=WebAttemptTransitionKind.INITIAL_CLAIMED,
                expected_record_sha256=None,
                record=record,
            )
            try:
                self._commit_fact(
                    fact=fact,
                    expected_sequence=sequence,
                    expected_generation=generation,
                )
                return WebToolClaimDecision(record, True)
            except (LedgerConflictError, IdempotencyConflictError):
                continue
        raise WebToolAttemptConflictError(
            "web Attempt initial claim could not win the B03 CAS"
        )

    def _cas_b12(
        self,
        *,
        expected: WebToolAttemptRecord,
        replacement: WebToolAttemptRecord,
        transition_kind: WebAttemptTransitionKind,
    ) -> tuple[WebToolAttemptRecord, bool]:
        key = self._key(replacement.execution_id, replacement.attempt_ref)
        for _attempt in range(self._max_cas_retries):
            sequence, generation, records = self._fold()
            current = records.get(key)
            # Equality only means a prior writer already committed this value.  It
            # never transfers that writer's physical-I/O ownership to this caller.
            if current == replacement:
                return current, False
            if current is None:
                raise WebToolAttemptConflictError("web Attempt claim is missing")
            if current.record_sha256 != expected.record_sha256:
                return current, False
            _validate_b12_web_attempt_transition(current, replacement, transition_kind)
            fact: _B12WebToolAttemptFact
            if transition_kind is WebAttemptTransitionKind.RETRY_CLAIMED:
                fact = _B12WebToolAttemptSnapshotFact.create_signed(
                    authority=self._domain_authority,
                    transition_kind=transition_kind,
                    expected_record_sha256=expected.record_sha256,
                    record=replacement,
                )
            else:
                fact = _B12WebToolAttemptDeltaFact.create_signed(
                    authority=self._domain_authority,
                    transition_kind=transition_kind,
                    current=current,
                    replacement=replacement,
                )
            try:
                self._commit_fact(
                    fact=fact,
                    expected_sequence=sequence,
                    expected_generation=generation,
                )
                return replacement, True
            except (LedgerConflictError, IdempotencyConflictError):
                continue
        raise WebToolAttemptConflictError("web Attempt update could not win the B03 CAS")


def _validate_b12_initial_web_attempt(record: WebToolAttemptRecord) -> None:
    claim = record.active_claim
    if (
        record.phase is not WebToolAttemptPhase.CLAIMED
        or record.claim_generation != 1
        or claim is None
        or claim.claim_generation != 1
        or claim.backend_ref != record.descriptor_ref
        or claim.issued_at_unix_ms != record.updated_at_unix_ms
        or record.physical_subcalls
        or record.recovery_evidence
        or record.cumulative_measurement is not None
        or record.backend_execution_receipt is not None
        or record.outcome is not None
        or record.record_revision != 1
    ):
        raise WebToolAttemptConflictError(
            "web Attempt first fact is not a complete generation-1 claim"
        )


def _validate_b12_web_attempt_transition(
    current: WebToolAttemptRecord,
    replacement: WebToolAttemptRecord,
    transition_kind: WebAttemptTransitionKind,
) -> None:
    for field in ("execution_id", "descriptor_ref", "attempt_ref", "request_sha256"):
        if getattr(current, field) != getattr(replacement, field):
            raise WebToolAttemptConflictError("web Attempt frozen payload changed")
    if replacement.record_revision != current.record_revision + 1:
        raise WebToolAttemptConflictError("web Attempt revision is not contiguous")
    if transition_kind is WebAttemptTransitionKind.SUBCALL_STARTED:
        if (
            current.phase is not WebToolAttemptPhase.CLAIMED
            or replacement.phase is not WebToolAttemptPhase.CLAIMED
            or replacement.active_claim != current.active_claim
            or replacement.claim_generation != current.claim_generation
            or replacement.physical_subcalls[:-1] != current.physical_subcalls
            or len(replacement.physical_subcalls) != len(current.physical_subcalls) + 1
            or replacement.physical_subcalls[-1].state
            is not WebPhysicalSubcallState.ACTIVE
            or replacement.recovery_evidence != current.recovery_evidence
        ):
            raise WebToolAttemptConflictError("web subcall start transition is invalid")
        return
    if transition_kind is WebAttemptTransitionKind.SUBCALL_COMPLETED:
        if (
            current.phase is not WebToolAttemptPhase.CLAIMED
            or replacement.phase is not WebToolAttemptPhase.CLAIMED
            or replacement.active_claim != current.active_claim
            or replacement.claim_generation != current.claim_generation
            or len(replacement.physical_subcalls) != len(current.physical_subcalls)
            or replacement.recovery_evidence != current.recovery_evidence
        ):
            raise WebToolAttemptConflictError("web subcall completion transition is invalid")
        changed = [
            (before, after)
            for before, after in zip(
                current.physical_subcalls,
                replacement.physical_subcalls,
                strict=True,
            )
            if before != after
        ]
        if (
            len(changed) != 1
            or changed[0][0].state is not WebPhysicalSubcallState.ACTIVE
            or changed[0][1].state is not WebPhysicalSubcallState.COMPLETED
            or changed[0][0].subcall_ref != changed[0][1].subcall_ref
        ):
            raise WebToolAttemptConflictError("web subcall completion is not exact")
        return
    if transition_kind is WebAttemptTransitionKind.CLAIM_RECOVERED:
        claim = current.active_claim
        if (
            current.phase is not WebToolAttemptPhase.CLAIMED
            or replacement.phase is not WebToolAttemptPhase.OUTCOME_UNKNOWN
            or claim is None
            or replacement.active_claim is not None
            or replacement.claim_generation != current.claim_generation
            or len(replacement.recovery_evidence) != len(current.recovery_evidence) + 1
            or replacement.recovery_evidence[:-1] != current.recovery_evidence
            or replacement.recovery_evidence[-1].claim_ref != claim.claim_ref
            or len(replacement.physical_subcalls) != len(current.physical_subcalls)
        ):
            raise WebToolAttemptConflictError("web claim recovery transition is invalid")
        for before, after in zip(
            current.physical_subcalls,
            replacement.physical_subcalls,
            strict=True,
        ):
            if before.state is WebPhysicalSubcallState.ACTIVE:
                if (
                    after.state is not WebPhysicalSubcallState.OUTCOME_UNKNOWN
                    or before.subcall_ref != after.subcall_ref
                ):
                    raise WebToolAttemptConflictError(
                        "web active subcall was not retained as unknown"
                    )
            elif before != after:
                raise WebToolAttemptConflictError("closed web subcall history changed")
        return
    if transition_kind is WebAttemptTransitionKind.RETRY_CLAIMED:
        if (
            current.phase is not WebToolAttemptPhase.OUTCOME_UNKNOWN
            or replacement.phase is not WebToolAttemptPhase.CLAIMED
            or replacement.active_claim is None
            or replacement.claim_generation != current.claim_generation + 1
            or replacement.active_claim.claim_generation
            != replacement.claim_generation
            or replacement.physical_subcalls != current.physical_subcalls
            or replacement.recovery_evidence != current.recovery_evidence
        ):
            raise WebToolAttemptConflictError("web retry claim transition is invalid")
        return
    if transition_kind is WebAttemptTransitionKind.OUTCOME_COMMITTED:
        if (
            current.phase is not WebToolAttemptPhase.CLAIMED
            or replacement.phase is not WebToolAttemptPhase.COMMITTED
            or current.active_claim is None
            or replacement.active_claim is not None
            or replacement.claim_generation != current.claim_generation
            or replacement.physical_subcalls != current.physical_subcalls
            or replacement.recovery_evidence != current.recovery_evidence
            or replacement.outcome is None
            or replacement.backend_execution_receipt is None
        ):
            raise WebToolAttemptConflictError("web outcome commit transition is invalid")
        receipt = replacement.backend_execution_receipt
        if (
            receipt.claim_ref != current.active_claim.claim_ref
            or receipt.owner_epoch != current.active_claim.owner_epoch
        ):
            raise WebToolAttemptConflictError("web outcome used a foreign claim")
        return
    raise WebToolAttemptConflictError("web Attempt transition is unsupported")


class _B12WebFinalizationAuthority:
    """Exact same-root verifier consumed by the B14 finalization barrier."""

    __slots__ = (
        "_authority",
        "_sealed",
        "_store",
        "authority_ref",
        "canonical_data_root_sha256",
        "execution_id",
    )

    def __init__(
        self,
        *,
        store: TaskExecutionStore,
        execution_id: str,
        authority: _WebAttemptDomainAuthority,
    ) -> None:
        object.__setattr__(self, "_sealed", False)
        if (
            type(store) is not TaskExecutionStore
            or type(authority) is not _WebAttemptDomainAuthority
            or authority.domain != "production"
            or authority.execution_id != execution_id
            or authority.root_binding_sha256
            != _web_store_root_binding_sha256(store, execution_id)
        ):
            raise ToolGatewayDormantError(
                "web finalization authority lacks its production Task writer"
            )
        self._store = store
        self._authority = authority
        self.execution_id = execution_id
        self.authority_ref = authority.authority_ref
        self.canonical_data_root_sha256 = canonical_sha256(
            {"canonical_data_root": str(store.data_root)}
        )
        object.__setattr__(self, "_sealed", True)

    def __setattr__(self, name, value):
        if getattr(self, "_sealed", False):
            del name, value
            raise TypeError("web finalization authority is immutable")
        object.__setattr__(self, name, value)

    def __copy__(self):
        raise TypeError("web finalization authority cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("web finalization authority cannot be copied")

    def __reduce__(self):
        raise TypeError("web finalization authority cannot be serialized")

    def verify_snapshot_fact(self, fact: _B12WebToolAttemptFact) -> bool:
        if not isinstance(
            fact,
            (_B12WebToolAttemptSnapshotFact, _B12WebToolAttemptDeltaFact),
        ):
            return False
        try:
            if (
                fact.execution_id != self.execution_id
                or fact.authority_ref != self.authority_ref
                or self._authority.root_binding_sha256
                != _web_store_root_binding_sha256(
                    self._store,
                    self.execution_id,
                )
            ):
                return False
            fact.verify_writer(self._authority)
            return True
        except Exception:
            return False


class _WebSubcallMeasurementRecorder:
    """Mutable adapter whose every mutation is first committed to B03."""

    def __init__(
        self,
        *,
        repository: WebToolAttemptRepository,
        record: WebToolAttemptRecord,
        clock: Callable[[], int],
    ) -> None:
        if record.active_claim is None:
            raise WebToolAttemptConflictError("web measurement recorder lacks a claim")
        self._repository = repository
        self._record = record
        self._clock = clock

    @property
    def record(self) -> WebToolAttemptRecord:
        return self._record

    def begin_provider_call(self, provider_ref: str) -> str:
        return self._begin(
            kind=WebPhysicalSubcallKind.SEARCH_PROVIDER,
            target_identity_ref=f"provider:{provider_ref}",
        )

    def complete_provider_call(
        self,
        subcall_ref: str,
        *,
        elapsed_ms: int,
        success: bool,
        error_code: str | None,
    ) -> None:
        self._complete(
            subcall_ref,
            elapsed_ms=elapsed_ms,
            success=success,
            error_code=error_code,
            transfer_payload_bytes=None,
            decompressed_bytes=None,
        )

    def begin_page_get(self, source_identity_ref: str, redirect_index: int) -> str:
        return self._begin(
            kind=WebPhysicalSubcallKind.PAGE_GET,
            target_identity_ref=_stable_ref(
                "web-page-target",
                source_identity_ref,
                redirect_index,
            ),
        )

    def begin_dns_resolution(self, hostname: str, port: int) -> str:
        return self._begin(
            kind=WebPhysicalSubcallKind.DNS_RESOLUTION,
            target_identity_ref=_stable_ref(
                "web-dns-target",
                hostname,
                port,
            ),
        )

    def begin_robots_policy(self, normalized_url: str) -> str:
        return self._begin(
            kind=WebPhysicalSubcallKind.ROBOTS_POLICY,
            target_identity_ref=_stable_ref(
                "web-robots-target",
                normalized_url,
            ),
        )

    def begin_search_page_get(
        self,
        source_identity_ref: str,
        request_index: int,
    ) -> str:
        return self._begin(
            kind=WebPhysicalSubcallKind.SEARCH_PAGE_GET,
            target_identity_ref=_stable_ref(
                "web-search-page-target",
                source_identity_ref,
                request_index,
            ),
        )

    def complete_page_get(
        self,
        subcall_ref: str,
        *,
        elapsed_ms: int,
        success: bool,
        error_code: str | None,
        transfer_payload_bytes: int | None,
        decompressed_bytes: int | None,
    ) -> None:
        self._complete(
            subcall_ref,
            elapsed_ms=elapsed_ms,
            success=success,
            error_code=error_code,
            transfer_payload_bytes=transfer_payload_bytes,
            decompressed_bytes=decompressed_bytes,
        )

    def complete_open_policy_call(
        self,
        subcall_ref: str,
        *,
        elapsed_ms: int,
        success: bool,
        error_code: str | None,
        transfer_payload_bytes: int | None = None,
        decompressed_bytes: int | None = None,
    ) -> None:
        self._complete(
            subcall_ref,
            elapsed_ms=elapsed_ms,
            success=success,
            error_code=error_code,
            transfer_payload_bytes=transfer_payload_bytes,
            decompressed_bytes=decompressed_bytes,
        )

    def _begin(
        self,
        *,
        kind: WebPhysicalSubcallKind,
        target_identity_ref: str,
    ) -> str:
        claim = self._record.active_claim
        if claim is None:
            raise WebToolAttemptConflictError("web subcall began without a claim")
        self._record, subcall_ref = self._repository.begin_subcall(
            record=self._record,
            claim_ref=claim.claim_ref,
            kind=kind,
            target_identity_ref=target_identity_ref,
            started_at_unix_ms=self._clock(),
        )
        return subcall_ref

    def _complete(
        self,
        subcall_ref: str,
        *,
        elapsed_ms: int,
        success: bool,
        error_code: str | None,
        transfer_payload_bytes: int | None,
        decompressed_bytes: int | None,
    ) -> None:
        claim = self._record.active_claim
        if claim is None:
            raise WebToolAttemptConflictError("web subcall completed without a claim")
        self._record = self._repository.complete_subcall(
            record=self._record,
            claim_ref=claim.claim_ref,
            subcall_ref=subcall_ref,
            completed_at_unix_ms=self._clock(),
            wall_time_ms=max(0, elapsed_ms),
            success=success,
            error_code=error_code,
            transfer_payload_bytes=transfer_payload_bytes,
            decompressed_bytes=decompressed_bytes,
        )


_LIVE_WEB_CLAIM_LOCK = threading.RLock()
_LIVE_WEB_CLAIMS: dict[tuple[str, str, str, str], object] = {}


def _live_web_claim_key(
    repository: WebToolAttemptRepository,
    record: WebToolAttemptRecord,
) -> tuple[str, str, str, str]:
    claim = record.active_claim
    if claim is None:
        raise WebToolAttemptConflictError("web Attempt lacks its live claim")
    return (
        repository.authority_ref,
        record.execution_id,
        record.attempt_ref,
        claim.claim_ref,
    )


def _register_live_web_claim(
    repository: WebToolAttemptRepository,
    record: WebToolAttemptRecord,
) -> tuple[tuple[str, str, str, str], object]:
    key = _live_web_claim_key(repository, record)
    token = object()
    with _LIVE_WEB_CLAIM_LOCK:
        if key in _LIVE_WEB_CLAIMS:
            raise WebToolAttemptConflictError(
                "web Attempt physical execution is already live"
            )
        _LIVE_WEB_CLAIMS[key] = token
    return key, token


def _release_live_web_claim(
    registration: tuple[tuple[str, str, str, str], object],
) -> None:
    key, token = registration
    with _LIVE_WEB_CLAIM_LOCK:
        if _LIVE_WEB_CLAIMS.get(key) is token:
            del _LIVE_WEB_CLAIMS[key]


def _is_live_web_claim(
    repository: WebToolAttemptRepository,
    record: WebToolAttemptRecord,
) -> bool:
    key = _live_web_claim_key(repository, record)
    with _LIVE_WEB_CLAIM_LOCK:
        return key in _LIVE_WEB_CLAIMS


def _web_logical_outcome_bytes(values: Mapping[str, Any]) -> int:
    # The existing B12 recovery outcome is a logical record, not an ArtifactRef.
    facts = {
        name: (
            value.model_dump(mode="json")
            if isinstance(value, WorkbenchV2Contract)
            else value.value if isinstance(value, StrEnum) else value
        )
        for name, value in values.items()
        if name not in _WEB_OUTCOME_MEASUREMENT_FIELDS
    }
    metadata_bytes = len(canonical_json_bytes({**facts, "payload": None})) - len(b"null")
    if metadata_bytes > _WEB_MAX_LOGICAL_OUTCOME_METADATA_BYTES:
        raise WebToolAttemptConflictError("web logical outcome metadata exceeds its byte bound")
    return len(canonical_json_bytes(facts))


def _build_web_cumulative_measurement(
    record: WebToolAttemptRecord,
    *,
    artifact_bytes: int,
    measured_at_unix_ms: int,
    measurement_method_ref: str = _WEB_MEASUREMENT_METHOD_V3,
    database_write_bytes: int = 0,
) -> WebCumulativeMeasurementReceipt:
    if measurement_method_ref not in {
        _WEB_MEASUREMENT_METHOD_V2,
        _WEB_MEASUREMENT_METHOD_V3,
        _WEB_MEASUREMENT_METHOD_V4,
    }:
        raise ValueError("web measurement method is unsupported")
    if (
        measurement_method_ref == _WEB_MEASUREMENT_METHOD_V4 and artifact_bytes != 0
        or measurement_method_ref != _WEB_MEASUREMENT_METHOD_V4 and database_write_bytes != 0
    ):
        raise ValueError("web measurement bytes do not match their method")
    subcalls = record.physical_subcalls
    search_queries = sum(
        item.kind
        in {
            WebPhysicalSubcallKind.SEARCH_PROVIDER,
            WebPhysicalSubcallKind.SEARCH_PAGE_GET,
        }
        for item in subcalls
    )
    page_reads = sum(
        item.kind
        in {
            WebPhysicalSubcallKind.SEARCH_PAGE_GET,
            WebPhysicalSubcallKind.PAGE_GET,
        }
        for item in subcalls
    )
    all_times_known = all(
        item.state is WebPhysicalSubcallState.COMPLETED
        and item.wall_time_ms is not None
        and item.active_time_ms is not None
        for item in subcalls
    )
    wall = (
        BudgetMeasurement.known(sum(item.wall_time_ms or 0 for item in subcalls))
        if all_times_known
        else BudgetMeasurement.unknown()
    )
    active = (
        BudgetMeasurement.known(sum(item.active_time_ms or 0 for item in subcalls))
        if all_times_known
        else BudgetMeasurement.unknown()
    )
    byte_subcall_kinds = {
        WebPhysicalSubcallKind.SEARCH_PAGE_GET,
        WebPhysicalSubcallKind.PAGE_GET,
    }
    if measurement_method_ref != _WEB_MEASUREMENT_METHOD_V2:
        byte_subcall_kinds.add(WebPhysicalSubcallKind.ROBOTS_POLICY)
    byte_subcalls = tuple(
        item
        for item in subcalls
        if item.kind in byte_subcall_kinds
    )
    transfer_known = all(
        item.state is WebPhysicalSubcallState.COMPLETED
        and item.transfer_payload_bytes is not None
        and item.decompressed_bytes is not None
        for item in byte_subcalls
    )
    transfer = (
        BudgetMeasurement.known(
            sum(item.transfer_payload_bytes or 0 for item in byte_subcalls)
        )
        if transfer_known
        else BudgetMeasurement.unknown()
    )
    decompressed = (
        BudgetMeasurement.known(
            sum(item.decompressed_bytes or 0 for item in byte_subcalls)
        )
        if transfer_known
        else BudgetMeasurement.unknown()
    )
    usage = MeasuredBudgetVector.known_zero(
        tool_cost_units=len(subcalls),
        search_queries=search_queries,
        page_reads=page_reads,
        site_rate_units=len(subcalls),
        tool_retries=max(0, record.claim_generation - 1),
        artifact_bytes=artifact_bytes,
        database_write_bytes=database_write_bytes,
    ).model_copy(
        update={
            "wall_time_ms": wall,
            "active_time_ms": active,
        }
    )
    refs = tuple(item.subcall_ref for item in subcalls)
    digests = tuple(item.receipt_sha256 for item in subcalls)
    set_sha256 = canonical_tool_sha256(list(zip(refs, digests, strict=True)))
    receipt_ref_parts: tuple[object, ...] = (
        record.execution_id,
        record.attempt_ref,
        record.claim_generation,
        set_sha256,
        canonical_tool_sha256(usage),
    )
    if measurement_method_ref != _WEB_MEASUREMENT_METHOD_V2:
        receipt_ref_parts += (measurement_method_ref,)
    receipt_ref = _stable_ref(
        "web-cumulative-measurement",
        *receipt_ref_parts,
    )
    return WebCumulativeMeasurementReceipt.create(
        attempt_ref=record.attempt_ref,
        claim_generation=record.claim_generation,
        physical_subcall_refs=refs,
        physical_subcall_receipt_sha256s=digests,
        physical_subcall_set_sha256=set_sha256,
        cumulative_usage=usage,
        transfer_payload_bytes=transfer,
        decompressed_bytes=decompressed,
        measured_at_unix_ms=measured_at_unix_ms,
        receipt_ref=receipt_ref,
    )


def _build_web_backend_dispatch_capability_issuer():
    issuer = object()

    class WebBackendDispatchCapability:
        __slots__ = ("authority", "backend", "domain", "gateway")

        def __init__(
            self,
            *,
            domain: Literal["gateway"],
            backend: object,
            authority: object | None,
            gateway: object | None,
            _issuer: object,
        ) -> None:
            if _issuer is not issuer:
                raise PermissionError("web backend dispatch issuer is not trusted")
            object.__setattr__(self, "domain", domain)
            object.__setattr__(self, "backend", backend)
            object.__setattr__(self, "authority", authority)
            object.__setattr__(self, "gateway", gateway)

        def __setattr__(self, name, value):
            del name, value
            raise TypeError("web backend dispatch capability is immutable")

        def __copy__(self):
            raise TypeError("web backend dispatch capability cannot be copied")

        def __deepcopy__(self, memo):
            del memo
            raise TypeError("web backend dispatch capability cannot be copied")

        def __reduce__(self):
            raise TypeError("web backend dispatch capability cannot be serialized")

    def issue(
        *,
        domain: Literal["gateway"],
        backend: object,
        authority: object | None,
        gateway: object | None,
    ) -> WebBackendDispatchCapability:
        return WebBackendDispatchCapability(
            domain=domain,
            backend=backend,
            authority=authority,
            gateway=gateway,
            _issuer=issuer,
        )

    return WebBackendDispatchCapability, issue


(
    _WebBackendDispatchCapability,
    _issue_web_backend_dispatch_capability,
) = _build_web_backend_dispatch_capability_issuer()


def _system_clock_ms() -> int:
    return time.time_ns() // 1_000_000


def _web_backend_direct_dispatch_allowed(backend: object) -> bool:
    del backend
    return False


class WebToolExecutionBackend:
    """B09 query/execute/reconcile adapter for one frozen common web tool."""

    def __init__(
        self,
        *,
        descriptor_ref: str,
        repository: WebToolAttemptRepository,
        search_service: WebSearchService | None = None,
        open_service: WebOpenService | None = None,
        clock: Callable[[], int] | None = None,
        fault_injector: Callable[[str], None] | None = None,
    ) -> None:
        if descriptor_ref not in {WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF}:
            raise ValueError("unknown managed web descriptor")
        if type(self) is not WebToolExecutionBackend:
            raise ToolGatewayDormantError("web backend subclass is not trusted")
        if (
            type(repository) is not B03DurableWebToolAttemptRepository
            or repository.test_only
        ):
            raise ToolGatewayDormantError(
                "production web backend requires the canonical B03 web Attempt repository"
            )
        if descriptor_ref == WEB_SEARCH_DESCRIPTOR_REF and search_service is None:
            raise ToolGatewayDormantError("web.search service is not composed")
        if descriptor_ref == WEB_OPEN_DESCRIPTOR_REF and open_service is None:
            raise ToolGatewayDormantError("web.open service is not composed")
        self.descriptor_ref = descriptor_ref
        self._repository = repository
        self._search_service = search_service
        self._open_service = open_service
        self._clock = _system_clock_ms if clock is None else clock
        self._fault_injector = fault_injector
        self._owner_epoch = _stable_ref(
            "web-backend-owner",
            descriptor_ref,
            secrets.token_hex(32),
        )
        self._runtime_identity_authority: WebRuntimeManagementAuthority | None = None
        self._composition_sha256: str | None = None

    def query(
        self,
        request: ToolBackendRequest,
        *,
        context: ToolBackendExecutionContext,
    ) -> ToolBackendOutcome | None:
        del request, context
        raise ToolGatewayDormantError(
            "production web backend is callable only through its exact B09 gateway"
        )

    def _query_impl(
        self,
        request: ToolBackendRequest,
        *,
        context: ToolBackendExecutionContext,
        _dispatch_capability: _WebBackendDispatchCapability,
    ) -> ToolBackendOutcome | None:
        context.assert_request(request)
        self._verify_dispatch_capability(_dispatch_capability)
        self._validate_request(request)
        record = self._repository.read(
            request.execution_id,
            self.descriptor_ref,
            request.attempt_ref,
        )
        if record is None:
            return None
        validated = self._validated_record(request, record)
        return (
            validated.outcome
            if validated.phase is WebToolAttemptPhase.COMMITTED
            else None
        )

    def execute(
        self,
        request: ToolBackendRequest,
        *,
        context: ToolBackendExecutionContext,
    ) -> ToolBackendOutcome:
        del request, context
        raise ToolGatewayDormantError(
            "production web backend is callable only through its exact B09 gateway"
        )

    def _execute_impl(
        self,
        request: ToolBackendRequest,
        *,
        context: ToolBackendExecutionContext,
        _dispatch_capability: _WebBackendDispatchCapability,
    ) -> ToolBackendOutcome:
        context.assert_request(request)
        self._verify_dispatch_capability(_dispatch_capability)
        self._validate_request(request)
        started = self._clock()
        decision = self._repository.claim_initial(
            request.execution_id,
            self.descriptor_ref,
            request.attempt_ref,
            request.request_sha256,
            started,
            owner_epoch=self._owner_epoch,
            lease_duration_ms=_web_claim_lease_duration_ms(
                context.remaining_timeout_ms()
            ),
        )
        record = self._validated_record(request, decision.record)
        if record.phase is WebToolAttemptPhase.COMMITTED:
            assert record.outcome is not None
            return record.outcome
        if not decision.owns_claim:
            raise WebToolAttemptConflictError(
                "web Attempt physical execution is already claimed"
            )
        return self._execute_claimed(
            request,
            record=record,
            control=context.execution_control(),
            _dispatch_capability=_dispatch_capability,
        )

    def reconcile(
        self,
        request: ToolBackendRequest,
        *,
        context: ToolBackendExecutionContext,
    ) -> ToolBackendOutcome | None:
        """Restore only the outcome receipt produced by the original claim."""

        del request, context
        raise ToolGatewayDormantError(
            "production web backend is callable only through its exact B09 gateway"
        )

    def _reconcile_impl(
        self,
        request: ToolBackendRequest,
        *,
        context: ToolBackendExecutionContext,
        _dispatch_capability: _WebBackendDispatchCapability,
    ) -> ToolBackendOutcome | None:
        """Gateway-authorized reconciliation implementation."""

        context.assert_request(request)
        self._verify_dispatch_capability(_dispatch_capability)
        self._validate_request(request)
        record = self._repository.read(
            request.execution_id,
            self.descriptor_ref,
            request.attempt_ref,
        )
        if record is None:
            return None
        record = self._validated_record(request, record)
        if record.phase is WebToolAttemptPhase.COMMITTED:
            assert record.outcome is not None
            return record.outcome
        now = self._clock()
        if record.phase is WebToolAttemptPhase.CLAIMED:
            if _is_live_web_claim(self._repository, record):
                return None
            if (
                self.descriptor_ref == WEB_OPEN_DESCRIPTOR_REF
                and self._open_service is not None
                and not self._open_service.reconcile_managed_workers()
            ):
                return None
            record = self._repository.mark_outcome_unknown(
                record=record,
                observed_at_unix_ms=now,
            )
            record = self._validated_record(request, record)
        if record.phase is WebToolAttemptPhase.COMMITTED:
            assert record.outcome is not None
            return record.outcome
        if record.phase is not WebToolAttemptPhase.OUTCOME_UNKNOWN:
            return None
        return None

    def _execute_claimed(
        self,
        request: ToolBackendRequest,
        *,
        record: WebToolAttemptRecord,
        control: ToolExecutionControl,
        _dispatch_capability: _WebBackendDispatchCapability,
    ) -> ToolBackendOutcome:
        control.assert_request(request)
        self._verify_dispatch_capability(_dispatch_capability)
        claim = record.active_claim
        if claim is None:
            raise WebToolAttemptConflictError("web Attempt lacks its physical claim")
        live_registration = _register_live_web_claim(self._repository, record)
        try:
            recorder = _WebSubcallMeasurementRecorder(
                repository=self._repository,
                record=record,
                clock=self._clock,
            )
            try:
                control.raise_if_cancelled()
                if self.descriptor_ref == WEB_SEARCH_DESCRIPTOR_REF:
                    payload_spec = self._execute_search(
                        request,
                        recorder=recorder,
                        control=control,
                        _dispatch_capability=_dispatch_capability,
                    )
                else:
                    payload_spec = self._execute_open(
                        request,
                        recorder=recorder,
                        control=control,
                        _dispatch_capability=_dispatch_capability,
                    )
            except ToolExecutionCancelled:
                payload_spec = self._failure_spec(
                    request,
                    code=ToolExecutionCancelled.code,
                    state=ToolAttemptState.CANCELLED,
                )
            outcome, measurement = self._materialize_outcome(
                request,
                record=recorder.record,
                **payload_spec,
            )
            if self._fault_injector is not None:
                self._fault_injector("after_physical_io_before_outcome_commit")
            committed = self._repository.commit_outcome(
                record=recorder.record,
                claim_ref=claim.claim_ref,
                outcome=outcome,
                measurement=measurement,
                committed_at_unix_ms=self._clock(),
            )
            if self._fault_injector is not None:
                self._fault_injector("after_outcome_commit_before_return")
            validated = self._validated_record(request, committed)
            if validated.outcome is None:
                raise WebToolAttemptConflictError(
                    "web Attempt outcome was not committed"
                )
            return validated.outcome
        finally:
            _release_live_web_claim(live_registration)

    def _verify_dispatch_capability(
        self,
        capability: _WebBackendDispatchCapability,
    ) -> None:
        if type(capability) is not _WebBackendDispatchCapability:
            raise ToolGatewayDormantError(
                "web backend lacks an exact dispatch capability"
            )
        authority = self._runtime_identity_authority
        verifier = getattr(authority, "_verify_backend_dispatch_capability", None)
        if (
            type(self)
            is not WebToolExecutionBackend
            or capability.domain != "gateway"
            or capability.authority is not authority
            or not callable(verifier)
            or verifier(capability=capability, backend=self) is not True
        ):
            raise ToolGatewayDormantError(
                "production web backend dispatch capability is foreign"
            )

    def _validate_request(self, request: ToolBackendRequest) -> None:
        if request.descriptor_ref != self.descriptor_ref:
            raise ValueError("web backend received a foreign descriptor")

    def _validated_record(
        self,
        request: ToolBackendRequest,
        record: WebToolAttemptRecord,
    ) -> WebToolAttemptRecord:
        if record.request_sha256 != request.request_sha256:
            raise WebToolAttemptConflictError(
                "web Attempt request digest conflict"
            )
        if (
            record.execution_id != request.execution_id
            or record.descriptor_ref != self.descriptor_ref
            or record.attempt_ref != request.attempt_ref
        ):
            raise WebToolAttemptConflictError(
                "web Attempt repository returned a foreign outcome"
            )
        if record.outcome is not None and record.outcome.attempt_ref != request.attempt_ref:
            raise WebToolAttemptConflictError(
                "web Attempt repository returned a foreign outcome"
            )
        if record.phase is WebToolAttemptPhase.COMMITTED:
            outcome = record.outcome
            measurement = record.cumulative_measurement
            execution_receipt = record.backend_execution_receipt
            assert outcome is not None
            assert measurement is not None
            assert execution_receipt is not None
            provenance = outcome.measurement_provenance
            measurement_method_ref = (
                provenance[0].method_ref
                if len(provenance) == 1
                else ""
            )
            if measurement_method_ref not in {
                _WEB_MEASUREMENT_METHOD_V2,
                _WEB_MEASUREMENT_METHOD_V3,
                _WEB_MEASUREMENT_METHOD_V4,
            }:
                raise WebToolAttemptConflictError(
                    "web Attempt measurement method is unsupported"
                )
            encoded = json.dumps(
                outcome.model_dump(mode="json")["payload"],
                ensure_ascii=False,
                sort_keys=True,
                separators=(",", ":"),
                allow_nan=False,
            ).encode("utf-8")
            expected_measurement = _build_web_cumulative_measurement(
                record,
                artifact_bytes=(
                    0 if measurement_method_ref == _WEB_MEASUREMENT_METHOD_V4 else len(encoded)
                ),
                database_write_bytes=(
                    _web_logical_outcome_bytes(outcome.model_dump(mode="json"))
                    if measurement_method_ref == _WEB_MEASUREMENT_METHOD_V4 else 0
                ),
                measured_at_unix_ms=measurement.measured_at_unix_ms,
                measurement_method_ref=measurement_method_ref,
            )
            if (
                expected_measurement != measurement
                or outcome.cumulative_usage != measurement.cumulative_usage
                or len(provenance) != 1
                or provenance[0].source_receipt_ref
                != measurement.receipt_ref
                or provenance[0].source_receipt_sha256
                != measurement.receipt_sha256
                or execution_receipt.measurement_receipt_sha256
                != measurement.receipt_sha256
                or execution_receipt.outcome_sha256 != outcome.outcome_sha256
            ):
                raise WebToolAttemptConflictError(
                    "web Attempt committed evidence failed canonical verification"
                )
        return record

    def _execute_search(
        self,
        request: ToolBackendRequest,
        *,
        recorder: _WebSubcallMeasurementRecorder,
        control: ToolExecutionControl,
        _dispatch_capability: _WebBackendDispatchCapability,
        pages: SearchPages | None = None,
        page_scope: Hashable | None = None,
    ) -> dict[str, Any]:
        control.assert_request(request)
        self._verify_dispatch_capability(_dispatch_capability)
        assert self._search_service is not None
        arguments = request.arguments
        try:
            search_arguments = {
                key: arguments[key]
                for key in ("query", "limit", "region", "safesearch", "time_range")
                if key in arguments
            }
            if "query" not in search_arguments:
                raise WebSearchDeclarationError("query", "invalid_query_text", "web.search requires a query")
            if pages is not None:
                search_arguments.setdefault("limit", SEARCH_FETCH_LIMIT)
            search_request = WebSearchRequest.model_validate(search_arguments)
            intent_value = arguments.get("intent")
            if not isinstance(intent_value, Mapping):
                raise WebSearchDeclarationError("intent", "invalid_intent", "web.search requires a structured research intent")
            purpose = intent_value.get("purpose")
            unknowns = intent_value.get("unknowns")
            if (
                not isinstance(purpose, str)
                or not isinstance(unknowns, Sequence)
                or isinstance(unknowns, (str, bytes))
                or not all(isinstance(item, str) for item in unknowns)
            ):
                raise WebSearchDeclarationError("intent", "invalid_intent", "web.search research intent is invalid")
            cluster = arguments.get("query_cluster")
            prior = arguments.get("prior_source_identity_refs", [])
            if (
                not isinstance(cluster, Sequence)
                or isinstance(cluster, (str, bytes))
                or not all(isinstance(item, str) for item in cluster)
            ):
                raise WebSearchDeclarationError("query_cluster", "cluster_size_invalid", "web.search query cluster is invalid")
            if (
                not isinstance(prior, Sequence)
                or isinstance(prior, (str, bytes))
                or not all(isinstance(item, str) for item in prior)
            ):
                raise WebSearchDeclarationError(
                    "prior_source_identity_refs", "invalid_prior_sources", "web.search prior source identities are invalid"
                )
            intent = WebSearchResearchIntent(
                purpose=purpose,
                unknowns=tuple(unknowns),
            )
            declaration = validate_research_search_declaration(
                query=search_request.query,
                intent=intent,
                query_cluster=tuple(cluster),
                prior_source_identity_refs=tuple(prior),
            )
        except (ValidationError, TypeError, ValueError) as error:
            return self._failure_spec(
                request,
                code="llm.web_search.request_invalid",
                correction=_search_request_correction(error),
            )
        if pages is not None:
            try:
                search_attempt = pages.begin(page_scope, arguments.get("after_miss"))
            except SearchPageNotice as notice:
                return self._failure_spec(request, code=notice.code, feedback=notice.feedback)
        try:
            from ..task_runtime_web import CurrentWebToolBackend
            if type(self) in {WebToolExecutionBackend, CurrentWebToolBackend}:
                raw = _invoke_v2_web_search_service(
                    self._search_service,
                    self._runtime_identity_authority,
                    self,
                    _dispatch_capability,
                    search_request,
                    execution_control=control,
                    measurement_recorder=recorder,
                )
            else:
                raw = self._search_service.search(
                    search_request,
                    execution_control=control,
                    measurement_recorder=recorder,
                )
        except WebSearchError as error:
            completed = self._clock()
            cancelled = error.code == "llm.web_search.cancelled"
            retryable = error.retry_after_ms is not None and error.code in {
                "llm.web_search.busy",
                "llm.web_search.rate_limited",
                "llm.web_search.timeout",
                "llm.web_search.unavailable",
                "llm.web_search.upstream_unavailable",
            }
            return self._failure_spec(
                request,
                code=_stable_search_error_code(error.code),
                state=(
                    ToolAttemptState.CANCELLED
                    if cancelled
                    else ToolAttemptState.FAILED
                ),
                retryable=retryable,
                retry_after_unix_ms=(
                    completed + error.retry_after_ms
                    if error.retry_after_ms is not None
                    else None
                ),
                correction=(
                    _search_correction("query", "provider_query_too_long")
                    if error.code == "llm.web_search.query_too_long"
                    else None
                ),
            )
        except Exception:
            return self._failure_spec(
                request,
                code="llm.web_search.operation_failed",
            )
        try:
            payload = build_research_search_snapshot(
                raw,
                intent=declaration.intent,
                query_cluster=declaration.query_cluster,
                prior_source_identity_refs=(
                    declaration.prior_source_identity_refs
                ),
            )
        except Exception:
            return self._failure_spec(
                request,
                code="llm.web_search.response_invalid",
            )
        if pages is not None:
            control.raise_if_cancelled()
            metadata = {
                key: payload[key]
                for key in ("query", "query_cluster_ref", "backend", "provider", "retrieved_at_unix_ms", "truncated")
            }
            page = pages.first(page_scope, rows=payload["sources"], attempt=search_attempt, metadata=metadata)
            payload = {**_search_page_payload(page), "intent": payload["intent"], "query_cluster": payload["query_cluster"]}
        return _search_success_spec(payload)

    def _execute_open(
        self,
        request: ToolBackendRequest,
        *,
        recorder: _WebSubcallMeasurementRecorder,
        control: ToolExecutionControl,
        _dispatch_capability: _WebBackendDispatchCapability,
    ) -> dict[str, Any]:
        control.assert_request(request)
        self._verify_dispatch_capability(_dispatch_capability)
        assert self._open_service is not None
        url = request.arguments.get("url")
        if not isinstance(url, str):
            return self._failure_spec(
                request,
                code="llm.web_open.url_invalid",
            )
        try:
            normalize_public_url(url)
        except WebPolicyError as error:
            return self._failure_spec(
                request,
                code=_stable_open_error_code(error.code),
            )
        try:
            from ..task_runtime_web import CurrentWebToolBackend
            if type(self) in {WebToolExecutionBackend, CurrentWebToolBackend}:
                result = _invoke_v2_web_open_service(
                    self._open_service,
                    self._runtime_identity_authority,
                    self,
                    _dispatch_capability,
                    WebOpenRequest(url=url),
                    execution_control=control,
                    measurement_recorder=recorder,
                )
            else:
                result = self._open_service.open(
                    WebOpenRequest(url=url),
                    execution_control=control,
                    measurement_recorder=recorder,
                )
            payload = result.canonical_payload()
        except WebWorkerOutcomeUnknownError:
            raise
        except WebPolicyError as error:
            return self._failure_spec(
                request,
                code=_stable_open_error_code(error.code),
                state=(
                    ToolAttemptState.CANCELLED
                    if error.code == "llm.web_open.cancelled"
                    else ToolAttemptState.FAILED
                ),
                retryable=error.retryable,
                retry_after_unix_ms=error.retry_after_unix_ms,
            )
        except Exception:
            return self._failure_spec(
                request,
                code="llm.web_open.operation_failed",
            )
        return {
            "payload": payload,
            "retryable": (
                result.retryable and result.retry_after_unix_ms is not None
            ),
            "retry_after_unix_ms": (
                result.retry_after_unix_ms
                if result.retryable
                and result.retry_after_unix_ms is not None
                else None
            ),
            "state": (
                ToolAttemptState.CANCELLED
                if result.failure_code == "llm.web_open.cancelled"
                else (
                    ToolAttemptState.SUCCEEDED
                    if result.disposition
                    in {
                        WebOpenDisposition.SUCCEEDED,
                        WebOpenDisposition.RESPONSE_TOO_LARGE_BUT_INDEXED,
                        WebOpenDisposition.DYNAMIC_RENDER_REQUIRED,
                    }
                    else ToolAttemptState.FAILED
                )
            ),
            "error_code": (
                _stable_open_error_code(result.failure_code)
                if result.failure_code is not None
                else None
            ),
        }

    def _failure_spec(
        self,
        request: ToolBackendRequest,
        *,
        code: str,
        state: ToolAttemptState = ToolAttemptState.FAILED,
        retryable: bool = False,
        retry_after_unix_ms: int | None = None,
        correction: dict[str, JsonValue] | None = None,
        feedback: str | None = None,
    ) -> dict[str, Any]:
        retryable = retryable and retry_after_unix_ms is not None
        if not retryable:
            retry_after_unix_ms = None
        payload = self._typed_failure_payload(
            request, code=code, retryable=retryable, retry_after_unix_ms=retry_after_unix_ms,
        )
        if correction is not None:
            payload["correction"] = correction
        if feedback is not None:
            payload["feedback"] = feedback
        return {
            "payload": payload,
            "retryable": retryable,
            "retry_after_unix_ms": retry_after_unix_ms,
            "state": state,
            "error_code": code,
        }

    def _materialize_outcome(
        self,
        request: ToolBackendRequest,
        *,
        record: WebToolAttemptRecord,
        payload: JsonValue,
        retryable: bool,
        retry_after_unix_ms: int | None,
        state: ToolAttemptState,
        error_code: str | None,
        measurement_method_ref: str = _WEB_MEASUREMENT_METHOD_V4,
    ) -> tuple[ToolBackendOutcome, WebCumulativeMeasurementReceipt]:
        if any(
            item.state is not WebPhysicalSubcallState.COMPLETED
            for item in record.physical_subcalls
        ):
            raise WebToolAttemptConflictError(
                "web outcome cannot precede physical subcall settlement"
            )
        executed = bool(record.physical_subcalls)
        completed = self._clock()
        business_facts = {
            "schema_version": "1.0",
            "attempt_ref": request.attempt_ref,
            "state": state,
            "disposition": (
                ToolExecutionDisposition.EXECUTED_NO_EFFECT
                if executed
                else ToolExecutionDisposition.NOT_EXECUTED
            ),
            "executed": executed,
            "effect": False,
            "effect_ref": None,
            "outcome_known": True,
            "retryable": retryable,
            "retry_after_unix_ms": retry_after_unix_ms,
            "responsibility_receipt_ref": None,
            "payload": payload,
            "media_type": "application/json",
            "encoding": ArtifactEncoding.CANONICAL_JSON,
            "error": (
                ErrorEnvelope(
                    code=error_code,
                    message="managed web tool execution failed",
                    retryable=retryable,
                    details={},
                    cause_ref=None,
                )
                if error_code is not None and state is ToolAttemptState.FAILED
                else None
            ),
            "completed_at_unix_ms": completed,
        }
        encoded = json.dumps(
            payload,
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
            allow_nan=False,
        ).encode("utf-8")
        measurement = _build_web_cumulative_measurement(
            record,
            artifact_bytes=(
                0 if measurement_method_ref == _WEB_MEASUREMENT_METHOD_V4 else len(encoded)
            ),
            database_write_bytes=(
                _web_logical_outcome_bytes(business_facts)
                if measurement_method_ref == _WEB_MEASUREMENT_METHOD_V4 else 0
            ),
            measured_at_unix_ms=completed,
            measurement_method_ref=measurement_method_ref,
        )
        provenance = _measurement_provenance(
            request=request,
            receipt_ref=measurement.receipt_ref,
            receipt_sha256=measurement.receipt_sha256,
            measured_at=completed,
            method_ref=measurement_method_ref,
        )
        measurement_unknown = bool(
            measurement.cumulative_usage.unknown_dimensions()
        )
        measurement_owner = (
            _stable_ref(
                "web-measurement-responsibility",
                request.attempt_ref,
                measurement.receipt_sha256,
            )
            if measurement_unknown
            else None
        )
        outcome = ToolBackendOutcome.create(
            **business_facts,
            result_ref=_stable_ref(
                "web-result",
                request.attempt_ref,
                measurement.receipt_sha256,
            ),
            receipt_ref=measurement.receipt_ref if executed else None,
            measurement_responsibility_receipt_ref=measurement_owner,
            cumulative_usage=measurement.cumulative_usage,
            measurement_provenance=(provenance,),
        )
        if (
            measurement_method_ref == _WEB_MEASUREMENT_METHOD_V4
            and measurement.cumulative_usage.database_write_bytes.value
            != _web_logical_outcome_bytes(outcome.model_dump(mode="json"))
        ):
            raise WebToolAttemptConflictError("web logical outcome accounting changed during construction")
        return outcome, measurement

    def _typed_failure_payload(
        self,
        request: ToolBackendRequest,
        *,
        code: str,
        retryable: bool,
        retry_after_unix_ms: int | None,
    ) -> JsonValue:
        if self.descriptor_ref == WEB_SEARCH_DESCRIPTOR_REF:
            query = request.arguments.get("query")
            query_sha256 = (
                hashlib.sha256(query.encode("utf-8")).hexdigest()
                if isinstance(query, str)
                else None
            )
            return {
                "schema_version": "1.0",
                "kind": "web_search_snapshot",
                "status": "failed",
                "evidence_status": "discovery_only",
                "search_snapshot_is_page_body": False,
                "query_sha256": query_sha256,
                "sources": [],
                "novelty": {
                    "new_source_identity_refs": [],
                    "duplicate_source_identity_refs": [],
                    "new_source_count": 0,
                    "duplicate_source_count": 0,
                    "zero_gain": True,
                },
                "failure_code": code,
                "retryable": retryable,
                "retry_after_unix_ms": retry_after_unix_ms,
            }
        url = request.arguments.get("url")
        requested_url_sha256 = hashlib.sha256(
            (url if isinstance(url, str) else "<invalid-url>").encode("utf-8")
        ).hexdigest()
        final_url: str | None = None
        if isinstance(url, str):
            try:
                final_url = normalize_public_url(url)[0]
            except Exception:
                final_url = None
        url_policy_failure = code in {
            "llm.web_open.url_invalid",
            "llm.web_open.userinfo_forbidden",
            "llm.web_open.local_target_forbidden",
            "llm.web_open.non_public_target",
        }
        return {
            "schema_version": "1.0",
            "kind": "web_open_result",
            "status": "failed",
            "disposition": (
                WebOpenDisposition.POLICY_REJECTED.value
                if url_policy_failure
                else WebOpenDisposition.NETWORK_FAILED.value
            ),
            "requested_url_sha256": requested_url_sha256,
            "final_url": final_url,
            "source_identity_ref": None,
            "normalized_text": "",
            "raw_body_base64": "",
            "transfer_payload_bytes": 0,
            "decompressed_bytes": 0,
            "redirect_body_bytes": 0,
            "failure_stage": (
                WebFailureStage.URL_POLICY.value
                if url_policy_failure
                else WebFailureStage.INTERNAL.value
            ),
            "failure_code": code,
            "retryable": retryable,
            "retry_after_unix_ms": retry_after_unix_ms,
            "direct_read_limitation": None,
            "direct_read_baseline": True,
        }


class WebArtifactProjector:
    """Projects web artifacts without copying raw bytes or full normalized text."""

    def project_current_payload(self, payload, *, policy):
        """Business-only model view; it claims no separately persisted artifact."""
        if payload.get("kind") == "web_open_result":
            model = self._open_model(payload, None, policy)
            from ..artifacts import redact_source_uri
            if isinstance(model.get("final_url"), str):
                model["final_url"] = redact_source_uri(model["final_url"]).redacted_uri
        elif payload.get("kind") == "web_search_snapshot":
            model = self._search_model(payload, None)
        else:
            raise ValueError("web projector received an unknown payload kind")
        model.pop("artifact_ref", None)
        model.pop("provenance_ref", None)
        model.pop("canonical_content_available_by_ref", None)
        return model

    def project(
        self,
        *,
        descriptor: ArtifactDescriptor,
        canonical_payload: bytes,
        policy: OutputProjectionPolicy,
    ) -> ProjectionDraft:
        try:
            payload = json.loads(canonical_payload)
        except (UnicodeDecodeError, json.JSONDecodeError) as error:
            raise ValueError("web artifact is not canonical JSON") from error
        if not isinstance(payload, dict):
            raise ValueError("web artifact payload must be an object")
        kind = payload.get("kind")
        if kind == "web_open_result":
            model = self._open_model(payload, descriptor, policy)
        elif kind == "web_search_snapshot":
            model = self._search_model(payload, descriptor)
        else:
            raise ValueError("web projector received an unknown payload kind")
        common = {
            "artifact_ref": descriptor.artifact.artifact_ref,
            "content_sha256": descriptor.artifact.sha256,
            "provenance_ref": descriptor.provenance.provenance_ref,
            "result_ref": descriptor.result_ref,
        }
        ledger = {
            "surface": ProjectionSurface.LEDGER.value,
            "kind": kind,
            **common,
            "disposition": payload.get("disposition"),
            "source_identity_ref": payload.get("source_identity_ref"),
            "query_cluster_ref": payload.get("query_cluster_ref"),
            "failure_code": payload.get("failure_code"),
        }
        ui = {
            "surface": ProjectionSurface.UI_DIAGNOSTIC.value,
            "kind": kind,
            **common,
            "status": payload.get(
                "status",
                payload.get("disposition", "discovery_only"),
            ),
            "document_heading": payload.get("title"),
            "source_count": len(payload.get("sources", []))
            if isinstance(payload.get("sources"), list)
            else None,
            "direct_read_limitation": payload.get("direct_read_limitation"),
        }
        return ProjectionDraft(model=model, ledger=ledger, ui_diagnostic=ui)

    @staticmethod
    def _open_model(
        payload: Mapping[str, object],
        descriptor: ArtifactDescriptor,
        policy: OutputProjectionPolicy,
    ) -> dict[str, JsonValue]:
        body = payload.get("normalized_text")
        if not isinstance(body, str):
            body = ""
        excerpt_limit = min(policy.text_head_characters, max(0, policy.model_max_bytes // 8))
        if len(body) <= 4:
            excerpt = "[content omitted]" if body else ""
        elif len(body) <= excerpt_limit:
            excerpt = body[:-1] + "..."
        else:
            excerpt = body[:excerpt_limit] + "..."
        return {
            "surface": ProjectionSurface.MODEL.value,
            "kind": "web_open_projection",
            "artifact_ref": descriptor.artifact.artifact_ref if descriptor is not None else None,
            "provenance_ref": descriptor.provenance.provenance_ref if descriptor is not None else None,
            "disposition": payload.get("disposition"),
            "final_url": (
                descriptor.source_uri.redacted_uri
                if descriptor is not None and descriptor.source_uri is not None
                else payload.get("final_url") if descriptor is None else None
            ),
            "source_identity_ref": payload.get("source_identity_ref"),
            "content_sha256": payload.get("content_sha256"),
            "document_heading": payload.get("title"),
            "headings": payload.get("headings", [])[:32]
            if isinstance(payload.get("headings"), list)
            else [],
            "body_excerpt": excerpt,
            "body_truncated": bool(body),
            "body_coverage": payload.get("body_coverage"),
            "parser_ref": payload.get("parser_ref"),
            "parser_version": payload.get("parser_version"),
            "failure_stage": payload.get("failure_stage"),
            "failure_code": payload.get("failure_code"),
            "direct_read_limitation": payload.get("direct_read_limitation"),
            "direct_read_baseline": payload.get("direct_read_baseline") is True,
            "canonical_content_available_by_ref": True,
        }

    @staticmethod
    def _search_model(
        payload: Mapping[str, object],
        descriptor: ArtifactDescriptor,
    ) -> dict[str, JsonValue]:
        sources = payload.get("sources")
        safe_sources: list[dict[str, JsonValue]] = []
        if isinstance(sources, list):
            for item in sources:
                if not isinstance(item, dict):
                    continue
                safe_sources.append(
                    {
                        "rank": item.get("rank"),
                        "source_heading": item.get("title"),
                        "url": item.get("url"),
                        "search_excerpt": item.get("snippet"),
                        "published_at": item.get("published_at"),
                        "source_identity_ref": item.get("source_identity_ref"),
                        "novelty": item.get("novelty"),
                        "evidence_status": "discovery_only",
                    }
                )
        model = {
            "surface": ProjectionSurface.MODEL.value,
            "kind": "web_search_snapshot",
            "artifact_ref": descriptor.artifact.artifact_ref if descriptor is not None else None,
            "provenance_ref": descriptor.provenance.provenance_ref if descriptor is not None else None,
            "evidence_status": "discovery_only",
            "search_snapshot_is_page_body": False,
            "status": payload.get("status", "succeeded"),
            "failure_code": payload.get("failure_code"),
            "intent": payload.get("intent"),
            "query": payload.get("query"),
            "query_cluster": payload.get("query_cluster"),
            "query_cluster_ref": payload.get("query_cluster_ref"),
            "sources": safe_sources,
            "novelty": payload.get("novelty"),
        }
        for field in ("backend", "provider", "retryable", "retry_after_unix_ms", "correction", "feedback", "pagination"):
            if field in payload:
                model[field] = payload[field]
        if "pagination" in model and len(canonical_json_bytes(model)) > 24 * 1024:
            # Keep the continuation handle even for very long source strings.
            # Do not truncate a URL into a different navigable target.
            model.pop("intent")
            model.pop("query_cluster")
            for item in safe_sources:
                if len(canonical_json_bytes(item)) > 4 * 1024:
                    item["search_excerpt"] = ""
                if len(canonical_json_bytes(item)) > 4 * 1024:
                    item["url"] = None
                    item["url_omitted"] = True
        return model


_WEB_PRODUCTION_COMPOSER_DORMANT = (
    "B12 production web runtime requires the exact canonical B05-B07 "
    "production composer"
)


def _build_web_runtime_production_root_broker(
    _load_production_writer,
):
    """Keep the sole management-root issuer outside caller-visible objects."""

    issuer = object()
    load_production_writer = _load_production_writer
    lock = threading.RLock()
    roots_by_composition: weakref.WeakKeyDictionary[object, weakref.ReferenceType] = (
        weakref.WeakKeyDictionary()
    )
    issued_roots: weakref.WeakSet[object] = weakref.WeakSet()
    roots_by_data: dict[str, weakref.ReferenceType] = {}
    roots_by_config: dict[str, weakref.ReferenceType] = {}
    sealed_secret_ports: weakref.WeakKeyDictionary[
        object, _B03SealedSecretPort
    ] = weakref.WeakKeyDictionary()

    class WebRuntimeProductionRoot:
        """Exact G1-owned management graph; ordinary tool callers never receive it."""

        __slots__ = (
            "_component_identities",
            "_config_root",
            "_issued_web_attempt_authorities",
            "_issued_runtime_capabilities",
            "_management_sha256",
            "_published_execution_ids",
            "_sealed",
            "_web_attempt_authority_lock",
            "control_settings",
            "credential_store",
            "kernel",
            "production_composition",
            "store",
            "__weakref__",
        )

        def __init__(
            self,
            *,
            production_composition: object,
            store: TaskExecutionStore,
            credential_store: CredentialStore,
            control_settings: ControlSettingsService,
            kernel: object,
            sealed_secret_port: _B03SealedSecretPort,
            _issuer: object | None = None,
        ) -> None:
            object.__setattr__(self, "_sealed", False)
            from ..composition import WorkbenchV2ProductionComposition
            from ..control_settings import WorkbenchV2SettingsStore
            from ..kernel import _kernel_owns_composition

            if (
                _issuer is not issuer
                or type(production_composition)
                is not WorkbenchV2ProductionComposition
                or type(store) is not TaskExecutionStore
                or production_composition.task_store is not store
                or production_composition.production_ready is not True
                or not _kernel_owns_composition(kernel, production_composition)
                or type(credential_store) is not CredentialStore
                or type(control_settings) is not ControlSettingsService
                or type(control_settings._store) is not WorkbenchV2SettingsStore
                or credential_store.config_dir != control_settings._store.config_dir
            ):
                raise ToolGatewayDormantError(_WEB_PRODUCTION_COMPOSER_DORMANT)
            store._verify_b03_sealed_secret_port(sealed_secret_port)
            component_identities = (
                production_composition,
                kernel,
                store,
                credential_store,
                credential_store._lock,
                control_settings,
                control_settings._store,
                control_settings._store._lock,
                control_settings._model_options,
                control_settings._name_catalog,
            )
            management_values = {
                "schema_version": "1.0",
                "canonical_data_root_sha256": canonical_sha256(
                    {"canonical_data_root": str(store.data_root)}
                ),
                "canonical_config_root_sha256": canonical_sha256(
                    {"canonical_config_root": str(credential_store.config_dir)}
                ),
                "production_tool_registry_sha256": (
                    production_composition._tool_registry_sha256
                ),
                "production_projector_registry_sha256": (
                    production_composition._projector_registry_sha256
                ),
            }
            self.production_composition = production_composition
            self.kernel = kernel
            self.store = store
            self.credential_store = credential_store
            self.control_settings = control_settings
            self._config_root = credential_store.config_dir
            self._component_identities = component_identities
            self._management_sha256 = canonical_tool_sha256(management_values)
            self._web_attempt_authority_lock = threading.RLock()
            self._issued_web_attempt_authorities: dict[
                str,
                _WebAttemptDomainAuthority,
            ] = {}
            self._issued_runtime_capabilities: dict[str, object] = {}
            self._published_execution_ids: set[str] = set()
            object.__setattr__(self, "_sealed", True)

        @property
        def management_sha256(self) -> str:
            self._verify_integrity()
            return self._management_sha256

        def _verify_integrity(self) -> None:
            from ..kernel import _kernel_owns_composition

            if self not in issued_roots or not _kernel_owns_composition(
                self.kernel, self.production_composition
            ):
                raise ToolGatewayDormantError(
                    "web production management root is no longer active"
                )
            self.store._verify_b03_sealed_secret_port(sealed_secret_ports.get(self))

        def _validate_configuration(self) -> None:
            """Validate the sealed graph once when its issuer publishes it."""
            from ..composition import WorkbenchV2ProductionComposition
            from ..control_settings import WorkbenchV2SettingsStore
            from ..kernel import _kernel_owns_composition

            composition = self.production_composition
            sealed_secret_port = sealed_secret_ports.get(self)
            current_components = (
                composition,
                self.kernel,
                self.store,
                self.credential_store,
                self.credential_store._lock,
                self.control_settings,
                self.control_settings._store,
                self.control_settings._store._lock,
                self.control_settings._model_options,
                self.control_settings._name_catalog,
            )
            if (
                self not in issued_roots
                or type(composition) is not WorkbenchV2ProductionComposition
                or type(self.store) is not TaskExecutionStore
                or composition.task_store is not self.store
                or composition.production_ready is not True
                or not _kernel_owns_composition(self.kernel, composition)
                or type(self.credential_store) is not CredentialStore
                or type(self.control_settings) is not ControlSettingsService
                or type(self.control_settings._store)
                is not WorkbenchV2SettingsStore
                or self.credential_store.config_dir != self._config_root
                or self.control_settings._store.config_dir != self._config_root
                or len(current_components) != len(self._component_identities)
                or any(
                    current is not frozen
                    for current, frozen in zip(
                        current_components,
                        self._component_identities,
                        strict=True,
                    )
                )
            ):
                raise ToolGatewayDormantError(
                    "web production management root identity changed"
                )
            self.store._verify_b03_sealed_secret_port(sealed_secret_port)
            management_values = {
                "schema_version": "1.0",
                "canonical_data_root_sha256": canonical_sha256(
                    {"canonical_data_root": str(self.store.data_root)}
                ),
                "canonical_config_root_sha256": canonical_sha256(
                    {"canonical_config_root": str(self._config_root)}
                ),
                "production_tool_registry_sha256": composition._tool_registry_sha256,
                "production_projector_registry_sha256": (
                    composition._projector_registry_sha256
                ),
            }
            if canonical_tool_sha256(management_values) != self._management_sha256:
                raise ToolGatewayDormantError(
                    "web production management identity changed after freeze"
                )

        def _credential_binding(
            self,
            search_service: WebSearchService,
        ) -> tuple[str, int]:
            self._verify_integrity()
            if type(search_service) is not WebSearchService:
                raise ToolGatewayDormantError(
                    "web search service is not Workbench-owned"
                )
            backend_id = search_service._settings.backend.value
            projection = self.credential_store.describe_native_search(backend_id)
            configured_key = search_service._settings.api_key
            if configured_key:
                try:
                    secret = self.credential_store.resolve_for_provider(
                        projection.credential_ref,
                        expected_generation=projection.generation,
                    ).get_secret_value()
                except CredentialNotConfigured as error:
                    raise ToolGatewayDormantError(
                        "managed web search credential is unavailable"
                    ) from error
                if not hmac.compare_digest(configured_key, secret):
                    raise ToolGatewayDormantError(
                        "managed web search service uses a foreign credential"
                    )
            elif projection.credential_present:
                raise ToolGatewayDormantError(
                    "managed web search credential is not bound to the service"
                )
            return projection.credential_ref, projection.generation

        def _verify_credential_binding(
            self,
            *,
            search_service: WebSearchService,
            credential_receipt_ref: str,
            credential_revision: int,
        ) -> None:
            current_ref, current_revision = self._credential_binding(search_service)
            if (
                current_ref != credential_receipt_ref
                or current_revision != credential_revision
            ):
                raise ToolGatewayDormantError(
                    "web runtime credential revision changed after freeze"
                )

        def _take_web_attempt_domain_authority(
            self,
            execution_id: str,
        ) -> _WebAttemptDomainAuthority:
            from ..kernel import _kernel_can_issue_web_runtime

            self._verify_integrity()
            if not execution_id or not _kernel_can_issue_web_runtime(
                self.kernel,
                management_root=self,
                execution_id=execution_id,
            ):
                raise ToolGatewayDormantError("web Attempt execution ID is invalid")
            with self._web_attempt_authority_lock:
                if execution_id in self._issued_web_attempt_authorities:
                    raise ToolGatewayDormantError(
                        "web Attempt production writer authority was already consumed"
                    )
                authority = load_production_writer(
                    store=self.store,
                    execution_id=execution_id,
                    sealed_secret_port=sealed_secret_ports.get(self),
                )
                self._issued_web_attempt_authorities[execution_id] = authority
                return authority

        def _owns_web_attempt_domain_authority(
            self,
            execution_id: str,
            authority: _WebAttemptDomainAuthority,
        ) -> bool:
            with self._web_attempt_authority_lock:
                issued = self._issued_web_attempt_authorities.get(execution_id)
            return issued is authority and authority.domain == "production"

        def _register_runtime_capability(self, capability: object) -> None:
            from ..kernel import _kernel_can_issue_web_runtime

            self._verify_integrity()
            execution_id = getattr(capability, "execution_id", None)
            repository = getattr(capability, "repository", None)
            if (
                getattr(capability, "management_root", None) is not self
                or getattr(capability, "factory_kind", None) != "production"
                or not isinstance(execution_id, str)
                or getattr(repository, "execution_id", None) != execution_id
                or not _kernel_can_issue_web_runtime(
                    self.kernel,
                    management_root=self,
                    execution_id=execution_id,
                )
                or not self._owns_web_attempt_domain_authority(
                    execution_id,
                    getattr(repository, "_domain_authority", None),
                )
            ):
                raise ToolGatewayDormantError(
                    "web runtime capability lacks its exact production root"
                )
            with self._web_attempt_authority_lock:
                existing = self._issued_runtime_capabilities.get(execution_id)
                if existing is not None and existing is not capability:
                    raise ToolGatewayDormantError(
                        "web Task already owns another runtime capability"
                    )
                self._issued_runtime_capabilities[execution_id] = capability

        def _owns_runtime_capability(
            self,
            capability: object,
            runtime: WebRuntimeComposition,
        ) -> bool:
            from ..kernel import _kernel_can_issue_web_runtime

            execution_id = getattr(capability, "execution_id", None)
            repository = getattr(capability, "repository", None)
            with self._web_attempt_authority_lock:
                registered = self._issued_runtime_capabilities.get(execution_id)
                published = execution_id in self._published_execution_ids
                authority = self._issued_web_attempt_authorities.get(execution_id)
            return bool(
                registered is capability
                and getattr(runtime, "repository", None) is repository
                and getattr(repository, "_domain_authority", None) is authority
                and (
                    published
                    or _kernel_can_issue_web_runtime(
                        self.kernel,
                        management_root=self,
                        execution_id=execution_id,
                        runtime=runtime,
                    )
                )
            )

        def _publish_runtime(
            self,
            *,
            kernel: object,
            execution_id: str,
            runtime: WebRuntimeComposition,
        ) -> None:
            from ..kernel import _kernel_can_issue_web_runtime

            self._verify_integrity()
            authority = getattr(runtime, "_authority", None)
            capability = getattr(authority, "_capability", None)
            with self._web_attempt_authority_lock:
                if (
                    kernel is not self.kernel
                    or not _kernel_can_issue_web_runtime(
                        kernel,
                        management_root=self,
                        execution_id=execution_id,
                        runtime=runtime,
                    )
                    or runtime.repository.execution_id != execution_id
                    or self._issued_runtime_capabilities.get(execution_id)
                    is not capability
                    or not self._owns_web_attempt_domain_authority(
                        execution_id,
                        runtime.repository._domain_authority,
                    )
                    or execution_id in self._published_execution_ids
                ):
                    raise ToolGatewayDormantError(
                        "web runtime publication lacks its exact kernel staging claim"
                    )
                self._published_execution_ids.add(execution_id)

        def _abort_unpublished_runtime(
            self,
            *,
            kernel: object,
            execution_id: str,
        ) -> None:
            if kernel is not self.kernel:
                raise ToolGatewayDormantError(
                    "foreign kernel cannot abort a web runtime claim"
                )
            with self._web_attempt_authority_lock:
                self._published_execution_ids.discard(execution_id)
                self._issued_runtime_capabilities.pop(execution_id, None)
                self._issued_web_attempt_authorities.pop(execution_id, None)

        def _preflight_published_runtime_retirement(
            self,
            *,
            kernel: object,
            execution_id: str,
            runtime: WebRuntimeComposition,
            retirement_capability: object,
        ) -> None:
            """Verify one durable-complete published runtime without mutation."""

            validate = getattr(
                kernel,
                "_validate_terminal_retirement_capability",
                None,
            )
            cleanup_complete = getattr(
                kernel,
                "_retirement_execution_cleanup_is_complete",
                None,
            )
            authority = getattr(runtime, "_authority", None)
            capability = getattr(authority, "_capability", None)
            repository = getattr(runtime, "repository", None)
            if not callable(validate) or not callable(cleanup_complete):
                raise ToolGatewayDormantError(
                    "web runtime retirement lacks kernel authority"
                )
            validate(retirement_capability, component="web")
            self._verify_integrity()
            with self._web_attempt_authority_lock:
                published = execution_id in self._published_execution_ids
                registered = self._issued_runtime_capabilities.get(execution_id)
                domain_authority = self._issued_web_attempt_authorities.get(
                    execution_id
                )
            if (
                kernel is not self.kernel
                or type(runtime) is not WebRuntimeComposition
                or getattr(repository, "execution_id", None) != execution_id
                or registered is not capability
                or getattr(repository, "_domain_authority", None)
                is not domain_authority
                or not published
                or cleanup_complete(
                    retirement_capability,
                    execution_id=execution_id,
                )
                is not True
            ):
                raise ToolGatewayDormantError(
                    "published web runtime is not terminal-retirement eligible"
                )

        def _retire_published_runtime(
            self,
            *,
            kernel: object,
            execution_id: str,
            runtime: WebRuntimeComposition,
            retirement_capability: object,
        ) -> None:
            """Forget one published runtime only after its durable cleanup barrier."""

            self._preflight_published_runtime_retirement(
                kernel=kernel,
                execution_id=execution_id,
                runtime=runtime,
                retirement_capability=retirement_capability,
            )
            with self._web_attempt_authority_lock:
                self._published_execution_ids.remove(execution_id)
                self._issued_runtime_capabilities.pop(execution_id)
                self._issued_web_attempt_authorities.pop(execution_id)

        def __setattr__(self, name, value):
            if getattr(self, "_sealed", False):
                del name, value
                raise TypeError("web production management root is immutable")
            object.__setattr__(self, name, value)

        def __copy__(self):
            raise TypeError("web production management root cannot be copied")

        def __deepcopy__(self, memo):
            del memo
            raise TypeError("web production management root cannot be copied")

        def __reduce__(self):
            raise TypeError("web production management root cannot be serialized")

    def issue(
        *,
        production_composition: object,
        credential_store: CredentialStore,
        control_settings: ControlSettingsService,
        kernel: object,
        sealed_secret_port: _B03SealedSecretPort,
    ) -> WebRuntimeProductionRoot:
        store = getattr(production_composition, "task_store", None)
        config_root = getattr(credential_store, "config_dir", None)
        data_root = getattr(store, "data_root", None)
        data_key = os.path.normcase(
            os.path.realpath(str(Path(data_root).absolute()))
        )
        config_key = os.path.normcase(
            os.path.realpath(str(Path(config_root).absolute()))
        )
        with lock:
            existing_for_composition = roots_by_composition.get(
                production_composition
            )
            existing_for_data = roots_by_data.get(data_key)
            existing_for_config = roots_by_config.get(config_key)
            if (
                existing_for_composition is not None
                and existing_for_composition() is not None
            ) or (
                existing_for_data is not None
                and existing_for_data() is not None
            ) or (
                existing_for_config is not None
                and existing_for_config() is not None
            ):
                raise ToolGatewayDormantError(
                    "web production management root is already owned"
                )
            root = WebRuntimeProductionRoot(
                production_composition=production_composition,
                store=store,
                credential_store=credential_store,
                control_settings=control_settings,
                kernel=kernel,
                sealed_secret_port=sealed_secret_port,
                _issuer=issuer,
            )
            sealed_secret_ports[root] = sealed_secret_port
            reference = weakref.ref(root)
            issued_roots.add(root)
            roots_by_composition[production_composition] = reference
            roots_by_data[data_key] = reference
            roots_by_config[config_key] = reference
            root._validate_configuration()
            return root

    def revoke_kernel(kernel: object) -> None:
        """Revoke roots issued by an activation that never became usable."""

        with lock:
            owned = tuple(
                root
                for root in issued_roots
                if getattr(root, "kernel", None) is kernel
            )
            for root in owned:
                with root._web_attempt_authority_lock:
                    if root._published_execution_ids:
                        raise ToolGatewayDormantError(
                            "published web runtimes cannot be activation-compensated"
                        )
                    root._issued_runtime_capabilities.clear()
                    root._issued_web_attempt_authorities.clear()
                sealed_secret_port = sealed_secret_ports.get(root)
                if sealed_secret_port is None:
                    raise ToolGatewayDormantError(
                        "web production root lost its sealed secret authority"
                    )
                root.store._revoke_b03_sealed_secret_port(
                    root.kernel,
                    sealed_secret_port,
                )
                sealed_secret_ports.pop(root, None)
                issued_roots.discard(root)
                reference = roots_by_composition.get(root.production_composition)
                if reference is not None and reference() is root:
                    roots_by_composition.pop(root.production_composition, None)
                data_key = os.path.normcase(
                    os.path.realpath(str(Path(root.store.data_root).absolute()))
                )
                config_key = os.path.normcase(
                    os.path.realpath(str(Path(root._config_root).absolute()))
                )
                data_reference = roots_by_data.get(data_key)
                config_reference = roots_by_config.get(config_key)
                if data_reference is not None and data_reference() is root:
                    roots_by_data.pop(data_key, None)
                if config_reference is not None and config_reference() is root:
                    roots_by_config.pop(config_key, None)

    def preflight_terminal_retirement(
        *,
        kernel: object,
        root: object,
        retirement_capability: object,
        expected_execution_ids: tuple[str, ...] = (),
    ) -> None:
        validate = getattr(
            kernel,
            "_validate_terminal_retirement_capability",
            None,
        )
        if not callable(validate):
            raise ToolGatewayDormantError(
                "web production root retirement lacks kernel authority"
            )
        validate(retirement_capability, component="web")
        with lock:
            owned = tuple(
                candidate
                for candidate in issued_roots
                if getattr(candidate, "kernel", None) is kernel
            )
            if (
                type(root) is not WebRuntimeProductionRoot
                or owned != (root,)
                or roots_by_composition.get(root.production_composition) is None
                or roots_by_composition[root.production_composition]() is not root
                or roots_by_data.get(
                    os.path.normcase(
                        os.path.realpath(str(Path(root.store.data_root).absolute()))
                    )
                )
                is None
                or roots_by_data[
                    os.path.normcase(
                        os.path.realpath(str(Path(root.store.data_root).absolute()))
                    )
                ]()
                is not root
                or roots_by_config.get(
                    os.path.normcase(
                        os.path.realpath(str(Path(root._config_root).absolute()))
                    )
                )
                is None
                or roots_by_config[
                    os.path.normcase(
                        os.path.realpath(str(Path(root._config_root).absolute()))
                    )
                ]()
                is not root
                or sealed_secret_ports.get(root) is None
            ):
                raise ToolGatewayDormantError(
                    "web production root retirement identity is foreign"
                )
            with root._web_attempt_authority_lock:
                if (
                    set(expected_execution_ids)
                    != root._published_execution_ids
                    or set(expected_execution_ids)
                    != set(root._issued_runtime_capabilities)
                    or set(expected_execution_ids)
                    != set(root._issued_web_attempt_authorities)
                ):
                    raise ToolGatewayDormantError(
                        "web production root runtime inventory changed"
                    )
            root._verify_integrity()

    def retire_terminal_kernel(
        *,
        kernel: object,
        root: object,
        retirement_capability: object,
    ) -> None:
        preflight_terminal_retirement(
            kernel=kernel,
            root=root,
            retirement_capability=retirement_capability,
            expected_execution_ids=(),
        )
        with lock:
            sealed_secret_port = sealed_secret_ports.get(root)
            if sealed_secret_port is None:
                raise ToolGatewayDormantError(
                    "web production root lost its sealed secret authority"
                )
            root.store._revoke_b03_sealed_secret_port(
                root.kernel,
                sealed_secret_port,
            )
            sealed_secret_ports.pop(root, None)
            issued_roots.discard(root)
            reference = roots_by_composition.get(root.production_composition)
            if reference is not None and reference() is root:
                roots_by_composition.pop(root.production_composition, None)
            data_key = os.path.normcase(
                os.path.realpath(str(Path(root.store.data_root).absolute()))
            )
            config_key = os.path.normcase(
                os.path.realpath(str(Path(root._config_root).absolute()))
            )
            data_reference = roots_by_data.get(data_key)
            config_reference = roots_by_config.get(config_key)
            if data_reference is not None and data_reference() is root:
                roots_by_data.pop(data_key, None)
            if config_reference is not None and config_reference() is root:
                roots_by_config.pop(config_key, None)

    return (
        WebRuntimeProductionRoot,
        issue,
        revoke_kernel,
        preflight_terminal_retirement,
        retire_terminal_kernel,
    )


def _bind_production_web_writer_loader(
    loader,
    reopen_writer,
    reopen_domain_authority,
):
    def load(
        *,
        store: TaskExecutionStore,
        execution_id: str,
        sealed_secret_port: _B03SealedSecretPort,
    ):
        return loader(
            store=store,
            execution_id=execution_id,
            sealed_secret_port=sealed_secret_port,
            reopen_writer=reopen_writer,
            reopen_domain_authority=reopen_domain_authority,
        )

    return load


_production_web_writer_loader = _bind_production_web_writer_loader(
    _load_or_create_production_web_writer_authority,
    _reopen_production_web_writer_authority,
    _reopen_production_web_attempt_domain_authority,
)


(
    _WebRuntimeProductionRoot,
    _issue_web_runtime_production_root,
    _revoke_web_runtime_production_roots_for_kernel,
    _preflight_web_runtime_production_root_retirement_for_kernel,
    _retire_web_runtime_production_root_for_kernel,
) = _build_web_runtime_production_root_broker(
    _production_web_writer_loader
)


def _web_execution_materialization_facts(
    production_composition: object,
    execution_id: str,
) -> dict[str, JsonValue]:
    resolve = getattr(
        production_composition,
        "resolve_execution_materialization",
        None,
    )
    if not callable(resolve) or not execution_id:
        raise ToolGatewayDormantError(
            "web Task admission materialization authority is unavailable"
        )
    try:
        materialization = resolve(execution_id)
        admission = materialization.admission
        task_settings = admission.task_settings_snapshot
        facts: dict[str, JsonValue] = {
            "admission_settings_revision": task_settings.settings_revision,
            "admission_task_settings_sha256": (
                materialization.admission_task_settings_sha256
            ),
            "route_sha256": canonical_sha256(materialization.route),
            "context_policy_sha256": (
                materialization.context_policy.baseline_sha256
            ),
            "budget_policy_sha256": materialization.budget_policy.policy_sha256,
        }
    except Exception as error:
        raise ToolGatewayDormantError(
            "web Task admission materialization authority is unavailable"
        ) from error
    if (
        isinstance(facts["admission_settings_revision"], bool)
        or not isinstance(facts["admission_settings_revision"], int)
        or facts["admission_settings_revision"] < 1
        or any(
            not isinstance(facts[name], str)
            or re.fullmatch(r"[0-9a-f]{64}", facts[name]) is None
            for name in (
                "admission_task_settings_sha256",
                "route_sha256",
                "context_policy_sha256",
                "budget_policy_sha256",
            )
        )
    ):
        raise ToolGatewayDormantError(
            "web Task admission materialization facts are invalid"
        )
    return facts


@dataclass(frozen=True, slots=True, weakref_slot=True, eq=False)
class _WebRuntimeManagementCapability:
    management_root: _WebRuntimeProductionRoot | None
    store: TaskExecutionStore
    repository: B03DurableWebToolAttemptRepository
    execution_id: str
    search_backend: WebToolExecutionBackend
    open_backend: WebToolExecutionBackend
    search_service: WebSearchService
    open_service: WebOpenService
    exact_components: tuple[object, ...]
    search_facts: dict[str, JsonValue]
    open_facts: dict[str, JsonValue]
    admission_settings_revision: int
    admission_task_settings_sha256: str
    route_sha256: str
    context_policy_sha256: str
    budget_policy_sha256: str
    credential_receipt_ref: str
    credential_revision: int
    configuration_sha256: str
    capability_sha256: str
    management_root_sha256: str | None
    direct_dispatch_allowed: bool
    credential_store: CredentialStore | None
    control_settings: ControlSettingsService | None
    finalization_authority: _B12WebFinalizationAuthority | None
    factory_kind: Literal["production"]

    def __copy__(self):
        raise TypeError("web runtime management capability cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("web runtime management capability cannot be copied")

    def __reduce__(self):
        raise TypeError("web runtime management capability cannot be serialized")


@dataclass(frozen=True, slots=True)
class _WebRuntimeBinding:
    repository: WebToolAttemptRepository
    search_backend: WebToolExecutionBackend
    open_backend: WebToolExecutionBackend
    search_service: WebSearchService
    open_service: WebOpenService
    exact_components: tuple[object, ...]
    search_facts: dict[str, JsonValue]
    open_facts: dict[str, JsonValue]
    credential_store: CredentialStore | None
    control_settings: ControlSettingsService | None
    capability: _WebRuntimeManagementCapability
    descriptor_sha256_by_ref: dict[str, str]
    composition: WebRuntimeComposition | None = None


def _build_web_runtime_authority_broker():
    lock = threading.RLock()
    pending: dict[int, tuple[object, _WebRuntimeManagementCapability]] = {}
    seen_capabilities: weakref.WeakKeyDictionary[
        _WebRuntimeManagementCapability, bool
    ] = weakref.WeakKeyDictionary()

    def consume(
        capability: _WebRuntimeManagementCapability,
        ticket: object,
    ) -> bool:
        with lock:
            value = pending.pop(id(ticket), None)
        return bool(
            value is not None
            and value[0] is ticket
            and value[1] is capability
        )

    def issue(
        capability: _WebRuntimeManagementCapability,
    ) -> "WebRuntimeManagementAuthority":
        if type(capability) is not _WebRuntimeManagementCapability:
            raise PermissionError("web runtime capability type is invalid")
        root = capability.management_root
        if type(root) is not _WebRuntimeProductionRoot:
            raise PermissionError("web production runtime root is invalid")
        root._register_runtime_capability(capability)
        ticket = object()
        with lock:
            if capability in seen_capabilities:
                raise PermissionError("web runtime capability cannot be replayed")
            seen_capabilities[capability] = True
            pending[id(ticket)] = (ticket, capability)
        try:
            return WebRuntimeManagementAuthority(
                _capability=capability,
                _ticket=ticket,
            )
        finally:
            with lock:
                pending.pop(id(ticket), None)

    return issue, consume


(
    _issue_web_runtime_management_authority,
    _consume_web_runtime_management_ticket,
) = _build_web_runtime_authority_broker()
_issue_exact_production_web_runtime_authority = (
    _issue_web_runtime_management_authority
)
del _issue_web_runtime_management_authority


class WebRuntimeManagementAuthority:
    """Management-only object-identity authority for one frozen web runtime."""

    __slots__ = (
        "_bindings",
        "_bound_gateway",
        "_capability",
        "_gateway_capabilities",
        "_gateway_dispatch_context",
        "_lock",
        "_nonce",
        "_sealed",
        "__weakref__",
    )
    authority_ref = "workbench.web.management-runtime.v1"

    def __init__(
        self,
        *,
        _capability: _WebRuntimeManagementCapability,
        _ticket: object | None = None,
        _consume=_consume_web_runtime_management_ticket,
    ) -> None:
        object.__setattr__(self, "_sealed", False)
        capability_kind_valid = False
        if type(_capability) is _WebRuntimeManagementCapability:
            root = _capability.management_root
            capability_kind_valid = (
                _capability.factory_kind == "production"
                and type(root) is _WebRuntimeProductionRoot
                and _capability.control_settings is root.control_settings
                and _capability.credential_store is root.credential_store
                and _capability.store is root.store
                and type(_capability.finalization_authority)
                is _B12WebFinalizationAuthority
            )
            if capability_kind_valid:
                root._verify_integrity()
        if not capability_kind_valid:
            raise PermissionError("web runtime authority issuer is not trusted")
        if not _consume(_capability, _ticket):
            raise PermissionError("web runtime management capability is not issued")
        self._capability = _capability
        self._nonce = object()
        self._bindings: dict[str, _WebRuntimeBinding] = {}
        self._bound_gateway: object | None = None
        self._lock = threading.RLock()
        self._gateway_capabilities: weakref.WeakKeyDictionary[
            object,
            _WebBackendDispatchCapability,
        ] = weakref.WeakKeyDictionary()
        self._gateway_dispatch_context = threading.local()
        object.__setattr__(self, "_sealed", True)

    def __setattr__(self, name, value):
        if getattr(self, "_sealed", False):
            del name, value
            raise TypeError("web runtime management authority is immutable")
        object.__setattr__(self, name, value)

    def _compose(
        self,
        *,
        repository: WebToolAttemptRepository,
        search_backend: WebToolExecutionBackend,
        open_backend: WebToolExecutionBackend,
    ) -> WebRuntimeComposition:
        capability = self._capability
        if (
            type(repository) is not B03DurableWebToolAttemptRepository
            or repository is not capability.repository
            or repository.store is not capability.store
            or repository.execution_id != capability.execution_id
            or search_backend is not capability.search_backend
            or open_backend is not capability.open_backend
        ):
            raise ToolGatewayDormantError(
                "web repository lacks its exact B03 management binding"
            )
        if (
            type(search_backend) is not WebToolExecutionBackend
            or type(open_backend) is not WebToolExecutionBackend
            or search_backend.descriptor_ref != WEB_SEARCH_DESCRIPTOR_REF
            or open_backend.descriptor_ref != WEB_OPEN_DESCRIPTOR_REF
            or search_backend._repository is not repository
            or open_backend._repository is not repository
            or search_backend._search_service is not capability.search_service
            or open_backend._open_service is not capability.open_service
        ):
            raise ToolGatewayDormantError(
                "web runtime composition has foreign or incomplete backends"
            )
        search_service = capability.search_service
        open_service = capability.open_service
        if type(search_service) is not WebSearchService:
            raise ToolGatewayDormantError(
                "web search backend is not the managed search service"
            )
        if type(open_service._supervisor) is not ManagedProcessWebSupervisor:
            raise ToolGatewayDormantError(
                "web.open lacks the managed process supervisor"
            )
        root = capability.management_root
        if (
            type(root) is not _WebRuntimeProductionRoot
            or not root._owns_web_attempt_domain_authority(
                capability.execution_id,
                repository._domain_authority,
            )
            or repository.test_only
            or search_backend._clock is not _system_clock_ms
            or open_backend._clock is not _system_clock_ms
            or search_backend._fault_injector is not None
            or open_backend._fault_injector is not None
        ):
            raise ToolGatewayDormantError(
                "web production backend graph is not exact"
            )
        root._verify_integrity()
        root._verify_credential_binding(
            search_service=search_service,
            credential_receipt_ref=capability.credential_receipt_ref,
            credential_revision=capability.credential_revision,
        )
        search_facts = search_service.management_configuration_facts()
        open_facts = open_service.management_readiness_facts()
        exact_components = _exact_web_runtime_components(
            repository=repository,
            search_backend=search_backend,
            open_backend=open_backend,
        )
        if (
            len(exact_components) != len(capability.exact_components)
            or any(
                current is not approved
                for current, approved in zip(
                    exact_components,
                    capability.exact_components,
                    strict=True,
                )
            )
            or search_facts != capability.search_facts
            or open_facts != capability.open_facts
            or _web_management_capability_sha256(capability)
            != capability.capability_sha256
        ):
            raise ToolGatewayDormantError(
                "web runtime escaped its management capability"
            )
        values: dict[str, JsonValue] = {
            "schema_version": "1.0",
            "authority_ref": self.authority_ref,
            "repository_authority_ref": repository.authority_ref,
            "repository_execution_id": repository.execution_id,
            "search_descriptor_ref": search_backend.descriptor_ref,
            "open_descriptor_ref": open_backend.descriptor_ref,
            "admission_settings_revision": (
                capability.admission_settings_revision
            ),
            "admission_task_settings_sha256": (
                capability.admission_task_settings_sha256
            ),
            "route_sha256": capability.route_sha256,
            "context_policy_sha256": capability.context_policy_sha256,
            "budget_policy_sha256": capability.budget_policy_sha256,
            "credential_receipt_ref": capability.credential_receipt_ref,
            "credential_revision": capability.credential_revision,
            "factory_kind": capability.factory_kind,
            "management_root_sha256": capability.management_root_sha256,
            "direct_dispatch_allowed": capability.direct_dispatch_allowed,
            "configuration_sha256": capability.configuration_sha256,
            "search_service": search_facts,
            "open_service": open_facts,
        }
        composition_sha256 = canonical_tool_sha256(
            {**values, "capability_sha256": capability.capability_sha256}
        )
        composition = WebRuntimeComposition(
            repository=repository,
            search_backend=search_backend,
            open_backend=open_backend,
            composition_sha256=composition_sha256,
            _authority=self,
            _authority_nonce=self._nonce,
        )
        binding = _WebRuntimeBinding(
            repository=repository,
            search_backend=search_backend,
            open_backend=open_backend,
            search_service=search_service,
            open_service=open_service,
            exact_components=exact_components,
            search_facts=search_facts,
            open_facts=open_facts,
            credential_store=capability.credential_store,
            control_settings=capability.control_settings,
            capability=capability,
            descriptor_sha256_by_ref={},
            composition=composition,
        )
        with self._lock:
            if composition_sha256 in self._bindings:
                raise ToolGatewayDormantError("web composition digest was reused")
            self._bindings[composition_sha256] = binding
        search_backend._runtime_identity_authority = self
        open_backend._runtime_identity_authority = self
        search_backend._composition_sha256 = composition_sha256
        open_backend._composition_sha256 = composition_sha256
        _claim_v2_web_search_service(search_service, self)
        try:
            _claim_v2_web_open_service(open_service, self)
        except Exception:
            _release_v2_web_search_service(search_service, self)
            raise
        return composition

    def _release_services_for_unpublished_kernel_runtime(
        self,
        *,
        kernel: object,
        composition: WebRuntimeComposition,
    ) -> None:
        from ..kernel import _kernel_can_issue_web_runtime

        binding = self._binding(composition)
        root = binding.capability.management_root
        if (
            binding.capability.factory_kind != "production"
            or type(root) is not _WebRuntimeProductionRoot
            or root.kernel is not kernel
            or not _kernel_can_issue_web_runtime(
                kernel,
                management_root=root,
                execution_id=binding.capability.execution_id,
                runtime=composition,
            )
        ):
            raise ToolGatewayDormantError(
                "web service release lacks its unpublished kernel runtime"
            )
        if not binding.open_service.reconcile_managed_workers():
            raise ToolGatewayDormantError(
                "web service release retains an unsettled supervised worker"
            )
        _release_v2_web_search_service(binding.search_service, self)
        _release_v2_web_open_service(binding.open_service, self)

    def _revoke_unpublished_kernel_runtime(
        self,
        *,
        kernel: object,
        composition: WebRuntimeComposition,
    ) -> None:
        """Release claims and sever authority retention after compose abort."""

        binding = self._binding(composition)
        root = binding.capability.management_root
        if (
            type(root) is not _WebRuntimeProductionRoot
            or root.kernel is not kernel
        ):
            raise ToolGatewayDormantError(
                "web runtime revocation lacks an unpublished kernel claim"
            )
        self._release_services_for_unpublished_kernel_runtime(
            kernel=kernel,
            composition=composition,
        )
        with self._lock:
            self._bindings.pop(composition.composition_sha256, None)
            self._gateway_capabilities.clear()
            object.__setattr__(self, "_bound_gateway", None)
            object.__setattr__(
                self,
                "_gateway_dispatch_context",
                threading.local(),
            )
        binding.search_backend._runtime_identity_authority = None
        binding.open_backend._runtime_identity_authority = None
        binding.search_backend._composition_sha256 = None
        binding.open_backend._composition_sha256 = None
        object.__setattr__(self, "_capability", None)

    def _preflight_published_kernel_runtime_retirement(
        self,
        *,
        kernel: object,
        composition: WebRuntimeComposition,
        retirement_capability: object,
    ) -> None:
        """Prove both service claims and the exact published graph before mutation."""

        validate = getattr(
            kernel,
            "_validate_terminal_retirement_capability",
            None,
        )
        if not callable(validate):
            raise ToolGatewayDormantError(
                "web runtime retirement lacks kernel authority"
            )
        validate(retirement_capability, component="web")
        binding = self._binding(
            composition,
            allow_stopped_search=True,
        )
        if not binding.open_service.reconcile_managed_workers():
            raise ToolGatewayDormantError(
                "published web runtime retains an unsettled supervised worker"
            )
        root = binding.capability.management_root
        execution_id = binding.capability.execution_id
        from ..kernel import _kernel_owns_web_runtime

        with self._lock:
            active_dispatch = getattr(
                self._gateway_dispatch_context,
                "active",
                None,
            )
            gateway = self._bound_gateway
            gateway_capability = self._gateway_capabilities.get(gateway)
            binding_is_unique = self._bindings == {
                composition.composition_sha256: binding
            }
        if (
            type(root) is not _WebRuntimeProductionRoot
            or root.kernel is not kernel
            or not _kernel_owns_web_runtime(kernel, composition)
            or active_dispatch is not None
            or gateway is None
            or gateway_capability is None
            or not binding_is_unique
            or not _v2_web_search_service_owner_is_releasable(
                binding.search_service,
                self,
            )
            or not _v2_web_open_service_owner_is_releasable(
                binding.open_service,
                self,
            )
        ):
            raise ToolGatewayDormantError(
                "published web runtime is active, foreign, or incomplete"
            )
        root._preflight_published_runtime_retirement(
            kernel=kernel,
            execution_id=execution_id,
            runtime=composition,
            retirement_capability=retirement_capability,
        )

    def _retire_published_kernel_runtime(
        self,
        *,
        kernel: object,
        composition: WebRuntimeComposition,
        retirement_capability: object,
    ) -> None:
        """Withdraw a completed published runtime using the terminal kernel owner."""

        self._preflight_published_kernel_runtime_retirement(
            kernel=kernel,
            composition=composition,
            retirement_capability=retirement_capability,
        )
        binding = self._binding(
            composition,
            allow_stopped_search=True,
        )
        root = binding.capability.management_root
        execution_id = binding.capability.execution_id

        # Both owner-bound service brokers were proven releasable above.  A
        # post-preflight failure poisons the retiring kernel instead of
        # pretending the old root can be reused.
        _release_v2_web_search_service(binding.search_service, self)
        _release_v2_web_open_service(binding.open_service, self)
        with self._lock:
            self._bindings.pop(composition.composition_sha256, None)
            self._gateway_capabilities.clear()
            object.__setattr__(self, "_bound_gateway", None)
            object.__setattr__(
                self,
                "_gateway_dispatch_context",
                threading.local(),
            )
        binding.search_backend._runtime_identity_authority = None
        binding.open_backend._runtime_identity_authority = None
        binding.search_backend._composition_sha256 = None
        binding.open_backend._composition_sha256 = None
        root._retire_published_runtime(
            kernel=kernel,
            execution_id=execution_id,
            runtime=composition,
            retirement_capability=retirement_capability,
        )
        object.__setattr__(self, "_capability", None)

    def _binding(
        self,
        composition: WebRuntimeComposition,
        *,
        allow_stopped_search: bool = False,
    ) -> _WebRuntimeBinding:
        if composition._authority is not self or composition._authority_nonce is not self._nonce:
            raise ToolGatewayDormantError("web composition authority is invalid")
        with self._lock:
            binding = self._bindings.get(composition.composition_sha256)
        if binding is None:
            raise ToolGatewayDormantError("web composition receipt is unknown")
        if (
            binding.composition is not composition
            or binding.repository is not composition.repository
            or binding.search_backend is not composition.search_backend
            or binding.open_backend is not composition.open_backend
            or type(binding.repository) is not B03DurableWebToolAttemptRepository
            or binding.repository is not binding.capability.repository
            or binding.repository.store is not binding.capability.store
            or binding.repository.execution_id != binding.capability.execution_id
            or binding.capability.credential_store is not binding.credential_store
            or binding.capability.control_settings is not binding.control_settings
        ):
            raise ToolGatewayDormantError("web composition object identity changed")
        current_components = _exact_web_runtime_components(
            repository=composition.repository,
            search_backend=composition.search_backend,
            open_backend=composition.open_backend,
        )
        if len(current_components) != len(binding.exact_components) or any(
            current is not frozen
            for current, frozen in zip(
                current_components,
                binding.exact_components,
                strict=True,
            )
        ):
            raise ToolGatewayDormantError("web runtime backend identity changed")
        try:
            if allow_stopped_search:
                search_service = binding.search_service
                with search_service._lock:
                    if (
                        not search_service._management_configuration_frozen
                        or not search_service._closed
                        or search_service._active_futures
                        or search_service._local_no_api_active
                    ):
                        raise WebSearchError(
                            "llm.web_search.terminal_state_invalid"
                        )
                    search_facts = (
                        search_service._management_configuration_facts_locked()
                    )
            else:
                search_facts = (
                    binding.search_service.management_configuration_facts()
                )
            open_facts = binding.open_service.management_readiness_facts()
        except Exception as error:
            raise ToolGatewayDormantError(
                "web runtime configuration is no longer ready"
            ) from error
        capability = binding.capability
        root = capability.management_root
        materialization_facts = None
        if not allow_stopped_search and type(root) is _WebRuntimeProductionRoot:
            materialization_facts = _web_execution_materialization_facts(
                root.production_composition,
                capability.execution_id,
            )
        if (
            capability.factory_kind != "production"
            or type(root) is not _WebRuntimeProductionRoot
            or capability.control_settings is not root.control_settings
            or capability.credential_store is not root.credential_store
            or capability.management_root_sha256 != root.management_sha256
            or type(capability.finalization_authority)
            is not _B12WebFinalizationAuthority
            or capability.finalization_authority._authority
            is not binding.repository._domain_authority
            or not root._owns_runtime_capability(capability, composition)
            or (
                materialization_facts is not None
                and materialization_facts
                != {
                    "admission_settings_revision": (
                        capability.admission_settings_revision
                    ),
                    "admission_task_settings_sha256": (
                        capability.admission_task_settings_sha256
                    ),
                    "route_sha256": capability.route_sha256,
                    "context_policy_sha256": capability.context_policy_sha256,
                    "budget_policy_sha256": capability.budget_policy_sha256,
                }
            )
        ):
            raise ToolGatewayDormantError(
                "web production composition root changed after freeze"
            )
        root._verify_credential_binding(
            search_service=binding.search_service,
            credential_receipt_ref=capability.credential_receipt_ref,
            credential_revision=capability.credential_revision,
        )
        if (
            search_facts != binding.search_facts
            or open_facts != binding.open_facts
            or _web_management_capability_sha256(binding.capability)
            != binding.capability.capability_sha256
            or binding.search_backend._runtime_identity_authority is not self
            or binding.open_backend._runtime_identity_authority is not self
            or binding.search_backend._composition_sha256
            != composition.composition_sha256
            or binding.open_backend._composition_sha256
            != composition.composition_sha256
            or _web_backend_direct_dispatch_allowed(binding.search_backend)
            != capability.direct_dispatch_allowed
            or _web_backend_direct_dispatch_allowed(binding.open_backend)
            != capability.direct_dispatch_allowed
        ):
            raise ToolGatewayDormantError("web runtime configuration changed after freeze")
        return binding

    def _bind_descriptors(
        self,
        composition: WebRuntimeComposition,
        descriptors: tuple[UnifiedToolDescriptor, UnifiedToolDescriptor],
    ) -> None:
        binding = self._binding(composition)
        if binding.capability.factory_kind != "production":
            raise ToolGatewayDormantError("web runtime capability kind is invalid")
        _verify_web_management_descriptor_pair(descriptors)
        digests = {item.descriptor_ref: item.descriptor_sha256 for item in descriptors}
        if set(digests) != {WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF}:
            raise ToolGatewayDormantError("web descriptor binding is incomplete")
        with self._lock:
            if binding.descriptor_sha256_by_ref and (
                binding.descriptor_sha256_by_ref != digests
            ):
                raise ToolGatewayDormantError("web descriptors were rebound")
            binding.descriptor_sha256_by_ref.update(digests)

    def verify_backend_identity(
        self,
        *,
        descriptor: UnifiedToolDescriptor,
        backend: object,
    ) -> bool:
        assets = tuple(descriptor.origin.managed_asset_refs)
        with self._lock:
            if assets == (WEB_KERNEL_MANAGED_ASSET_REF,):
                candidates = tuple(
                    item
                    for item in self._bindings.values()
                    if item.capability.factory_kind == "production"
                )
                binding = candidates[0] if len(candidates) == 1 else None
            elif len(assets) == 1 and assets[0].startswith("web-composition:"):
                composition_sha256 = assets[0].removeprefix("web-composition:")
                binding = self._bindings.get(composition_sha256)
            else:
                binding = None
        if binding is None:
            return False
        expected = (
            binding.search_backend
            if descriptor.descriptor_ref == WEB_SEARCH_DESCRIPTOR_REF
            else binding.open_backend
            if descriptor.descriptor_ref == WEB_OPEN_DESCRIPTOR_REF
            else None
        )
        if expected is not backend:
            return False
        composition = binding.composition
        if composition is None:
            return False
        if binding.capability.factory_kind == "production":
            from ..kernel import _kernel_owns_web_runtime

            root = binding.capability.management_root
            if (
                type(root) is not _WebRuntimeProductionRoot
                or not _kernel_owns_web_runtime(root.kernel, composition)
            ):
                return False
        try:
            self._binding(composition)
        except ToolGatewayDormantError:
            return False
        return (
            binding.descriptor_sha256_by_ref.get(descriptor.descriptor_ref)
            == descriptor.descriptor_sha256
        )

    def _verify_gateway_graph(
        self,
        *,
        gateway: object,
        binding: _WebRuntimeBinding,
        dispatch_capability: object | None,
    ) -> bool:
        """Recheck the exact B04/B06/B07/B09 graph at physical-call time."""

        from ..kernel import _kernel_owns_composition

        root = binding.capability.management_root
        production_composition = (
            root.production_composition
            if type(root) is _WebRuntimeProductionRoot
            else None
        )
        runtime = binding.composition
        lifecycle = getattr(production_composition, "lifecycle", None)
        lease_manager = getattr(production_composition, "lease_manager", None)
        ledger = getattr(gateway, "_ledger", None)
        budget = getattr(gateway, "_budget", None)
        projector = getattr(gateway, "_projector", None)
        artifact_service = getattr(projector, "_artifact_service", None)
        effect_verifier = getattr(gateway, "_effect_start_verifier", None)
        tool_snapshot = getattr(
            getattr(production_composition, "tool_registry", None),
            "management_snapshot",
            None,
        )
        descriptor_sha256_by_ref = {
            item.descriptor_ref: item.descriptor_sha256
            for item in getattr(tool_snapshot, "descriptors", ())
            if item.descriptor_ref
            in {WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF}
        }
        if (
            type(gateway) is not UnifiedToolExecutionGateway
            or type(binding) is not _WebRuntimeBinding
            or type(ledger) is not B03DurableToolAttemptLedger
            or gateway._ledger is not ledger
            or ledger._store is not binding.capability.store
            or ledger._execution_id != binding.capability.execution_id
            or gateway._backends.get(WEB_SEARCH_DESCRIPTOR_REF)
            is not binding.search_backend
            or gateway._backends.get(WEB_OPEN_DESCRIPTOR_REF)
            is not binding.open_backend
            or gateway._backend_identity_authorities.get(
                "workbench.web.execution"
            )
            is not self
            or type(root) is not _WebRuntimeProductionRoot
            or runtime is None
            or not _kernel_owns_composition(
                root.kernel,
                production_composition,
            )
            or type(budget) is not B06ToolBudgetAuthority
            or budget._governor
            is not getattr(production_composition, "budget_governor", None)
            or getattr(budget._view_reader, "__self__", None) is not lifecycle
            or not root.kernel._owns_tool_limit_resolver(budget._limit_resolver)
            or budget._clock is not getattr(lease_manager, "_wall_clock", None)
            or type(projector) is not ToolResultProjector
            or type(artifact_service) is not ArtifactIngressService
            or artifact_service._artifact_store is not binding.capability.store
            or artifact_service._projector_registry
            is not getattr(production_composition, "projector_registry", None)
            or artifact_service._fault_injector is not None
            or projector._source_kind_by_projector_ref
            != {WEB_OPEN_PROJECTOR_REF: ArtifactSourceKind.WEB_RESULT}
            or projector._source_uri_field_by_projector_ref
            != {WEB_OPEN_PROJECTOR_REF: "final_url"}
            or type(effect_verifier) is not B04ToolEffectStartVerifier
            or effect_verifier._reader is not lifecycle
            or gateway._clock is not getattr(lease_manager, "_wall_clock", None)
            or gateway._fault_injector is not None
            or descriptor_sha256_by_ref != binding.descriptor_sha256_by_ref
            or set(descriptor_sha256_by_ref)
            != {WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF}
        ):
            return False
        try:
            if self._binding(runtime) is not binding:
                return False
        except (ToolGatewayDormantError, ValueError):
            return False
        if dispatch_capability is None:
            return gateway._web_dispatch_capability is None
        with self._lock:
            issued = self._gateway_capabilities.get(gateway)
            bound_gateway = self._bound_gateway
        return bool(
            type(dispatch_capability) is _WebBackendDispatchCapability
            and dispatch_capability.domain == "gateway"
            and dispatch_capability.authority is self
            and dispatch_capability.gateway is gateway
            and issued is dispatch_capability
            and bound_gateway is gateway
            and gateway._web_dispatch_capability is dispatch_capability
        )

    def verify_gateway_binding(
        self,
        *,
        gateway: object,
        ledger: object,
        backends: Mapping[str, object],
        authority_map: Mapping[str, object],
        _issue=_issue_web_backend_dispatch_capability,
    ) -> _WebBackendDispatchCapability | None:
        from ..kernel import _kernel_owns_composition

        with self._lock:
            bindings = tuple(self._bindings.values())
        if len(bindings) != 1:
            return None
        binding = bindings[0]
        if not self._verify_gateway_graph(
            gateway=gateway,
            binding=binding,
            dispatch_capability=None,
        ):
            return None
        root = binding.capability.management_root
        composition = (
            root.production_composition
            if type(root) is _WebRuntimeProductionRoot
            else None
        )
        budget = getattr(gateway, "_budget", None)
        projector = getattr(gateway, "_projector", None)
        artifact_service = getattr(projector, "_artifact_service", None)
        effect_verifier = getattr(gateway, "_effect_start_verifier", None)
        lifecycle = getattr(composition, "lifecycle", None)
        lease_manager = getattr(composition, "lease_manager", None)
        tool_snapshot = getattr(
            getattr(composition, "tool_registry", None),
            "management_snapshot",
            None,
        )
        descriptor_sha256_by_ref = {
            item.descriptor_ref: item.descriptor_sha256
            for item in getattr(tool_snapshot, "descriptors", ())
            if item.descriptor_ref
            in {WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF}
        }
        if (
            type(gateway) is not UnifiedToolExecutionGateway
            or type(ledger) is not B03DurableToolAttemptLedger
            or ledger._store is not binding.capability.store
            or ledger._execution_id != binding.capability.execution_id
            or backends.get(WEB_SEARCH_DESCRIPTOR_REF) is not binding.search_backend
            or backends.get(WEB_OPEN_DESCRIPTOR_REF) is not binding.open_backend
            or authority_map.get("workbench.web.execution") is not self
            or type(root) is not _WebRuntimeProductionRoot
            or not _kernel_owns_composition(root.kernel, composition)
            or type(budget) is not B06ToolBudgetAuthority
            or budget._governor is not getattr(composition, "budget_governor", None)
            or getattr(budget._view_reader, "__self__", None) is not lifecycle
            or not root.kernel._owns_tool_limit_resolver(budget._limit_resolver)
            or type(projector) is not ToolResultProjector
            or type(artifact_service) is not ArtifactIngressService
            or artifact_service._artifact_store is not binding.capability.store
            or artifact_service._projector_registry
            is not getattr(composition, "projector_registry", None)
            or artifact_service._fault_injector is not None
            or projector._source_kind_by_projector_ref
            != {WEB_OPEN_PROJECTOR_REF: ArtifactSourceKind.WEB_RESULT}
            or projector._source_uri_field_by_projector_ref
            != {WEB_OPEN_PROJECTOR_REF: "final_url"}
            or type(effect_verifier) is not B04ToolEffectStartVerifier
            or effect_verifier._reader is not lifecycle
            or getattr(gateway, "_clock", None)
            is not getattr(lease_manager, "_wall_clock", None)
            or getattr(gateway, "_fault_injector", None) is not None
            or descriptor_sha256_by_ref != binding.descriptor_sha256_by_ref
            or set(descriptor_sha256_by_ref)
            != {WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF}
        ):
            return None
        try:
            composition = binding.composition
            if composition is None:
                return None
            self._binding(composition)
        except (ToolGatewayDormantError, ValueError):
            return None
        with self._lock:
            if (
                self._bound_gateway is not None
                or gateway in self._gateway_capabilities
            ):
                return None
            capability = _issue(
                domain="gateway",
                backend=None,
                authority=self,
                gateway=gateway,
            )
            self._gateway_capabilities[gateway] = capability
            object.__setattr__(self, "_bound_gateway", gateway)
        return capability

    def _verify_backend_dispatch_capability(
        self,
        *,
        capability: _WebBackendDispatchCapability,
        backend: WebToolExecutionBackend,
    ) -> bool:
        if (
            type(capability) is not _WebBackendDispatchCapability
            or capability.domain != "gateway"
            or capability.authority is not self
            or capability.gateway is None
        ):
            return False
        with self._lock:
            issued = self._gateway_capabilities.get(capability.gateway)
            bindings = tuple(self._bindings.values())
        if issued is not capability or len(bindings) != 1:
            return False
        binding = bindings[0]
        active = getattr(self._gateway_dispatch_context, "active", None)
        return (
            backend in {binding.search_backend, binding.open_backend}
            and active == (capability, capability.gateway, backend)
        )

    def _invoke_gateway_backend(
        self,
        *,
        gateway: object,
        backend: object,
        operation: Literal["query", "execute", "reconcile"],
        request: ToolBackendRequest,
        context: ToolBackendExecutionContext,
        dispatch_capability: object,
    ) -> ToolBackendOutcome | None:
        context.assert_request(request)
        with self._lock:
            issued = self._gateway_capabilities.get(gateway)
            if (
                type(dispatch_capability) is not _WebBackendDispatchCapability
                or issued is not dispatch_capability
                or self._bound_gateway is not gateway
            ):
                raise ToolGatewayDormantError(
                    "web backend dispatch lacks its exact B09 gateway"
                )
            bindings = tuple(self._bindings.values())
        if len(bindings) != 1:
            raise ToolGatewayDormantError("web backend dispatch authority is ambiguous")
        binding = bindings[0]
        root = binding.capability.management_root
        composition = binding.composition
        if (
            type(root) is not _WebRuntimeProductionRoot
            or composition is None
            or not root.kernel._owns_web_gateway(gateway, composition)
            or not self._verify_gateway_graph(
                gateway=gateway,
                binding=binding,
                dispatch_capability=dispatch_capability,
            )
        ):
            raise ToolGatewayDormantError(
                "web backend dispatch lacks the kernel-owned B09 graph"
            )
        expected = (
            binding.search_backend
            if request.descriptor_ref == WEB_SEARCH_DESCRIPTOR_REF
            else binding.open_backend
            if request.descriptor_ref == WEB_OPEN_DESCRIPTOR_REF
            else None
        )
        if backend is not expected:
            raise ToolGatewayDormantError("web backend dispatch identity is foreign")
        self._binding(composition)
        record = gateway._ledger.read(request.attempt_ref)
        lifecycle_view = root.production_composition.lifecycle.read_lifecycle_view(
            request.execution_id
        )
        session = lifecycle_view.current_session
        from ..admission import _b04_b09_gateway_recovery_is_current

        startup_recovery = _b04_b09_gateway_recovery_is_current(
            gateway,
            request.execution_id,
        )
        if startup_recovery and operation != "query":
            raise ToolGatewayDormantError(
                "B09 startup recovery may only query durable B12 outcomes"
            )
        allowed_phases = {
            "query": {
                GatewayAttemptPhase.DISPATCH_CLAIMED,
                GatewayAttemptPhase.EXECUTING,
                GatewayAttemptPhase.OUTCOME_UNKNOWN,
            },
            "execute": {GatewayAttemptPhase.EXECUTING},
            "reconcile": {GatewayAttemptPhase.OUTCOME_UNKNOWN},
        }
        if record is None:
            raise ToolGatewayDormantError(
                "web dispatch Attempt is absent"
            )
        attempt_failures = tuple(
            code
            for code, failed in (
                ("backend_request", record.backend_request != request),
                (
                    "phase",
                    record.phase not in allowed_phases.get(operation, set()),
                ),
                ("authorization", not record.authorization.allowed),
                ("reservation", record.reservation is None),
                (
                    "dispatch",
                    record.dispatch is None
                    and not (
                        operation == "query"
                        and record.phase
                        is GatewayAttemptPhase.DISPATCH_CLAIMED
                    ),
                ),
                (
                    "execution",
                    record.invocation.execution_id != request.execution_id,
                ),
                ("generation", record.invocation.generation != request.generation),
                (
                    "descriptor_ref",
                    record.invocation.descriptor_ref != request.descriptor_ref,
                ),
                ("attempt_ref", record.invocation.attempt_ref != request.attempt_ref),
                ("call_ref", record.invocation.call_ref != request.call_ref),
                (
                    "effect_receipt_ref",
                    record.effect_start_verification.b04_effect_receipt_ref
                    != request.effect_receipt_ref,
                ),
                (
                    "effect_receipt_sha256",
                    record.effect_start_verification.b04_effect_receipt_sha256
                    != request.effect_receipt_sha256,
                ),
                (
                    "registry",
                    record.frozen_envelope.management_registry_sha256
                    != root.production_composition._tool_registry_sha256,
                ),
                (
                    "descriptor_sha256",
                    record.descriptor_sha256
                    != binding.descriptor_sha256_by_ref.get(
                        request.descriptor_ref
                    ),
                ),
            )
            if failed
        )
        if attempt_failures:
            raise ToolGatewayDormantError(
                "web dispatch is not the current same-root Attempt:"
                + ",".join(attempt_failures)
            )
        if (
            lifecycle_view.execution_id != request.execution_id
            or lifecycle_view.generation != request.generation
        ):
            raise ToolGatewayDormantError(
                "web dispatch is not the current Task generation"
            )
        if not startup_recovery and (
            session is None
            or session.lease_id is None
            or session.owner != record.invocation.owner
            or session.owner.task_execution_id != request.execution_id
            or session.owner.identity != lifecycle_view.main_agent.identity
            or session.generation != request.generation
            or session.lease_generation != request.generation
            or session.session_id != lifecycle_view.main_agent.current_session_id
        ):
            raise ToolGatewayDormantError(
                "web dispatch is not the current same-root Main lease"
            )
        try:
            gateway._reverify_record_effect(record)
        except Exception as error:
            raise ToolGatewayDormantError(
                "web dispatch lost its exact protected B04 receipt"
            ) from error
        if getattr(self._gateway_dispatch_context, "active", None) is not None:
            raise ToolGatewayDormantError("nested web gateway dispatch is forbidden")
        self._gateway_dispatch_context.active = (
            dispatch_capability,
            gateway,
            expected,
        )
        try:
            if operation == "query":
                return expected._query_impl(
                    request,
                    context=context,
                    _dispatch_capability=dispatch_capability,
                )
            if operation == "execute":
                return expected._execute_impl(
                    request,
                    context=context,
                    _dispatch_capability=dispatch_capability,
                )
            if operation == "reconcile":
                return expected._reconcile_impl(
                    request,
                    context=context,
                    _dispatch_capability=dispatch_capability,
                )
            raise ToolGatewayDormantError("web backend dispatch operation is invalid")
        finally:
            del self._gateway_dispatch_context.active


def _web_runtime_authority_can_claim_service(
    authority: object,
    *,
    service: object,
    kind: Literal["search", "open"],
) -> bool:
    from ..task_runtime_web import current_web_authority_can_claim
    if current_web_authority_can_claim(authority, service=service, kind=kind):
        return True
    if type(authority) is not WebRuntimeManagementAuthority:
        return False
    with authority._lock:
        bindings = tuple(authority._bindings.values())
    return any(
        binding.capability.factory_kind == "production"
        and (
            binding.search_service is service
            if kind == "search"
            else binding.open_service is service
        )
        for binding in bindings
    )


def _web_runtime_authority_can_invoke_service(
    authority: object,
    *,
    service: object,
    backend: object,
    dispatch_capability: object,
    kind: Literal["search", "open"],
) -> bool:
    from ..task_runtime_web import current_web_authority_can_invoke
    if current_web_authority_can_invoke(authority, service=service, backend=backend,
                                      dispatch_capability=dispatch_capability, kind=kind):
        return True
    if (
        type(authority) is not WebRuntimeManagementAuthority
        or type(backend) is not WebToolExecutionBackend
        or not authority._verify_backend_dispatch_capability(
            capability=dispatch_capability,
            backend=backend,
        )
    ):
        return False
    with authority._lock:
        bindings = tuple(authority._bindings.values())
    return any(
        binding.capability.factory_kind == "production"
        and (
            binding.search_backend is backend
            and binding.search_service is service
            if kind == "search"
            else binding.open_backend is backend
            and binding.open_service is service
        )
        for binding in bindings
    )


@dataclass(frozen=True, slots=True)
class WebRuntimeComposition:
    """Unforgeable management receipt for one exact frozen web runtime."""

    repository: WebToolAttemptRepository
    search_backend: WebToolExecutionBackend
    open_backend: WebToolExecutionBackend
    composition_sha256: str
    _authority: WebRuntimeManagementAuthority
    _authority_nonce: object

    @classmethod
    def create(
        cls,
        *,
        authority: WebRuntimeManagementAuthority,
        repository: WebToolAttemptRepository,
        search_backend: WebToolExecutionBackend,
        open_backend: WebToolExecutionBackend,
    ) -> WebRuntimeComposition:
        if type(authority) is not WebRuntimeManagementAuthority:
            raise ToolGatewayDormantError("web runtime authority is missing")
        return authority._compose(
            repository=repository,
            search_backend=search_backend,
            open_backend=open_backend,
        )

    @property
    def backend_identity_authority(self) -> WebRuntimeManagementAuthority:
        binding = self._authority._binding(self)
        if binding.capability.factory_kind == "production":
            raise ToolGatewayDormantError(
                "production web dispatch authority is held by the unique kernel"
            )
        return self._authority

    def _backend_identity_authority_for_kernel(
        self,
        kernel: object,
    ) -> WebRuntimeManagementAuthority:
        from ..kernel import (
            _kernel_can_issue_web_runtime,
            _kernel_owns_web_runtime,
        )

        binding = self._authority._binding(self)
        if (
            binding.capability.factory_kind != "production"
            or not (
                _kernel_owns_web_runtime(kernel, self)
                or _kernel_can_issue_web_runtime(
                    kernel,
                    management_root=binding.capability.management_root,
                    execution_id=binding.capability.execution_id,
                    runtime=self,
                )
            )
            or binding.capability.management_root.kernel is not kernel
        ):
            raise ToolGatewayDormantError(
                "production web dispatch authority belongs to another kernel"
            )
        return self._authority

    @property
    def finalization_authority(self) -> _B12WebFinalizationAuthority:
        binding = self._authority._binding(self)
        if binding.capability.factory_kind == "production":
            raise ToolGatewayDormantError(
                "production B12 finalization authority is held by the unique kernel"
            )
        authority = binding.capability.finalization_authority
        if type(authority) is not _B12WebFinalizationAuthority:
            raise ToolGatewayDormantError(
                "test web composition has no production finalization authority"
            )
        return authority

    def _finalization_authority_for_kernel(
        self,
        kernel: object,
    ) -> _B12WebFinalizationAuthority:
        from ..kernel import (
            _kernel_can_issue_web_runtime,
            _kernel_owns_web_runtime,
        )

        binding = self._authority._binding(self)
        authority = binding.capability.finalization_authority
        if (
            binding.capability.factory_kind != "production"
            or not (
                _kernel_owns_web_runtime(kernel, self)
                or _kernel_can_issue_web_runtime(
                    kernel,
                    management_root=binding.capability.management_root,
                    execution_id=binding.capability.execution_id,
                    runtime=self,
                )
            )
            or binding.capability.management_root.kernel is not kernel
            or type(authority) is not _B12WebFinalizationAuthority
        ):
            raise ToolGatewayDormantError(
                "B12 finalization authority belongs to another kernel"
            )
        return authority

    def recover_open_attempts(
        self,
        gateway: object,
    ) -> tuple[ToolCallResultPair, ...]:
        """Bounded startup closure for the exact same-Task B09 gateway."""

        from .execution_gateway import UnifiedToolExecutionGateway

        binding = self._authority._binding(self)
        ledger = getattr(gateway, "_ledger", None)
        if (
            type(gateway) is not UnifiedToolExecutionGateway
            or type(ledger) is not B03DurableToolAttemptLedger
            or ledger._store is not binding.capability.store
            or ledger._execution_id != binding.capability.execution_id
            or gateway._backends.get(WEB_SEARCH_DESCRIPTOR_REF)
            is not binding.search_backend
            or gateway._backends.get(WEB_OPEN_DESCRIPTOR_REF)
            is not binding.open_backend
            or gateway._backend_identity_authorities.get(
                "workbench.web.execution"
            )
            is not self._authority
            or gateway._web_dispatch_capability is None
        ):
            raise ToolGatewayDormantError(
                "web startup recovery lacks its exact same-Task B09 gateway"
            )
        initial = ledger.list_open_attempts()
        if not initial:
            return ()
        pairs: list[ToolCallResultPair] = []
        maximum_rounds = len(initial) * 3
        for _round in range(maximum_rounds):
            before = tuple(
                (item.invocation.attempt_ref, item.record_sha256)
                for item in ledger.list_open_attempts()
            )
            if not before:
                return tuple(pairs)
            pairs.extend(gateway.recover_open_attempts())
            after_records = ledger.list_open_attempts()
            after = tuple(
                (item.invocation.attempt_ref, item.record_sha256)
                for item in after_records
            )
            if not after:
                return tuple(pairs)
            if after == before:
                raise ToolGatewayDormantError(
                    "web startup recovery made no durable progress"
                )
        raise ToolGatewayDormantError(
            "web startup recovery exceeded its exact Attempt bound"
        )

    def validate(self) -> None:
        self._authority._binding(self)

    def __copy__(self):
        raise TypeError("web runtime composition receipt cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("web runtime composition receipt cannot be copied")

    def __reduce__(self):
        raise TypeError("web runtime composition receipt cannot be serialized")


def _compose_frozen_web_runtime_impl(
    *,
    management_root: object | None,
    store: TaskExecutionStore,
    repository: B03DurableWebToolAttemptRepository,
    search_backend: WebToolExecutionBackend,
    open_backend: WebToolExecutionBackend,
    search_service: WebSearchService,
    open_service: WebOpenService,
    admission_settings_revision: int,
    admission_task_settings_sha256: str,
    route_sha256: str,
    context_policy_sha256: str,
    budget_policy_sha256: str,
    credential_receipt_ref: str,
    credential_revision: int,
    credential_store: CredentialStore | None,
    control_settings: ControlSettingsService | None,
    _issue: Callable[[_WebRuntimeManagementCapability], WebRuntimeManagementAuthority],
) -> WebRuntimeComposition:
    """Mint one exact canonical-kernel-owned production receipt."""

    if type(management_root) is not _WebRuntimeProductionRoot:
        raise ToolGatewayDormantError(_WEB_PRODUCTION_COMPOSER_DORMANT)
    production_root = management_root
    try:
        production_root._verify_integrity()
    except Exception as error:
        raise ToolGatewayDormantError(_WEB_PRODUCTION_COMPOSER_DORMANT) from error

    if (
        type(store) is not TaskExecutionStore
        or type(repository) is not B03DurableWebToolAttemptRepository
        or repository.store is not store
        or type(search_backend) is not WebToolExecutionBackend
        or type(open_backend) is not WebToolExecutionBackend
        or search_backend._repository is not repository
        or open_backend._repository is not repository
        or search_backend._search_service is not search_service
        or open_backend._open_service is not open_service
        or type(search_service) is not WebSearchService
        or type(open_service) is not WebOpenService
        or isinstance(admission_settings_revision, bool)
        or admission_settings_revision < 1
        or not re.fullmatch(
            r"[0-9a-f]{64}", admission_task_settings_sha256
        )
        or not re.fullmatch(r"[0-9a-f]{64}", route_sha256)
        or not re.fullmatch(r"[0-9a-f]{64}", context_policy_sha256)
        or not re.fullmatch(r"[0-9a-f]{64}", budget_policy_sha256)
        or not credential_receipt_ref
        or len(credential_receipt_ref) > 192
        or isinstance(credential_revision, bool)
        or credential_revision < 0
        or _web_backend_direct_dispatch_allowed(search_backend)
        != _web_backend_direct_dispatch_allowed(open_backend)
        or repository.test_only
        or repository._domain_authority.domain != "production"
        or not production_root._owns_web_attempt_domain_authority(
            repository.execution_id,
            repository._domain_authority,
        )
        or store is not production_root.store
        or credential_store is not production_root.credential_store
        or control_settings is not production_root.control_settings
        or _web_execution_materialization_facts(
            production_root.production_composition,
            repository.execution_id,
        )
        != {
            "admission_settings_revision": admission_settings_revision,
            "admission_task_settings_sha256": (
                admission_task_settings_sha256
            ),
            "route_sha256": route_sha256,
            "context_policy_sha256": context_policy_sha256,
            "budget_policy_sha256": budget_policy_sha256,
        }
        or _web_backend_direct_dispatch_allowed(search_backend)
        or search_backend._clock is not _system_clock_ms
        or open_backend._clock is not _system_clock_ms
        or search_backend._fault_injector is not None
        or open_backend._fault_injector is not None
    ):
        raise ToolGatewayDormantError(
            "web runtime management capability inputs are invalid"
        )
    try:
        search_facts = search_service.freeze_management_configuration()
        open_facts = open_service.management_readiness_facts()
    except Exception as error:
        raise ToolGatewayDormantError(
            "web runtime management components are not ready"
        ) from error
    exact_components = _exact_web_runtime_components(
        repository=repository,
        search_backend=search_backend,
        open_backend=open_backend,
    )
    configuration_values: dict[str, JsonValue] = {
        "schema_version": "1.0",
        "repository_authority_ref": repository.authority_ref,
        "repository_execution_id": repository.execution_id,
        "admission_settings_revision": admission_settings_revision,
        "admission_task_settings_sha256": admission_task_settings_sha256,
        "route_sha256": route_sha256,
        "context_policy_sha256": context_policy_sha256,
        "budget_policy_sha256": budget_policy_sha256,
        "credential_receipt_ref": credential_receipt_ref,
        "credential_revision": credential_revision,
        "factory_kind": "production",
        "management_root_sha256": production_root.management_sha256,
        "direct_dispatch_allowed": _web_backend_direct_dispatch_allowed(
            search_backend
        ),
        "search_service": search_facts,
        "open_service": open_facts,
    }
    configuration_sha256 = canonical_tool_sha256(configuration_values)
    capability_values = {
        **configuration_values,
        "configuration_sha256": configuration_sha256,
    }
    capability_sha256 = canonical_tool_sha256(capability_values)
    finalization_authority = _B12WebFinalizationAuthority(
        store=store,
        execution_id=repository.execution_id,
        authority=repository._domain_authority,
    )
    capability = _WebRuntimeManagementCapability(
        management_root=management_root,
        store=store,
        repository=repository,
        execution_id=repository.execution_id,
        search_backend=search_backend,
        open_backend=open_backend,
        search_service=search_service,
        open_service=open_service,
        exact_components=exact_components,
        search_facts=search_facts,
        open_facts=open_facts,
        admission_settings_revision=admission_settings_revision,
        admission_task_settings_sha256=admission_task_settings_sha256,
        route_sha256=route_sha256,
        context_policy_sha256=context_policy_sha256,
        budget_policy_sha256=budget_policy_sha256,
        credential_receipt_ref=credential_receipt_ref,
        credential_revision=credential_revision,
        configuration_sha256=configuration_sha256,
        capability_sha256=capability_sha256,
        management_root_sha256=production_root.management_sha256,
        direct_dispatch_allowed=_web_backend_direct_dispatch_allowed(search_backend),
        credential_store=credential_store,
        control_settings=control_settings,
        finalization_authority=finalization_authority,
        factory_kind="production",
    )
    authority = _issue(capability)
    return WebRuntimeComposition.create(
        authority=authority,
        repository=repository,
        search_backend=search_backend,
        open_backend=open_backend,
    )


def _build_exact_production_web_runtime_composer(implementation, issue):
    def compose(**kwargs) -> WebRuntimeComposition:
        return implementation(_issue=issue, **kwargs)

    return compose


_compose_frozen_web_runtime = _build_exact_production_web_runtime_composer(
    _compose_frozen_web_runtime_impl,
    _issue_exact_production_web_runtime_authority,
)
del _compose_frozen_web_runtime_impl
del _build_exact_production_web_runtime_composer
del _issue_exact_production_web_runtime_authority


def _build_web_runtime_production_root_factory(issue):
    def create(
        *,
        kernel: object,
        credential_store: CredentialStore,
        control_settings: ControlSettingsService,
    ) -> _WebRuntimeProductionRoot:
        """Issue the sole B12 root held by the already-issued G1 kernel."""

        from ..kernel import _kernel_is_issued

        if (
            not _kernel_is_issued(kernel)
            or type(credential_store) is not CredentialStore
            or type(control_settings) is not ControlSettingsService
        ):
            raise ToolGatewayDormantError(_WEB_PRODUCTION_COMPOSER_DORMANT)
        composition = kernel.composition
        sealed_secret_port = composition.task_store._bind_b03_sealed_secret_port(
            kernel
        )
        return issue(
            production_composition=composition,
            credential_store=credential_store,
            control_settings=control_settings,
            kernel=kernel,
            sealed_secret_port=sealed_secret_port,
        )

    return create


_create_web_runtime_production_root = _build_web_runtime_production_root_factory(
    _issue_web_runtime_production_root
)


def _create_managed_web_runtime_composition_for_kernel(
    *,
    kernel: object,
    management_root: object,
    execution_id: str,
    search_service: WebSearchService,
    open_service: WebOpenService,
) -> WebRuntimeComposition:
    """Kernel-staging production factory; no caller can retain its issuer."""

    from ..kernel import _kernel_can_issue_web_runtime

    if (
        type(management_root) is not _WebRuntimeProductionRoot
        or type(search_service) is not WebSearchService
        or type(open_service) is not WebOpenService
        or not execution_id
        or not _kernel_can_issue_web_runtime(
            kernel,
            management_root=management_root,
            execution_id=execution_id,
        )
    ):
        raise ToolGatewayDormantError(_WEB_PRODUCTION_COMPOSER_DORMANT)
    management_root._verify_integrity()
    credential_receipt_ref, credential_revision = (
        management_root._credential_binding(search_service)
    )
    try:
        open_service.management_readiness_facts()
    except Exception as error:
        raise ToolGatewayDormantError(
            "web runtime management components are not ready"
        ) from error
    domain_authority = management_root._take_web_attempt_domain_authority(
        execution_id
    )
    repository = B03DurableWebToolAttemptRepository(
        store=management_root.store,
        execution_id=execution_id,
        _domain_authority=domain_authority,
    )
    search_backend = WebToolExecutionBackend(
        descriptor_ref=WEB_SEARCH_DESCRIPTOR_REF,
        repository=repository,
        search_service=search_service,
    )
    open_backend = WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=repository,
        open_service=open_service,
    )
    materialization_facts = _web_execution_materialization_facts(
        management_root.production_composition,
        execution_id,
    )
    return _compose_frozen_web_runtime(
        management_root=management_root,
        store=management_root.store,
        repository=repository,
        search_backend=search_backend,
        open_backend=open_backend,
        search_service=search_service,
        open_service=open_service,
        admission_settings_revision=int(
            materialization_facts["admission_settings_revision"]
        ),
        admission_task_settings_sha256=str(
            materialization_facts["admission_task_settings_sha256"]
        ),
        route_sha256=str(materialization_facts["route_sha256"]),
        context_policy_sha256=str(
            materialization_facts["context_policy_sha256"]
        ),
        budget_policy_sha256=str(
            materialization_facts["budget_policy_sha256"]
        ),
        credential_receipt_ref=credential_receipt_ref,
        credential_revision=credential_revision,
        credential_store=management_root.credential_store,
        control_settings=management_root.control_settings,
    )


def create_managed_web_runtime_composition(
    *,
    management_root: object,
    execution_id: str,
    search_service: WebSearchService,
    open_service: WebOpenService,
) -> WebRuntimeComposition:
    """Compatibility probe; production composition is unique-kernel-only."""

    del management_root, execution_id, search_service, open_service
    raise ToolGatewayDormantError(_WEB_PRODUCTION_COMPOSER_DORMANT)


del _reopen_production_web_attempt_domain_authority
del _reopen_production_web_writer_authority
del _build_web_attempt_authority_broker
del _load_or_create_production_web_writer_authority
del _bind_production_web_writer_loader
del _production_web_writer_loader
del _issue_web_runtime_production_root
del _build_web_runtime_production_root_broker
del _build_web_runtime_production_root_factory
del _issue_web_backend_dispatch_capability
del _consume_web_runtime_management_ticket
del _build_web_runtime_authority_broker
del _build_web_backend_dispatch_capability_issuer


def _web_management_capability_sha256(
    capability: _WebRuntimeManagementCapability,
) -> str:
    return canonical_tool_sha256(
        {
            "schema_version": "1.0",
            "repository_authority_ref": capability.repository.authority_ref,
            "repository_execution_id": capability.execution_id,
            "admission_settings_revision": (
                capability.admission_settings_revision
            ),
            "admission_task_settings_sha256": (
                capability.admission_task_settings_sha256
            ),
            "route_sha256": capability.route_sha256,
            "context_policy_sha256": capability.context_policy_sha256,
            "budget_policy_sha256": capability.budget_policy_sha256,
            "credential_receipt_ref": capability.credential_receipt_ref,
            "credential_revision": capability.credential_revision,
            "factory_kind": capability.factory_kind,
            "management_root_sha256": capability.management_root_sha256,
            "direct_dispatch_allowed": capability.direct_dispatch_allowed,
            "search_service": capability.search_facts,
            "open_service": capability.open_facts,
            "configuration_sha256": capability.configuration_sha256,
        }
    )


def _exact_web_runtime_components(
    *,
    repository: WebToolAttemptRepository,
    search_backend: WebToolExecutionBackend,
    open_backend: WebToolExecutionBackend,
) -> tuple[object, ...]:
    search_service = search_backend._search_service
    open_service = open_backend._open_service
    if search_service is None or open_service is None:
        raise ToolGatewayDormantError("web runtime services are incomplete")
    return (
        repository,
        search_backend,
        search_backend._clock,
        search_backend._fault_injector,
        open_backend,
        open_backend._clock,
        open_backend._fault_injector,
        search_service,
        search_service._settings,
        search_service._http_transport,
        search_service._monotonic_clock,
        search_service._so360_runner,
        open_service,
        open_service._limits,
        open_service._transport,
        open_service._resolver,
        open_service._readers,
        open_service._robots_policy,
        open_service._supervisor,
        open_service._monotonic_clock,
        open_service._wall_clock_ms,
    )


def create_web_tool_descriptors(
    *,
    runtime_composition: WebRuntimeComposition | None = None,
    production_kernel_managed: bool = False,
    production_health_state: ToolAvailabilityState | None = None,
    production_health_reason: str | None = None,
    checked_at_unix_ms: int | None = None,
) -> tuple[UnifiedToolDescriptor, UnifiedToolDescriptor]:
    if runtime_composition is not None and production_kernel_managed:
        raise ValueError(
            "web descriptors cannot be both runtime-derived and pre-sealed"
        )
    if not production_kernel_managed and (
        production_health_state is not None
        or production_health_reason is not None
    ):
        raise ValueError(
            "web descriptor health override requires kernel management"
        )
    if runtime_composition is not None:
        binding = runtime_composition._authority._binding(runtime_composition)
        if binding.capability.factory_kind == "production":
            root = binding.capability.management_root
            snapshot = root.production_composition.tool_registry.management_snapshot
            descriptors = tuple(
                item
                for item in snapshot.descriptors
                if item.descriptor_ref
                in {WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF}
            )
            _verify_web_management_descriptor_pair(descriptors)
            runtime_composition._authority._bind_descriptors(
                runtime_composition,
                descriptors,
            )
            return descriptors
    checked_at = (
        time.time_ns() // 1_000_000
        if checked_at_unix_ms is None
        else checked_at_unix_ms
    )
    if runtime_composition is not None:
        runtime_composition.validate()
    if production_kernel_managed:
        state = production_health_state or ToolAvailabilityState.AVAILABLE
        reason = production_health_reason
    elif runtime_composition is not None:
        state = ToolAvailabilityState.AVAILABLE
        reason = None
    else:
        state = ToolAvailabilityState.DORMANT
        reason = "llm.workbench.v2.web_composer_missing"
    health = ToolHealthSnapshot.create(
        state=state,
        health_revision=1,
        checked_at_unix_ms=checked_at,
        reason_code=reason,
    )
    origin = ToolOriginDescriptor.create(
        source_kind=ToolSourceKind.COMMON,
        origin_ref="workbench.common.web",
        origin_authority_ref="workbench.web.management",
        execution_authority_ref="workbench.web.execution",
        package_id=None,
        package_version=None,
        package_digest=None,
        package_handler_ref=None,
        package_host_operation=None,
        mcp_server_ref=None,
        mcp_configuration_sha256=None,
        skill_ref=None,
        delegated_descriptor_ref=None,
        managed_asset_refs=(
            (WEB_KERNEL_MANAGED_ASSET_REF,)
            if production_kernel_managed
            else ()
            if runtime_composition is None
            else (f"web-composition:{runtime_composition.composition_sha256}",)
        ),
    )
    security = ToolSecurityDescriptor.create(
        authorization_policy_ref="workbench.web.public-read.v1",
        permission_authority_ref="workbench.task-capability-envelope",
        permission_refs=("network.public_http_read",),
        sandbox_policy_ref="workbench.web.no-local-targets.v1",
        network_policy_ref="workbench.web.pinned-public-dns.v1",
        credential_authority_ref=None,
        secret_material_visible_to_model=False,
    )
    common = {
        "descriptor_version": 1,
        "origin": origin,
        "security": security,
        "effect_class": ToolEffectClass.READ_ONLY,
        "idempotency_semantics": ToolIdempotencySemantics.QUERY_BEFORE_RETRY,
        "concurrency_class_ref": "workbench.web.direct-read",
        "cost_class_ref": "workbench.web.network-read",
        "rate_scope_ref": "workbench.web.site-origin",
        "retry_policy_ref": "workbench.web.query-before-read-retry.v1",
        "timeout_ms": 30_000,
        "cancellation_semantics": ToolCancellationSemantics.COOPERATIVE,
        "output_projector_revision": WEB_PROJECTOR_REVISION,
        "required_capability_refs": ("workbench.web.research",),
        "provided_capability_refs": (),
        "progressive_disclosure_tags": (WEB_INITIAL_DISCLOSURE_TAG,),
        "health": health,
    }
    search = UnifiedToolDescriptor.create(
        descriptor_ref=WEB_SEARCH_DESCRIPTOR_REF,
        display_name="联网搜索",
        description=(
            "发现公开网页来源；搜索摘要不能作为网页正文证据。使用北辰中枢登记、工作台当前已刷新的搜索渠道快照。"
            "当前渠道已确认为DeepSeek时，query最多128个Unicode字符，包含空格与操作符；"
            "支持site:限定站点，多站点写site:a.org OR site:b.org；-site:排除站点，"
            '-词和-"短语"排除内容，"精确短语"保留引号内文本；'
            "lang:zh,en限定语言，after:和before:接年份或YYYY-MM-DD限定发布时间。"
            '组合示例：索引 "向量 检索" site:postgresql.org lang:en after:2025 before:2027。'
            "渠道未知先用普通关键词，不保证360或其他渠道支持这些语法；"
            "可由本工具真实回执的backend/provider确认渠道。"
            "只填写本工具原query、limit等参数，不填写API的count、Key、端点或原始用户问题；"
            "Key及渠道不能由搜索词或模型输入选择。过长缩短后重提，不猜结果或静默换渠道。"
            + (
                f"首查传query、intent和query_cluster；query必须在同一组内（合并空白后比较，"
                f"最多{WEB_SEARCH_QUERY_CLUSTER_LIMIT}个不重复查询，通常写[query]即可）。"
                "续页用pagination.next_call，不传intent或query_cluster；快照仅在当前任务内临时可用。"
                "Interactive续页还须回显原query供现有授权核对；不是新查询，不访问上游。"
                "工具失败先看回执状态和error；若有result，查看failure_code、correction或feedback。"
                "修正后可在同一任务继续，不把失败当未命中。"
                + SEARCH_STRATEGY_GUIDANCE
                if production_kernel_managed
                else ""
            )
        ),
        input_schema=_search_input_schema(paginated=production_kernel_managed),
        output_schema=_search_output_schema(paginated=production_kernel_managed),
        output_projector_ref=WEB_SEARCH_PROJECTOR_REF,
        **common,
    )
    opened = UnifiedToolDescriptor.create(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        display_name="读取网页",
        description="通过托管的安全读取器直接读取一个公开 HTTP(S) 网页。",
        input_schema=_open_input_schema(),
        output_schema=_open_output_schema(),
        output_projector_ref=WEB_OPEN_PROJECTOR_REF,
        **common,
    )
    descriptors = tuple(
        sorted((search, opened), key=lambda item: item.descriptor_ref)
    )
    if runtime_composition is not None:
        runtime_composition._authority._bind_descriptors(
            runtime_composition,
            descriptors,
        )
    return descriptors


def create_web_tool_attempt_reservation_profiles(
    descriptors: Sequence[UnifiedToolDescriptor],
) -> tuple[ToolAttemptReservationProfile, ToolAttemptReservationProfile]:
    """Compile the frozen, per-Attempt budget shapes for the B12 pair."""

    _verify_web_management_descriptor_pair(descriptors, require_available=False)
    by_ref = {item.descriptor_ref: item for item in descriptors}
    open_limits = WebOpenLimits()
    open_artifact_bytes = (
        4 * ((open_limits.max_decompressed_bytes + 2) // 3)
        + 6 * open_limits.max_parser_bytes
        + (open_limits.max_redirects + 1)
        * open_limits.max_response_header_bytes
        + 1_048_576
    )
    shapes = {
        WEB_SEARCH_DESCRIPTOR_REF: BudgetLimitVector.from_overrides(
            wall_time_ms=30_000,
            active_time_ms=30_000,
            tool_cost_units=16,
            search_queries=4,
            page_reads=13,
            site_rate_units=16,
            tool_retries=63,
            step_working_set_bytes=8 * 1_048_576,
            **tool_result_reservation_bytes(
                canonical_max_bytes=4 * 1_048_576,
                policy=_web_projection_policy(by_ref[WEB_SEARCH_DESCRIPTOR_REF].output_projector_ref),
                backend_database_write_max_bytes=(
                    4 * 1_048_576 + _WEB_MAX_LOGICAL_OUTCOME_METADATA_BYTES
                ),
            ),
        ),
        WEB_OPEN_DESCRIPTOR_REF: BudgetLimitVector.from_overrides(
            wall_time_ms=30_000,
            active_time_ms=30_000,
            tool_cost_units=18,
            page_reads=6,
            site_rate_units=18,
            tool_retries=63,
            step_working_set_bytes=open_artifact_bytes,
            **tool_result_reservation_bytes(
                canonical_max_bytes=open_artifact_bytes,
                policy=_web_projection_policy(by_ref[WEB_OPEN_DESCRIPTOR_REF].output_projector_ref),
                backend_database_write_max_bytes=(
                    open_artifact_bytes + _WEB_MAX_LOGICAL_OUTCOME_METADATA_BYTES
                ),
            ),
        ),
    }
    return tuple(
        ToolAttemptReservationProfile.create(
            profile_ref=f"budget-profile:{descriptor_ref}.v2",
            descriptor_ref=descriptor_ref,
            descriptor_sha256=by_ref[descriptor_ref].descriptor_sha256,
            cost_class_ref=by_ref[descriptor_ref].cost_class_ref,
            rate_scope_ref=by_ref[descriptor_ref].rate_scope_ref,
            retry_policy_ref=by_ref[descriptor_ref].retry_policy_ref,
            timeout_ms=by_ref[descriptor_ref].timeout_ms,
            reservation=shapes[descriptor_ref],
        )
        for descriptor_ref in sorted(by_ref)
    )


def _web_projection_policy(projector_ref: str) -> OutputProjectionPolicy:
    return OutputProjectionPolicy.create(
        policy_ref=f"{projector_ref}.policy",
        policy_revision=1,
        model_max_bytes=32 * 1024,
        secondary_model_max_bytes=8 * 1024,
        ledger_max_bytes=12 * 1024,
        ui_max_bytes=12 * 1024,
        text_head_characters=12 * 1024,
        text_tail_characters=0,
    )


def _verify_web_management_descriptor_pair(
    descriptors: Sequence[UnifiedToolDescriptor],
    *,
    require_available: bool = True,
) -> None:
    by_ref = {item.descriptor_ref: item for item in descriptors}
    if (
        len(descriptors) != 2
        or set(by_ref) != {WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF}
    ):
        raise ToolGatewayDormantError(
            "production B07 registry lacks the complete B12 descriptor pair"
        )
    health_facts = {
        (item.health.state, item.health.reason_code) for item in descriptors
    }
    if len(health_facts) != 1:
        raise ToolGatewayDormantError(
            "production B12 descriptor pair has split health"
        )
    health_state, health_reason = next(iter(health_facts))
    if require_available:
        if (
            health_state is not ToolAvailabilityState.AVAILABLE
            or health_reason is not None
        ):
            raise ToolGatewayDormantError(
                "production B12 runtime cannot bind dormant descriptors"
            )
    elif health_state not in {
        ToolAvailabilityState.AVAILABLE,
        ToolAvailabilityState.DORMANT,
    }:
        raise ToolGatewayDormantError(
            "production B12 management health is invalid"
        )
    expected_projectors = {
        WEB_SEARCH_DESCRIPTOR_REF: WEB_SEARCH_PROJECTOR_REF,
        WEB_OPEN_DESCRIPTOR_REF: WEB_OPEN_PROJECTOR_REF,
    }
    for descriptor_ref, descriptor in by_ref.items():
        if (
            type(descriptor) is not UnifiedToolDescriptor
            or descriptor.origin.source_kind is not ToolSourceKind.COMMON
            or descriptor.origin.origin_ref != "workbench.common.web"
            or descriptor.origin.origin_authority_ref
            != "workbench.web.management"
            or descriptor.origin.execution_authority_ref
            != "workbench.web.execution"
            or descriptor.origin.managed_asset_refs
            != (WEB_KERNEL_MANAGED_ASSET_REF,)
            or descriptor.output_projector_ref != expected_projectors[descriptor_ref]
            or descriptor.output_projector_revision != WEB_PROJECTOR_REVISION
            or descriptor.security.authorization_policy_ref
            != "workbench.web.public-read.v1"
            or descriptor.security.permission_authority_ref
            != "workbench.task-capability-envelope"
            or descriptor.security.permission_refs
            != ("network.public_http_read",)
            or descriptor.security.secret_material_visible_to_model
            or descriptor.effect_class is not ToolEffectClass.READ_ONLY
            or descriptor.required_capability_refs
            != ("workbench.web.research",)
        ):
            raise ToolGatewayDormantError(
                "production B12 descriptor escaped its pre-sealed authority"
            )


def _verify_web_management_inputs(
    *,
    tool_registry: UnifiedToolRegistry,
    projector_registry: OutputProjectorRegistry,
) -> None:
    descriptors = tuple(
        item
        for item in tool_registry.management_snapshot.descriptors
        if item.descriptor_ref
        in {WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF}
    )
    _verify_web_management_descriptor_pair(
        descriptors,
        require_available=False,
    )
    for projector_ref in (WEB_OPEN_PROJECTOR_REF, WEB_SEARCH_PROJECTOR_REF):
        registration = projector_registry._registrations.get(
            (projector_ref, WEB_PROJECTOR_REVISION)
        )
        if (
            registration is None
            or type(registration.projector) is not WebArtifactProjector
            or registration.policy != _web_projection_policy(projector_ref)
        ):
            raise ToolGatewayDormantError(
                "production B07 registry lacks the exact B12 projector pair"
            )


def register_web_management_components(
    *,
    tool_registry: UnifiedToolRegistry,
    projector_registry: OutputProjectorRegistry,
    runtime_composition: WebRuntimeComposition | None = None,
    checked_at_unix_ms: int | None = None,
) -> tuple[UnifiedToolDescriptor, UnifiedToolDescriptor]:
    descriptors = create_web_tool_descriptors(
        runtime_composition=runtime_composition,
        checked_at_unix_ms=checked_at_unix_ms,
    )
    for descriptor in descriptors:
        tool_registry.register_management_descriptor(descriptor)
    projector = WebArtifactProjector()
    for projector_ref in (WEB_OPEN_PROJECTOR_REF, WEB_SEARCH_PROJECTOR_REF):
        projector_registry.register(
            projector_ref=projector_ref,
            projector_revision=WEB_PROJECTOR_REVISION,
            projector=projector,
            policy=_web_projection_policy(projector_ref),
        )
    return descriptors


def register_web_production_management_components(
    *,
    tool_registry: UnifiedToolRegistry,
    projector_registry: OutputProjectorRegistry,
    checked_at_unix_ms: int,
    health_state: ToolAvailabilityState = ToolAvailabilityState.AVAILABLE,
    health_reason: str | None = None,
) -> tuple[UnifiedToolDescriptor, UnifiedToolDescriptor]:
    """Register the exact B12 pair before the B07 production seal."""

    if type(checked_at_unix_ms) is not int or checked_at_unix_ms < 0:
        raise ValueError("production web descriptor time must be non-negative")
    descriptors = create_web_tool_descriptors(
        production_kernel_managed=True,
        production_health_state=health_state,
        production_health_reason=health_reason,
        checked_at_unix_ms=checked_at_unix_ms,
    )
    for descriptor in descriptors:
        tool_registry.register_management_descriptor(descriptor)
    projector = WebArtifactProjector()
    for projector_ref in (WEB_OPEN_PROJECTOR_REF, WEB_SEARCH_PROJECTOR_REF):
        projector_registry.register(
            projector_ref=projector_ref,
            projector_revision=WEB_PROJECTOR_REVISION,
            projector=projector,
            policy=_web_projection_policy(projector_ref),
        )
    return descriptors


def create_web_result_projector(
    artifact_service: ArtifactIngressService,
) -> ToolResultProjector:
    return ToolResultProjector(
        artifact_service,
        source_kind_by_projector_ref={
            WEB_OPEN_PROJECTOR_REF: ArtifactSourceKind.WEB_RESULT,
        },
        source_uri_field_by_projector_ref={WEB_OPEN_PROJECTOR_REF: "final_url"},
    )


def _measurement_provenance(
    *,
    request: ToolBackendRequest,
    receipt_ref: str,
    receipt_sha256: str,
    measured_at: int,
    method_ref: str,
) -> MeasurementProvenance:
    values = {
        "schema_version": "1.0",
        "authority_ref": "workbench.web.execution",
        "source_kind": MeasurementSourceKind.TOOL_RECEIPT,
        "source_receipt_ref": receipt_ref,
        "source_receipt_sha256": receipt_sha256,
        "attempt_ref": request.attempt_ref,
        "generation": request.generation,
        "method_ref": method_ref,
        "measured_at_unix_ms": measured_at,
        "cumulative": True,
    }
    return create_with_digests(
        MeasurementProvenance, digest_fields=("provenance_sha256",),
        **values,
    )


def _web_claim_lease_duration_ms(timeout_ms: int) -> int:
    if isinstance(timeout_ms, bool) or timeout_ms < 1:
        raise ValueError("web backend timeout is invalid")
    return min(3_660_000, max(10_000, timeout_ms + 5_000))


def _stable_ref(prefix: str, *parts: object) -> str:
    digest = canonical_tool_sha256(parts)
    return f"{prefix}:{digest}"


def _stable_search_error_code(code: object) -> str:
    if isinstance(code, str) and re.fullmatch(
        r"llm\.web_search\.[a-z0-9_]{1,160}", code
    ):
        return code
    return "llm.web_search.operation_failed"


def _stable_open_error_code(code: object) -> str:
    if isinstance(code, str) and re.fullmatch(
        r"llm\.web_open\.[a-z0-9_]{1,160}", code
    ):
        return code
    return "llm.web_open.operation_failed"


_SEARCH_CORRECTION_GUIDANCE = {
    "invalid_query_text": "使用非空、最多512字符的查询词；query_cluster中的条目也不能为空。",
    "query_not_in_cluster": "把当前query放入query_cluster；比较时会合并空白。只查当前词时可用[query]。",
    "duplicate_normalized_query": "合并空白后去除query_cluster中的重复项，并保留当前query。",
    "cluster_size_invalid": f"query_cluster须是1至{WEB_SEARCH_QUERY_CLUSTER_LIMIT}个不重复查询词，并包含当前query。",
    "invalid_intent": "首查必须填写intent：简短的purpose和非空的unknowns字符串列表。",
    "invalid_purpose": "intent.purpose须是非空字符串，最多2048字符。",
    "invalid_unknowns": "intent.unknowns须有1至32个非空条目，每项最多1024字符。",
    "duplicate_unknown": "去除intent.unknowns中的重复条目。",
    "invalid_prior_sources": "只传回执中的不同source_identity_ref（最多512项），也可直接省略prior_source_identity_refs。",
    "invalid_query_parameters": "检查query是否非空且无控制字符；可省略region等筛选参数后修正重提。",
    "provider_query_too_long": "当前DeepSeek搜索查询最多128个字符；缩短query并把新query写入query_cluster。",
    "invalid_page_request": "续页用当前快照的pagination.next_call，不传intent或query_cluster；首查不传snapshot_id或page。",
    "snapshot_query_mismatch": "续页的query只能回显创建该快照时的原查询词；请按当前快照的pagination.next_call重提。",
}


def _search_correction(field: str, reason: str) -> dict[str, JsonValue]:
    return {"field": field, "reason": reason, "guidance": _SEARCH_CORRECTION_GUIDANCE[reason]}


def _search_request_correction(error: Exception) -> dict[str, JsonValue]:
    if isinstance(error, WebSearchDeclarationError):
        return _search_correction(error.field, error.reason)
    return _search_correction("query", "invalid_query_parameters")


def _search_success_spec(payload: dict[str, Any]) -> dict[str, Any]:
    return {"payload": payload, "retryable": False, "retry_after_unix_ms": None,
            "state": ToolAttemptState.SUCCEEDED, "error_code": None}


def _search_page_payload(page: dict[str, Any]) -> dict[str, Any]:
    sources = page["rows"]
    new_refs = [row["source_identity_ref"] for row in sources if row["novelty"] == "new_candidate"]
    duplicate_refs = [row["source_identity_ref"] for row in sources if row["novelty"] == "duplicate_candidate"]
    return {
        "schema_version": "1.0", "kind": "web_search_snapshot", "evidence_status": "discovery_only",
        "search_snapshot_is_page_body": False, **page["metadata"], "sources": sources,
        "pagination": page["pagination"],
        "novelty": {"new_source_identity_refs": new_refs, "duplicate_source_identity_refs": duplicate_refs,
                    "new_source_count": len(new_refs), "duplicate_source_count": len(duplicate_refs),
                    "zero_gain": not new_refs},
    }


def _search_input_schema(*, paginated: bool) -> dict[str, JsonValue]:
    schema = {
        "type": "object",
        "additionalProperties": False,
        "required": ["query", "intent", "query_cluster"],
        "properties": {
            "query": {"type": "string", "minLength": 1, "maxLength": 512},
            "intent": {
                "type": "object",
                "additionalProperties": False,
                "required": ["purpose", "unknowns"],
                "properties": {
                    "purpose": {"type": "string", "minLength": 1, "maxLength": 2048},
                    "unknowns": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 32,
                        "items": {"type": "string", "minLength": 1, "maxLength": 1024},
                    },
                },
            },
            "query_cluster": {
                "type": "array",
                "minItems": 1,
                "maxItems": WEB_SEARCH_QUERY_CLUSTER_LIMIT if paginated else 64,
                "items": {"type": "string", "minLength": 1, "maxLength": 512},
            },
            "prior_source_identity_refs": {
                "type": "array",
                "maxItems": 512,
                "uniqueItems": True,
                "items": {"type": "string", "minLength": 1, "maxLength": 192},
            },
            "limit": {"type": "integer", "minimum": 1, "maximum": 20},
            "region": {"type": "string", "minLength": 2, "maxLength": 17},
            "safesearch": {"enum": ["off", "moderate", "strict"]},
            "time_range": {"enum": ["day", "week", "month", "year"]},
        },
    }
    if paginated:
        # Mode-specific requirements stay in the backend, outside the
        # provider-facing object schema and before any I/O.
        schema.pop("required")
        properties = schema["properties"]
        properties["query"]["description"] = "首查必填。Interactive续页回显快照原词供授权核对，不会重搜；Module续页可省略。"
        properties["intent"]["description"] = "首查必填；续页省略。"
        properties["query_cluster"]["description"] = "首查必填，包含当前query，各项合并空白后须唯一；续页省略。"
        properties["limit"]["description"] = f"首查最多取{SEARCH_FETCH_LIMIT}条，默认{SEARCH_FETCH_LIMIT}；不是页大小。"
        snapshot_id = {"type": "string", "pattern": "^[0-9a-f]{32}$"}
        properties.update(
            snapshot_id={**snapshot_id, "description": "续页必填，来自当前任务最新快照的pagination。"},
            page={"type": "integer", "minimum": 1, "maximum": SEARCH_FETCH_LIMIT // PAGE_SIZE,
                  "description": "续页必填，取当前快照的页码。"},
            after_miss={**snapshot_id, "description": "同一问题无果后换词时，带上上一批的snapshot_id；续页省略。"},
        )
    return schema


def _search_output_schema(*, paginated: bool) -> dict[str, JsonValue]:
    schema = {
        "type": "object",
        "required": ["kind", "evidence_status", "sources", "novelty"],
        "properties": {
            "kind": {"const": "web_search_snapshot"},
            "evidence_status": {"const": "discovery_only"},
            "sources": {"type": "array", "maxItems": PAGE_SIZE if paginated else 20},
            "novelty": {"type": "object"},
        },
    }
    if paginated:
        schema["properties"].update(
            pagination={"type": "object"}, correction={"type": "object"}, feedback={"type": "string"},
        )
    return schema


def _open_input_schema() -> dict[str, JsonValue]:
    return {
        "type": "object",
        "additionalProperties": False,
        "required": ["url"],
        "properties": {
            "url": {"type": "string", "minLength": 1, "maxLength": 4096},
        },
    }


def _open_output_schema() -> dict[str, JsonValue]:
    return {
        "type": "object",
        "required": ["kind", "disposition", "direct_read_baseline"],
        "properties": {
            "kind": {"const": "web_open_result"},
            "disposition": {"enum": [item.value for item in WebOpenDisposition]},
            "direct_read_baseline": {"type": "boolean"},
            "direct_read_limitation": {
                "enum": ["javascript_required", "interaction_required", None]
            },
        },
    }


__all__ = [
    "B03DurableWebToolAttemptRepository",
    "InMemoryWebToolAttemptRepository",
    "WEB_INITIAL_DISCLOSURE_TAG",
    "WEB_KERNEL_MANAGED_ASSET_REF",
    "WEB_OPEN_DESCRIPTOR_REF",
    "WEB_OPEN_PROJECTOR_REF",
    "WEB_SEARCH_DESCRIPTOR_REF",
    "WEB_SEARCH_PROJECTOR_REF",
    "WebArtifactProjector",
    "WebRuntimeComposition",
    "WebRuntimeManagementAuthority",
    "WebToolAttemptConflictError",
    "WebToolAttemptRecord",
    "WebToolAttemptRepository",
    "WebToolExecutionBackend",
    "create_managed_web_runtime_composition",
    "create_web_result_projector",
    "create_web_tool_attempt_reservation_profiles",
    "create_web_tool_descriptors",
    "register_web_management_components",
    "register_web_production_management_components",
]
