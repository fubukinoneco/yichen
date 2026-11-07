from __future__ import annotations

from typing import Literal

from pydantic import Field, model_serializer, model_validator

from .artifacts import ArtifactDescriptor, ArtifactSourceKind
from .contracts import (
    ArtifactRef,
    ProvenanceRef,
    ProvenanceSourceKind,
    RequiredTrue,
    WorkbenchV2Contract,
    canonical_json_bytes,
    canonical_sha256,
)
from .identity_contracts import SHA256_PATTERN


class GenericPackageHostError(RuntimeError):
    code = "llm.workbench.v2.generic_package_host_error"


class _ControllerAttachmentDeliveryError(GenericPackageHostError):
    """A validated response entered controller-owned attachment processing."""


class CanonicalArtifactCommitReadback(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    attempt_ref: str = Field(pattern=r"^[A-Za-z0-9][A-Za-z0-9._:@-]{0,191}$")
    attachment_ref: str = Field(pattern=r"^[A-Za-z0-9][A-Za-z0-9._:@-]{0,191}$")
    source_sha256: str = Field(pattern=SHA256_PATTERN)
    source_media_type: str = Field(min_length=3, max_length=160)
    source_size_bytes: int = Field(ge=1, le=16 * 1024 * 1024, strict=True)
    artifact: ArtifactRef
    commit_receipt_ref: str = Field(pattern=r"^[A-Za-z0-9][A-Za-z0-9._:@-]{0,191}$")
    committed: RequiredTrue
    read_back_verified: RequiredTrue
    proof_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_proof(self) -> "CanonicalArtifactCommitReadback":
        if (
            self.artifact.sha256 != self.source_sha256
            or self.artifact.media_type != self.source_media_type
            or self.artifact.size_bytes != self.source_size_bytes
        ):
            raise ValueError("canonical artifact readback differs from attachment")
        unsigned = self.model_dump(mode="json", exclude={"proof_sha256"})
        if canonical_sha256(unsigned) != self.proof_sha256:
            raise ValueError("canonical artifact readback proof digest does not match")
        return self

    @classmethod
    def create(cls, **values: object) -> "CanonicalArtifactCommitReadback":
        if set(values) - (set(cls.model_fields) - {"proof_sha256"}):
            raise GenericPackageHostError(
                "generic package contract contains unknown transport fields"
            )
        draft = cls.model_construct(
            **{"schema_version": "1.0", **values}, proof_sha256="0" * 64
        )
        payload = draft.model_dump(mode="json", round_trip=True)
        payload["proof_sha256"] = canonical_sha256(
            {key: value for key, value in payload.items() if key != "proof_sha256"}
        )
        return cls.model_validate_json(canonical_json_bytes(payload))


class ToolAttachmentCommitment(WorkbenchV2Contract):
    attachment_ref: str = Field(pattern=r"^[A-Za-z0-9][A-Za-z0-9._:@-]{0,191}$")
    source_sha256: str = Field(pattern=SHA256_PATTERN)
    source_media_type: str = Field(min_length=3, max_length=160)
    source_size_bytes: int = Field(ge=1, le=16 * 1024 * 1024, strict=True)
    readback: CanonicalArtifactCommitReadback | None = None

    @model_validator(mode="after")
    def validate_readback(self):
        proof = self.readback
        if proof is not None and any(
            getattr(proof, name) != getattr(self, name)
            for name in ("attachment_ref", "source_sha256", "source_media_type", "source_size_bytes")
        ):
            raise ValueError("attachment readback changed its durable commitment")
        return self


class GenericPackageArtifactAck(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    package_id: str = Field(pattern=r"^[A-Za-z0-9][A-Za-z0-9._:@-]{0,191}$")
    package_version: int = Field(ge=1, strict=True)
    package_digest: str = Field(pattern=SHA256_PATTERN)
    handler_ref: str = Field(pattern=r"^[A-Za-z0-9][A-Za-z0-9._:@-]{0,191}$")
    attempt_ref: str = Field(pattern=r"^[A-Za-z0-9][A-Za-z0-9._:@-]{0,191}$")
    idempotency_key: str = Field(min_length=1, max_length=200)
    transport_request_sha256: str = Field(pattern=SHA256_PATTERN)
    commits: tuple[CanonicalArtifactCommitReadback, ...] = Field(min_length=1, max_length=16)
    ack_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_ack(self):
        refs = tuple(item.attachment_ref for item in self.commits)
        if refs != tuple(sorted(set(refs))):
            raise ValueError("artifact ACK commits must be sorted and unique")
        if any(item.attempt_ref != self.attempt_ref for item in self.commits):
            raise ValueError("artifact ACK contains another Attempt")
        if canonical_sha256(self.model_dump(mode="json", exclude={"ack_sha256"})) != self.ack_sha256:
            raise ValueError("artifact ACK digest does not match")
        return self

    @classmethod
    def create(cls, **values):
        return _create_delivery_digest(cls, "ack_sha256", values)


class GenericPackageArtifactAckReceipt(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    ack_sha256: str = Field(pattern=SHA256_PATTERN)
    attempt_ref: str = Field(pattern=r"^[A-Za-z0-9][A-Za-z0-9._:@-]{0,191}$")
    receipt_ref: str = Field(pattern=r"^[A-Za-z0-9][A-Za-z0-9._:@-]{0,191}$")
    acknowledged: RequiredTrue
    receipt_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_receipt(self):
        if canonical_sha256(self.model_dump(mode="json", exclude={"receipt_sha256"})) != self.receipt_sha256:
            raise ValueError("artifact ACK receipt digest does not match")
        return self

    @classmethod
    def create(cls, **values):
        return _create_delivery_digest(cls, "receipt_sha256", values)


def _create_delivery_digest(cls, digest_field, values):
    if set(values) - (set(cls.model_fields) - {digest_field}):
        raise GenericPackageHostError("generic package contract contains unknown transport fields")
    draft = cls.model_construct(**{"schema_version": "1.0", **values}, **{digest_field: "0" * 64})
    payload = draft.model_dump(mode="json", round_trip=True)
    payload[digest_field] = canonical_sha256({key: value for key, value in payload.items() if key != digest_field})
    return cls.model_validate_json(canonical_json_bytes(payload))


class ToolAttachmentAcknowledgment(WorkbenchV2Contract):
    ack: GenericPackageArtifactAck
    receipt: GenericPackageArtifactAckReceipt | None = None

    @model_validator(mode="after")
    def validate_receipt(self):
        if self.receipt is not None and (
            self.receipt.ack_sha256 != self.ack.ack_sha256
            or self.receipt.attempt_ref != self.ack.attempt_ref
        ):
            raise ValueError("attachment ACK receipt belongs to another frozen ACK")
        return self


class ToolAttachmentDelivery(WorkbenchV2Contract):
    """Monotonic delivery facts within one existing B09 Attempt record."""

    commitments: tuple[ToolAttachmentCommitment, ...] = Field(min_length=1, max_length=16)
    acknowledgments: tuple[ToolAttachmentAcknowledgment, ...] = Field(default=(), max_length=16)
    canonical_result_max_bytes: int = Field(default=0, ge=0, strict=True)
    final_evidence_artifact: ArtifactRef | None = None

    @model_serializer(mode="wrap")
    def preserve_existing_shape(self, handler):
        data = handler(self)
        if not self.canonical_result_max_bytes:
            data.pop("canonical_result_max_bytes", None)
        if self.final_evidence_artifact is None:
            data.pop("final_evidence_artifact", None)
        return data

    @model_validator(mode="after")
    def validate_delivery(self):
        refs = tuple(item.attachment_ref for item in self.commitments)
        if refs != tuple(sorted(set(refs))):
            raise ValueError("attachment commitments must be sorted and unique")
        metadata = {}
        for item in self.commitments:
            value = (item.source_media_type, item.source_size_bytes)
            if metadata.setdefault(item.source_sha256, value) != value:
                raise ValueError("attachment commitments contain conflicting source metadata")
        proofs = {item.attachment_ref: item for item in self.readbacks()}
        ack_keys = tuple(item.ack.ack_sha256 for item in self.acknowledgments)
        if ack_keys != tuple(sorted(set(ack_keys))):
            raise ValueError("attachment ACKs must be sorted and unique")
        batch_keys = set()
        for item in self.acknowledgments:
            if any(proofs.get(proof.attachment_ref) != proof for proof in item.ack.commits):
                raise ValueError("attachment ACK precedes its exact durable readbacks")
            key = tuple(proof.proof_sha256 for proof in item.ack.commits)
            if key in batch_keys:
                raise ValueError("attachment batch has more than one frozen ACK")
            batch_keys.add(key)
        if sum(item.receipt is None for item in self.acknowledgments) > 1:
            raise ValueError("a new attachment batch cannot bypass an unresolved ACK")
        return self

    def readbacks(self) -> tuple[CanonicalArtifactCommitReadback, ...]:
        return tuple(item.readback for item in self.commitments if item.readback is not None)

    def artifact_refs(self) -> tuple[ArtifactRef, ...]:
        artifacts = tuple(item.artifact for item in self.readbacks())
        if self.final_evidence_artifact is not None:
            artifacts = (*artifacts, self.final_evidence_artifact)
        return unique_tool_artifact_refs(artifacts)

    def complete(self) -> bool:
        acknowledged = {
            proof.proof_sha256 for item in self.acknowledgments if item.receipt is not None
            for proof in item.ack.commits
        }
        return all(item.readback is not None and item.readback.proof_sha256 in acknowledged for item in self.commitments)


def validate_attachment_delivery_successor(previous, current) -> None:
    if previous is None:
        return
    if current is None:
        raise ValueError("attachment delivery facts were removed")
    if previous.final_evidence_artifact is not None and current != previous:
        raise ValueError("terminal attachment delivery evidence is frozen")
    if previous.canonical_result_max_bytes != current.canonical_result_max_bytes:
        raise ValueError("attachment delivery changed its frozen result bound")
    items = {item.attachment_ref: item for item in current.commitments}
    for old in previous.commitments:
        new = items.get(old.attachment_ref)
        if new is None or any(
            getattr(old, name) != getattr(new, name)
            for name in ("source_sha256", "source_media_type", "source_size_bytes")
        ) or (old.readback is not None and new.readback != old.readback):
            raise ValueError("attachment commitment was removed or rewritten")
    acks = {item.ack.ack_sha256: item for item in current.acknowledgments}
    for old in previous.acknowledgments:
        new = acks.get(old.ack.ack_sha256)
        if new is None or new.ack != old.ack or (old.receipt is not None and new.receipt != old.receipt):
            raise ValueError("attachment ACK facts were removed or rewritten")


def attachment_delivery_facts(delivery: ToolAttachmentDelivery) -> dict:
    return delivery.model_dump(mode="json", exclude={"final_evidence_artifact"})


def attachment_delivery_evidence_payload(record, *, delivery=None) -> dict:
    delivery = record.attachment_delivery if delivery is None else delivery
    pair = record.call_result_pair
    if delivery is None or pair is None or record.reservation is None:
        raise ValueError("terminal attachment evidence lacks its original Attempt pair")
    committed = {item.artifact.sha256: item.artifact.size_bytes for item in delivery.readbacks()}
    pending = {
        item.source_sha256: item.source_size_bytes for item in delivery.commitments
        if item.readback is None and item.source_sha256 not in committed
    }
    return {
        "schema_version": "1.0",
        "kind": "tool_attachment_delivery",
        "attempt_ref": record.invocation.attempt_ref,
        "request_sha256": record.invocation.request_sha256,
        "reservation": record.reservation.model_dump(mode="json"),
        "source_pair_ref": pair.pair_ref,
        "source_pair_sha256": pair.pair_sha256,
        "responsibility_receipt_ref": pair.settlement.responsibility_receipt_ref,
        "delivery": attachment_delivery_facts(delivery),
        "confirmed_attachment_bytes": sum(committed.values()),
        "unconfirmed_attachment_bytes_upper_bound": sum(pending.values()),
    }


def unique_tool_artifact_refs(artifacts: tuple[ArtifactRef, ...]) -> tuple[ArtifactRef, ...]:
    by_ref: dict[str, ArtifactRef] = {}
    by_digest: dict[str, ArtifactRef] = {}
    for artifact in artifacts:
        if (
            by_ref.setdefault(artifact.artifact_ref, artifact) != artifact
            or by_digest.setdefault(artifact.sha256, artifact) != artifact
        ):
            raise ValueError("tool artifact identity has conflicting metadata")
    return tuple(by_ref[key] for key in sorted(by_ref))


def canonical_tool_attachment_lineage(
    descriptor: ArtifactDescriptor,
    commits: tuple[CanonicalArtifactCommitReadback, ...],
) -> tuple[tuple[ArtifactRef, ...], tuple[ProvenanceRef, ...]]:
    if not commits:
        return (), ()
    if descriptor.source_kind not in {ArtifactSourceKind.TOOL_RESULT, ArtifactSourceKind.WEB_RESULT}:
        raise ValueError("only tool results may carry canonical attachments")
    refs = tuple(item.attachment_ref for item in commits)
    if len(commits) > 16 or refs != tuple(sorted(set(refs))):
        raise ValueError("tool attachment proofs must be sorted and unique")
    if any(
        item.attempt_ref != descriptor.attempt_ref
        or item.artifact.artifact_ref != f"artifact:{item.source_sha256}"
        for item in commits
    ):
        raise ValueError("tool attachment proof belongs to another Attempt")
    artifacts = unique_tool_artifact_refs(tuple(item.artifact for item in commits))
    unique_tool_artifact_refs((descriptor.artifact, *artifacts))
    provenances = []
    for item in commits:
        basis = canonical_sha256(
            [descriptor.execution_id, descriptor.owner.model_dump(mode="json"), descriptor.generation,
             descriptor.call_ref, descriptor.attempt_ref, descriptor.tool_descriptor_ref,
             item.commit_receipt_ref, item.proof_sha256]
        )
        provenances.append(ProvenanceRef(
            provenance_ref=f"tool-attachment-provenance:{basis}",
            source_kind=ProvenanceSourceKind.TOOL,
            source_ref=item.commit_receipt_ref,
            content_sha256=item.source_sha256,
            acquired_at_unix_ms=descriptor.provenance.acquired_at_unix_ms,
        ))
    return artifacts, tuple(provenances)
