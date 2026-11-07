from __future__ import annotations

import hashlib
import json
import logging
import re
import traceback
from dataclasses import dataclass
from collections.abc import Mapping
from typing import Literal, Protocol

from pydantic import Field, JsonValue, ValidationError, model_validator, model_serializer

from ...tool_package import ToolPackageManifest
from ..budget import ToolAttemptReservationProfile
from ..contracts import (
    WorkbenchV2Contract,
    canonical_json_bytes,
    canonical_sha256,
)
from ..identity_contracts import SHA256_PATTERN
from ..measurements import MeasurementSourceKind
from ..managed_runtime import (
    ManagedRuntimeVerificationState,
    ToolPackageRuntimeBinding,
    ToolPackageRuntimeRegistration,
)
from .execution_context import (
    ToolExecutionCancelled,
    ToolExecutionControl,
    ToolExecutionContextError,
)
from .package_adapter import (
    ToolPackageDescriptorAdapter,
    ToolPackageV2HostResult,
)
from ..tool_artifacts import (
    _ControllerAttachmentDeliveryError,
    CanonicalArtifactCommitReadback,
    GenericPackageArtifactAck,
    GenericPackageArtifactAckReceipt,
    GenericPackageHostError,
)


GENERIC_PACKAGE_HOST_SCHEMA_VERSION: Literal["1.0"] = "1.0"
_REF_PATTERN = r"^[A-Za-z0-9][A-Za-z0-9._:@-]{0,191}$"
_MAX_ATTACHMENTS = 16
_MAX_ATTACHMENT_BYTES = 16 * 1024 * 1024
_MAX_TOTAL_ATTACHMENT_BYTES = 32 * 1024 * 1024
_ATTACHMENT_DIAGNOSTIC_ERRORS = frozenset({
    GenericPackageHostError, ToolExecutionContextError, ToolExecutionCancelled,
    ValidationError, AssertionError, AttributeError, KeyError, NameError,
    RuntimeError, TypeError, ValueError, OSError, FileNotFoundError,
    PermissionError, TimeoutError, ConnectionError,
})


class GenericPackageTransportRequest(WorkbenchV2Contract):
    """Typed host envelope; host authority never travels in business arguments."""

    schema_version: Literal["1.0"] = GENERIC_PACKAGE_HOST_SCHEMA_VERSION
    operation: Literal["query", "execute", "reconcile"]
    package_id: str = Field(pattern=_REF_PATTERN)
    package_version: int = Field(ge=1, strict=True)
    package_digest: str = Field(pattern=SHA256_PATTERN)
    handler_ref: str = Field(pattern=_REF_PATTERN)
    host_operation: str = Field(pattern=_REF_PATTERN)
    attempt_ref: str = Field(pattern=_REF_PATTERN)
    idempotency_key: str = Field(min_length=1, max_length=200)
    effect_receipt_ref: str | None = Field(default=None, pattern=_REF_PATTERN)
    current_owner_epoch: str | None = Field(default=None, min_length=1, max_length=192)
    arguments: dict[str, JsonValue]
    execution_id: str = Field(pattern=_REF_PATTERN)
    generation: int = Field(ge=1, strict=True)
    step_id: str = Field(pattern=_REF_PATTERN)
    controller_request_sha256: str = Field(pattern=SHA256_PATTERN)
    timeout_ms: int = Field(ge=1, le=3_600_000, strict=True)
    request_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_serializer(mode="wrap")
    def preserve_legacy_shape(self, handler):
        data = handler(self)
        if self.current_owner_epoch is None:
            data.pop("current_owner_epoch", None)
        return data

    @model_validator(mode="after")
    def validate_request(self) -> "GenericPackageTransportRequest":
        executing = self.operation == "execute"
        if self.current_owner_epoch is None:
            if executing != (self.effect_receipt_ref is not None):
                raise ValueError("only legacy execute carries an effect receipt")
        elif self.effect_receipt_ref is not None:
            raise ValueError("current-task dispatch cannot carry a legacy effect receipt")
        if not executing and self.arguments:
            raise ValueError("query/reconcile cannot introduce business arguments")
        unsigned = self.model_dump(mode="json", exclude={"request_sha256"})
        if canonical_sha256(unsigned) != self.request_sha256:
            raise ValueError("generic package transport request digest does not match")
        return self

    @classmethod
    def create(cls, **values: object) -> "GenericPackageTransportRequest":
        return _create_self_digested(
            cls,
            digest_field="request_sha256",
            values={
                "schema_version": GENERIC_PACKAGE_HOST_SCHEMA_VERSION,
                **values,
            },
        )


@dataclass(frozen=True, slots=True)
class GenericPackageBinaryAttachment:
    """Ephemeral bytes returned by transport; never a durable artifact reference."""

    attachment_ref: str
    media_type: str
    sha256: str
    data: bytes

    def __post_init__(self) -> None:
        if (
            re.fullmatch(_REF_PATTERN, self.attachment_ref) is None
            or not isinstance(self.media_type, str)
            or not (3 <= len(self.media_type) <= 160)
            or re.fullmatch(SHA256_PATTERN, self.sha256) is None
            or type(self.data) is not bytes
            or not self.data
            or len(self.data) > _MAX_ATTACHMENT_BYTES
            or hashlib.sha256(self.data).hexdigest() != self.sha256
        ):
            raise GenericPackageHostError("package binary attachment is invalid")


@dataclass(frozen=True, slots=True)
class GenericPackageTransportResponse:
    result: ToolPackageV2HostResult
    attachments: tuple[GenericPackageBinaryAttachment, ...] = ()

    def __post_init__(self) -> None:
        if (
            type(self.result) is not ToolPackageV2HostResult
            or self.result.canonical_artifact_commits
            or type(self.attachments) is not tuple
            or any(
                type(item) is not GenericPackageBinaryAttachment
                for item in self.attachments
            )
            or len(self.attachments) > _MAX_ATTACHMENTS
            or len({item.attachment_ref for item in self.attachments})
            != len(self.attachments)
            or sum(len(item.data) for item in self.attachments)
            > _MAX_TOTAL_ATTACHMENT_BYTES
        ):
            raise GenericPackageHostError("package transport response is invalid")


class CanonicalToolArtifactIngestor(Protocol):
    def commit_and_readback(
        self,
        *,
        package_id: str,
        package_version: int,
        package_digest: str,
        handler_ref: str,
        attempt_ref: str,
        idempotency_key: str,
        attachment: GenericPackageBinaryAttachment,
        control: ToolExecutionControl,
    ) -> CanonicalArtifactCommitReadback: ...


class ControllerCanonicalToolArtifactIngestor:
    """Forward existing attachment commits through the B09-owned capability."""

    def commit_batch_and_readback(self, *, control: ToolExecutionControl, **values):
        return control.commit_canonical_attachment_batch(**values)

    def commit_and_readback(self, *, attachment, control: ToolExecutionControl, **values):
        commits = self.commit_batch_and_readback(
            control=control, attachments=(attachment,), canonical_result_max_bytes=0,
            **values,
        )
        return commits[0]


class GenericToolPackageTransport(Protocol):
    def invoke(
        self,
        request: GenericPackageTransportRequest,
        *,
        control: ToolExecutionControl,
    ) -> GenericPackageTransportResponse | None: ...

    def acknowledge_artifacts(
        self,
        ack: GenericPackageArtifactAck,
        *,
        control: ToolExecutionControl,
    ) -> GenericPackageArtifactAckReceipt: ...


class GenericToolPackageHost:
    """Stateless Workbench host for one exact managed package transport."""

    def __init__(
        self,
        *,
        manifest: ToolPackageManifest,
        binding: ToolPackageRuntimeBinding,
        transport: GenericToolPackageTransport,
        artifact_ingestor: CanonicalToolArtifactIngestor | None = None,
    ) -> None:
        if (
            type(manifest) is not ToolPackageManifest
            or type(binding) is not ToolPackageRuntimeBinding
            or manifest.package_id != binding.package_id
            or manifest.package_version != binding.package_version
            or manifest.package_digest != binding.package_digest
            or not binding.executable
        ):
            raise GenericPackageHostError("generic package host binding is invalid")
        expected_handlers = tuple(
            sorted(
                (tool.handler_ref, tool.host_operation)
                for tool in manifest.tools
            )
        )
        actual_handlers = tuple(
            (item.handler_ref, item.host_operation)
            for item in binding.handler_bindings
        )
        if expected_handlers != actual_handlers:
            raise GenericPackageHostError("generic package handlers are not exact")
        if binding.delivery_profile == "canonical_binary":
            if any(
                not callable(getattr(transport, name, None))
                for name in ("invoke", "acknowledge_artifacts")
            ) or not callable(getattr(artifact_ingestor, "commit_and_readback", None)):
                raise GenericPackageHostError(
                    "generic package transport lacks artifact-first protocol"
                )
        elif not callable(getattr(transport, "invoke", None)):
            raise GenericPackageHostError("generic package transport lacks invoke protocol")
        self._manifest = manifest
        self._binding = binding
        self._transport = transport
        self._artifact_ingestor = artifact_ingestor
        self._host_operation_by_handler = dict(expected_handlers)
        self._result_limit_by_handler = {tool.handler_ref: tool.max_result_bytes for tool in manifest.tools}

    def describe_tool_package_runtime(
        self,
        *,
        package_id: str,
        package_version: int,
        package_digest: str,
    ) -> ToolPackageRuntimeBinding:
        self._assert_package(package_id, package_version, package_digest)
        return self._binding

    def query_tool_attempt(
        self,
        *,
        package_id: str,
        package_version: int,
        package_digest: str,
        handler_ref: str,
        attempt_ref: str,
        idempotency_key: str,
        control: ToolExecutionControl,
    ) -> ToolPackageV2HostResult | None:
        request = self._request(
            operation="query",
            package_id=package_id,
            package_version=package_version,
            package_digest=package_digest,
            handler_ref=handler_ref,
            attempt_ref=attempt_ref,
            idempotency_key=idempotency_key,
            effect_receipt_ref=None,
            arguments={},
            timeout_ms=control.remaining_timeout_ms(),
            control=control,
        )
        return self._invoke(request, control=control, allow_none=True)

    def execute_tool_attempt(
        self,
        *,
        package_id: str,
        package_version: int,
        package_digest: str,
        handler_ref: str,
        host_operation: str,
        attempt_ref: str,
        idempotency_key: str,
        effect_receipt_ref: str,
        arguments: dict[str, JsonValue] | Mapping[str, JsonValue],
        timeout_ms: int,
        control: ToolExecutionControl,
    ) -> ToolPackageV2HostResult:
        if self._host_operation(handler_ref) != host_operation:
            raise GenericPackageHostError("package host operation differs from manifest")
        request = self._request(
            operation="execute",
            package_id=package_id,
            package_version=package_version,
            package_digest=package_digest,
            handler_ref=handler_ref,
            attempt_ref=attempt_ref,
            idempotency_key=idempotency_key,
            effect_receipt_ref=effect_receipt_ref,
            arguments=dict(arguments),
            timeout_ms=min(timeout_ms, control.remaining_timeout_ms()),
            control=control,
        )
        result = self._invoke(request, control=control, allow_none=False)
        assert result is not None
        return result

    def execute_current_tool_attempt(self, *, package_id, package_version,
                                     package_digest, handler_ref, host_operation,
                                     attempt_ref, idempotency_key, arguments,
                                     timeout_ms, control):
        if not control.current_owner_epoch:
            raise GenericPackageHostError("current-task execute lacks its owner epoch")
        control.assert_current_authority(allow_observation=False)
        if self._host_operation(handler_ref) != host_operation:
            raise GenericPackageHostError("package host operation differs from manifest")
        request = self._request(
            operation="execute", package_id=package_id, package_version=package_version,
            package_digest=package_digest, handler_ref=handler_ref,
            attempt_ref=attempt_ref, idempotency_key=idempotency_key,
            effect_receipt_ref=None, arguments=dict(arguments),
            timeout_ms=min(timeout_ms, control.remaining_timeout_ms()), control=control,
        )
        result = self._invoke(request, control=control, allow_none=False)
        assert result is not None
        return result

    def reconcile_tool_attempt(
        self,
        *,
        package_id: str,
        package_version: int,
        package_digest: str,
        handler_ref: str,
        attempt_ref: str,
        idempotency_key: str,
        control: ToolExecutionControl,
    ) -> ToolPackageV2HostResult | None:
        request = self._request(
            operation="reconcile",
            package_id=package_id,
            package_version=package_version,
            package_digest=package_digest,
            handler_ref=handler_ref,
            attempt_ref=attempt_ref,
            idempotency_key=idempotency_key,
            effect_receipt_ref=None,
            arguments={},
            timeout_ms=control.remaining_timeout_ms(),
            control=control,
        )
        return self._invoke(request, control=control, allow_none=True)

    def _request(
        self,
        *,
        operation: Literal["query", "execute", "reconcile"],
        package_id: str,
        package_version: int,
        package_digest: str,
        handler_ref: str,
        attempt_ref: str,
        idempotency_key: str,
        effect_receipt_ref: str | None,
        arguments: dict[str, JsonValue],
        timeout_ms: int,
        control: ToolExecutionControl,
    ) -> GenericPackageTransportRequest:
        self._assert_package(package_id, package_version, package_digest)
        self._assert_control(control, attempt_ref)
        control.checkpoint_deadline()
        if operation == "execute":
            control.raise_if_cancelled()
        return GenericPackageTransportRequest.create(
            operation=operation,
            package_id=package_id,
            package_version=package_version,
            package_digest=package_digest,
            handler_ref=handler_ref,
            host_operation=self._host_operation(handler_ref),
            attempt_ref=attempt_ref,
            idempotency_key=idempotency_key,
            effect_receipt_ref=effect_receipt_ref,
            arguments=arguments,
            current_owner_epoch=control.current_owner_epoch,
            execution_id=control.execution_id,
            generation=control.generation,
            step_id=control.step_id,
            controller_request_sha256=control.request_sha256,
            timeout_ms=timeout_ms,
        )

    def _invoke(
        self,
        request: GenericPackageTransportRequest,
        *,
        control: ToolExecutionControl,
        allow_none: bool,
    ) -> ToolPackageV2HostResult | None:
        transport_control = control.for_transport()
        response = self._transport.invoke(request, control=transport_control)
        if response is None:
            if allow_none:
                return None
            raise GenericPackageHostError("execute transport returned no result")
        if type(response) is not GenericPackageTransportResponse:
            raise GenericPackageHostError("package transport response is untrusted")
        if response.result.attempt_ref != request.attempt_ref:
            raise GenericPackageHostError("package transport closed another Attempt")
        try:
            return self._accept_response(
                request, response, control=control, transport_control=transport_control,
            )
        except Exception as error:
            if response.attachments and type(self._artifact_ingestor) is ControllerCanonicalToolArtifactIngestor:
                # Only this owned code location and fixed error classes may reach logs.
                failure_line = next((
                    line for frame, line in traceback.walk_tb(error.__traceback__)
                    if frame.f_code is GenericToolPackageHost._accept_response.__code__
                ), 0)
                error_kind = type(error).__name__ if type(error) in _ATTACHMENT_DIAGNOSTIC_ERRORS else "unclassified"
                logging.getLogger(__name__).warning(
                    "workbench.tool.attachment_delivery_failed request_digest=%s "
                    "stage=accept_response line=%d exception_type=%s",
                    request.request_sha256, failure_line, error_kind,
                )
                raise _ControllerAttachmentDeliveryError(
                    "controller attachment delivery requires reconciliation"
                ) from error
            raise

    def _accept_response(
        self,
        request: GenericPackageTransportRequest,
        response: GenericPackageTransportResponse,
        *,
        control: ToolExecutionControl,
        transport_control: ToolExecutionControl,
    ) -> ToolPackageV2HostResult:
        if self._binding.delivery_profile == "json_only":
            if response.attachments:
                raise GenericPackageHostError("JSON-only delivery cannot return binary attachments")
            if any(
                item.source_kind is MeasurementSourceKind.TOOL_PROJECTION
                for item in response.result.measurement_provenance
            ):
                raise GenericPackageHostError("JSON-only delivery cannot supply controller projection provenance")
        business_result = response.result.result
        reserved_key = "workbench_canonical_artifacts"
        if isinstance(business_result, Mapping) and reserved_key in business_result:
            raise GenericPackageHostError("package result collides with canonical artifact projection")
        # Cancellation cannot discard a returned outcome or its remaining
        # artifact/ACK settlement obligations for this same Attempt.
        if response.attachments:
            if not isinstance(business_result, Mapping):
                raise GenericPackageHostError(
                    "package attachments require an object business result"
                )
            attachment_bytes = sum(len(item.data) for item in response.attachments)
            measured_artifact_bytes = (
                response.result.cumulative_usage.artifact_bytes.value
            )
            controller_ingest = type(self._artifact_ingestor) is ControllerCanonicalToolArtifactIngestor
            if not controller_ingest and (
                measured_artifact_bytes is None
                or measured_artifact_bytes < attachment_bytes
            ):
                raise GenericPackageHostError(
                    "package attachment bytes lack cumulative measurement"
                )
            if controller_ingest:
                commits = self._artifact_ingestor.commit_batch_and_readback(
                    package_id=request.package_id,
                    package_version=request.package_version,
                    package_digest=request.package_digest,
                    handler_ref=request.handler_ref,
                    attempt_ref=request.attempt_ref,
                    idempotency_key=request.idempotency_key,
                    attachments=response.attachments,
                    canonical_result_max_bytes=self._result_limit_by_handler[request.handler_ref],
                    business_result_size_bytes=len(canonical_json_bytes(business_result)),
                    outcome_known=response.result.outcome_known,
                    cumulative_usage=response.result.cumulative_usage,
                    control=control,
                )
                if type(commits) is not tuple or len(commits) != len(response.attachments):
                    raise GenericPackageHostError("controller attachment commits are incomplete")
                by_attachment = {item.attachment_ref: item for item in response.attachments}
                if tuple(item.attachment_ref for item in commits) != tuple(sorted(by_attachment)):
                    raise GenericPackageHostError("controller attachment commits are not exact")
                for proof in commits:
                    self._verify_commit(request, by_attachment[proof.attachment_ref], proof)
            else:
                commits = tuple(
                    sorted(
                        (
                            self._commit_attachment(
                                request=request,
                                attachment=attachment,
                                control=control,
                            )
                            for attachment in response.attachments
                        ),
                        key=lambda item: item.attachment_ref,
                    )
                )
            projected = dict(business_result)
            projected[reserved_key] = [
                {
                    "attachment_ref": item.attachment_ref,
                    "artifact": item.artifact.model_dump(mode="json"),
                    "commit_receipt_ref": item.commit_receipt_ref,
                    "proof_sha256": item.proof_sha256,
                }
                for item in commits
            ]
            if len(canonical_json_bytes(projected)) > self._result_limit_by_handler[request.handler_ref]:
                raise GenericPackageHostError("package canonical result exceeds its frozen manifest bound")
            ack = GenericPackageArtifactAck.create(
                package_id=request.package_id,
                package_version=request.package_version,
                package_digest=request.package_digest,
                handler_ref=request.handler_ref,
                attempt_ref=request.attempt_ref,
                idempotency_key=request.idempotency_key,
                transport_request_sha256=request.request_sha256,
                commits=commits,
            )
            receipt = None
            if controller_ingest:
                ack, receipt = control.prepare_canonical_attachment_ack(ack)
            if receipt is None:
                receipt = self._transport.acknowledge_artifacts(ack, control=transport_control)
            if (
                type(receipt) is not GenericPackageArtifactAckReceipt
                or receipt.ack_sha256 != ack.ack_sha256
                or receipt.attempt_ref != request.attempt_ref
                or receipt.acknowledged is not True
            ):
                raise GenericPackageHostError("package artifact ACK is not exact")
            if controller_ingest:
                control.accept_canonical_attachment_ack(receipt)
            return ToolPackageV2HostResult.model_validate(
                {
                    **response.result.model_dump(mode="python"),
                    "result": projected,
                    **({"canonical_artifact_commits": commits} if controller_ingest else {}),
                }
            )
        return response.result

    def _commit_attachment(
        self,
        *,
        request: GenericPackageTransportRequest,
        attachment: GenericPackageBinaryAttachment,
        control: ToolExecutionControl,
    ) -> CanonicalArtifactCommitReadback:
        proof = self._artifact_ingestor.commit_and_readback(
            package_id=request.package_id,
            package_version=request.package_version,
            package_digest=request.package_digest,
            handler_ref=request.handler_ref,
            attempt_ref=request.attempt_ref,
            idempotency_key=request.idempotency_key,
            attachment=attachment,
            control=control,
        )
        self._verify_commit(request, attachment, proof)
        return proof

    @staticmethod
    def _verify_commit(request, attachment, proof) -> None:
        if (
            type(proof) is not CanonicalArtifactCommitReadback
            or proof.attempt_ref != request.attempt_ref
            or proof.attachment_ref != attachment.attachment_ref
            or proof.source_sha256 != attachment.sha256
            or proof.source_media_type != attachment.media_type
            or proof.source_size_bytes != len(attachment.data)
            or proof.committed is not True
            or proof.read_back_verified is not True
        ):
            raise GenericPackageHostError(
                "package artifact was not committed and read back exactly"
            )

    def _assert_package(
        self,
        package_id: str,
        package_version: int,
        package_digest: str,
    ) -> None:
        if (
            package_id != self._binding.package_id
            or package_version != self._binding.package_version
            or package_digest != self._binding.package_digest
        ):
            raise GenericPackageHostError("package request names another binding")

    def _host_operation(self, handler_ref: str) -> str:
        try:
            return self._host_operation_by_handler[handler_ref]
        except KeyError as error:
            raise GenericPackageHostError("package handler is not registered") from error

    @staticmethod
    def _assert_control(control: ToolExecutionControl, attempt_ref: str) -> None:
        if (
            type(control) is not ToolExecutionControl
            or control.attempt_ref != attempt_ref
        ):
            raise ToolExecutionContextError(
                "generic package control belongs to another Attempt"
            )


def build_tool_package_runtime_registration(
    *,
    entry_ref: str,
    manifest: ToolPackageManifest,
    binding: ToolPackageRuntimeBinding,
    profiles: tuple[ToolAttemptReservationProfile, ...],
    transport: GenericToolPackageTransport,
    artifact_ingestor: CanonicalToolArtifactIngestor | None = None,
    verification_state: ManagedRuntimeVerificationState,
) -> ToolPackageRuntimeRegistration:
    """Bind one frozen management declaration to an injected package route."""

    if type(verification_state) is not ManagedRuntimeVerificationState or (
        verification_state is ManagedRuntimeVerificationState.NOT_APPLICABLE
    ):
        raise GenericPackageHostError(
            "executable package registration has an invalid verification state"
        )
    if type(profiles) is not tuple or any(
        type(item) is not ToolAttemptReservationProfile for item in profiles
    ):
        raise GenericPackageHostError(
            "generic package registration profiles are not exact"
        )
    host = GenericToolPackageHost(
        manifest=manifest,
        binding=binding,
        transport=transport,
        artifact_ingestor=artifact_ingestor,
    )
    descriptors = ToolPackageDescriptorAdapter().adapt(
        manifest,
        binding.descriptor_binding(),
    )
    by_descriptor = {item.descriptor_ref: item for item in profiles}
    if len(by_descriptor) != len(profiles) or len(descriptors) != len(profiles):
        raise GenericPackageHostError(
            "generic package profiles do not exactly cover handlers"
        )
    for descriptor in descriptors:
        profile = by_descriptor.get(descriptor.descriptor_ref)
        if profile is None or (
            profile.descriptor_sha256 != descriptor.descriptor_sha256
            or profile.cost_class_ref != descriptor.cost_class_ref
            or profile.rate_scope_ref != descriptor.rate_scope_ref
            or profile.retry_policy_ref != descriptor.retry_policy_ref
            or profile.timeout_ms != descriptor.timeout_ms
        ):
            raise GenericPackageHostError(
                "generic package profile differs from its frozen descriptor"
            )
    return ToolPackageRuntimeRegistration(
        entry_ref=entry_ref,
        manifest=manifest,
        profiles=profiles,
        host=host,
        verification_state=verification_state,
    )


def _create_self_digested(
    model_type: type[WorkbenchV2Contract],
    *,
    digest_field: str,
    values: dict[str, object],
):
    unknown = set(values) - (set(model_type.model_fields) - {digest_field})
    if unknown:
        raise GenericPackageHostError(
            "generic package contract contains unknown transport fields"
        )
    draft = model_type.model_construct(
        **values,
        **{digest_field: "0" * 64},
    )
    payload = draft.model_dump(mode="json", round_trip=True)
    unsigned = {key: value for key, value in payload.items() if key != digest_field}
    payload[digest_field] = canonical_sha256(unsigned)
    return model_type.model_validate_json(
        json.dumps(
            payload,
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
            allow_nan=False,
        )
    )


__all__ = [
    "ControllerCanonicalToolArtifactIngestor",
    "CanonicalArtifactCommitReadback",
    "CanonicalToolArtifactIngestor",
    "GENERIC_PACKAGE_HOST_SCHEMA_VERSION",
    "GenericPackageArtifactAck",
    "GenericPackageArtifactAckReceipt",
    "GenericPackageBinaryAttachment",
    "GenericPackageHostError",
    "GenericPackageTransportRequest",
    "GenericPackageTransportResponse",
    "GenericToolPackageHost",
    "GenericToolPackageTransport",
    "build_tool_package_runtime_registration",
]
