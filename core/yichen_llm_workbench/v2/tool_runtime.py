from __future__ import annotations

import json
import threading
import time
from dataclasses import dataclass

from .children import ChildToolExecutionPort, ChildToolIntent
from .contracts import AgentExecutionOwner, canonical_json_bytes, canonical_sha256
from .lifecycle import EffectLeaseFence, EffectStartReceipt, ToolEffectStartRequest
from .planning import B05CorruptionError, B05DormantError, B05ProposalError
from .steps import (
    B05_TOOL_EFFECT_AUTHORITY_REF,
    CursorKind,
    FrozenStepToolAuthority,
    PreparedStepSnapshot,
    StepCursorEventData,
    StepToolDisclosureIntent,
    ToolInvocationRequest,
    open_prepared_steps,
)
from .tools.execution_gateway import (
    B03DurableToolAttemptLedger,
    B05ToolExecutionPortAdapter,
)
from .tools.execution_context import (
    ToolExecutionContextError,
    bind_disclosed_source_artifacts,
)
from .budget import ReservationKind, ReservationTerminalState
from .tool_artifacts import (
    CanonicalArtifactCommitReadback,
    GenericPackageArtifactAck,
    GenericPackageArtifactAckReceipt,
    ToolAttachmentAcknowledgment,
    ToolAttachmentCommitment,
    ToolAttachmentDelivery,
    attachment_delivery_evidence_payload,
    attachment_delivery_facts,
)
from .tools.registry import (
    _AcceptedTaskToolCatalog,
    _AcceptedTaskToolCatalogCell,
    StepToolDisclosure,
    TaskToolEnvelope,
    TaskToolEnvelopeRequest,
    ToolEnvelopeViolation,
    controller_step_disclosure_refs,
    task_tool_catalog_cache_key,
)
from .tools.tool_attempt_records import (
    GatewayAttemptPhase,
    ToolBackendRequest,
    ToolAuthorizationDecision,
    ToolGatewayInvocation,
)


@dataclass(frozen=True, slots=True)
class _AcceptedStepToolAuthority:
    authority: FrozenStepToolAuthority
    materialization: object
    registry: object
    prepared_route: object
    disclosure_intent: StepToolDisclosureIntent
    step_id: str
    envelope: TaskToolEnvelope
    disclosure: StepToolDisclosure
    allowed_refs: tuple[str, ...]
    expected_descriptors: tuple[object, ...]
    expected_capabilities: tuple[str, ...]
    expected_permissions: tuple[str, ...]
    disclosed_refs: tuple[str, ...]
    expected_disclosed_descriptors: tuple[object, ...]

    def matches(
        self,
        *,
        authority: FrozenStepToolAuthority,
        materialization: object,
        registry: object,
        prepared_route: object,
        disclosure_intent: StepToolDisclosureIntent,
        step_id: str,
    ) -> bool:
        return bool(
            (self.authority is authority or self.authority == authority)
            and self.materialization is materialization
            and self.registry is registry
            and (
                self.prepared_route is prepared_route
                or self.prepared_route == prepared_route
            )
            and self.disclosure_intent is disclosure_intent
            and self.step_id == step_id
        )

    def validate_runtime_authority(
        self,
        envelope: TaskToolEnvelope,
        disclosure: StepToolDisclosure,
    ) -> None:
        materialization = self.materialization
        registry = self.registry
        runtime_generation = envelope.generation
        if (
            runtime_generation < 1
            or self.prepared_route != materialization.route
            or envelope.execution_id != self.authority.execution_id
            or envelope.management_registry_sha256 != registry.registry_sha256
            or envelope.descriptor_refs != self.allowed_refs
            or envelope.descriptors != self.expected_descriptors
            or envelope.allowed_capability_refs != self.expected_capabilities
            or envelope.allowed_permission_refs != self.expected_permissions
            or envelope.policy_ref != materialization.context_policy.tool_policy_ref
            or disclosure.execution_id != self.authority.execution_id
            or disclosure.generation != runtime_generation
            or disclosure.step_id != self.step_id
            or disclosure.envelope_sha256 != envelope.envelope_sha256
            or disclosure.descriptor_refs != self.disclosed_refs
            or disclosure.disclosed_descriptors
            != self.expected_disclosed_descriptors
            or disclosure.policy_receipt_ref
            != _controller_ref(
                "step-tool-disclosure",
                materialization.context_policy.tool_policy_sha256,
                self.step_id,
                self.disclosure_intent.value,
                runtime_generation,
            )
        ):
            raise B05CorruptionError(
                "durable Step tool authority differs from its admission materialization"
            )


class _AcceptedStepToolAuthorityCell:
    """One bounded current-Step acceptance slot owned by the live Task epoch."""

    __slots__ = ("_accepted", "_lock")

    def __init__(self) -> None:
        self._accepted: _AcceptedStepToolAuthority | None = None
        self._lock = threading.Lock()

    def resolve(self, *, builder, **identity) -> _AcceptedStepToolAuthority:
        with self._lock:
            accepted = self._accepted
            if accepted is not None and accepted.matches(**identity):
                return accepted
            accepted = builder()
            if type(accepted) is not _AcceptedStepToolAuthority:
                raise B05CorruptionError(
                    "durable Step tool authority acceptance returned a foreign value"
                )
            self._accepted = accepted
            return accepted


class KernelToolArtifactCommitter:
    """Commit package bytes under the already authorized B09 Attempt."""

    def __init__(self, *, task_store, lifecycle, budget_governor, attempt_ledger, child_intent_reader=None, b05_codec=None):
        if getattr(attempt_ledger, "_store", None) is not task_store:
            raise ToolExecutionContextError("artifact ingress must reuse the Task's B09 store")
        self._task_store = task_store
        self._lifecycle = lifecycle
        self._budget_governor = budget_governor
        self._attempt_ledger = attempt_ledger
        self._child_intent_reader = child_intent_reader
        self._b05_codec = b05_codec

    def bind(self, *, request):
        return _KernelToolArtifactScope(self, request)

    def _scope(self, request, control):
        from .tools.execution_gateway import B04ToolEffectStartVerifier

        if type(request) is not ToolBackendRequest:
            raise ToolExecutionContextError("artifact ingress lacks its exact backend request")
        control.assert_request(request)
        if getattr(self._attempt_ledger, "_execution_id", None) != request.execution_id:
            raise ToolExecutionContextError("artifact ingress belongs to another Task")
        record = self._attempt_ledger.read(request.attempt_ref)
        if (
            record is None or record.backend_request != request
            or record.invocation.execution_id != request.execution_id
            or record.invocation.generation != request.generation
            or record.invocation.step_id != request.step_id
            or not record.authorization.allowed
            or record.phase not in {GatewayAttemptPhase.EXECUTING, GatewayAttemptPhase.OUTCOME_UNKNOWN}
            or record.reservation is None or record.dispatch is None
        ):
            raise ToolExecutionContextError("artifact ingress lacks a physical Attempt claim")
        verified = B04ToolEffectStartVerifier(
            self._lifecycle,
            self._child_intent_reader,
            b05_codec=self._b05_codec,
        ).verify_tool_effect_start(
            invocation=record.invocation, effect_receipt=record.b04_effect_receipt,
            authorization=record.authorization,
        )
        if verified is None or verified != record.effect_start_verification:
            raise ToolExecutionContextError("artifact ingress lost its protected effect proof")
        snapshots = tuple(
            item for item in self._budget_governor.read_state(request.execution_id).reservations
            if item.reservation.reservation_id == record.reservation.reservation_id
        )
        if len(snapshots) != 1:
            raise ToolExecutionContextError("artifact ingress lacks its original reservation")
        snapshot = snapshots[0]
        reservation = snapshot.reservation
        if (
            reservation.reservation_sha256 != record.reservation.reservation_sha256
            or reservation.execution_id != request.execution_id
            or reservation.consumer != AgentExecutionOwner(
                task_execution_id=request.execution_id,
                identity=self._lifecycle.read_lifecycle_view(
                    request.execution_id
                ).main_agent.identity,
            )
            or reservation.generation != request.generation
            or reservation.subject_ref != request.attempt_ref
            or reservation.kind is not ReservationKind.ATTEMPT
            or snapshot.terminal_state not in {ReservationTerminalState.ACTIVE, ReservationTerminalState.UNKNOWN_LIABILITY}
            or snapshot.dispatch is None
            or snapshot.dispatch.dispatch_sha256 != record.dispatch.dispatch_sha256
        ):
            raise ToolExecutionContextError("artifact ingress crossed its budget owner or dispatch")
        return record, snapshot

    def _replace_delivery(self, record, delivery):
        if record.attachment_delivery == delivery:
            return record
        replacement = record.advance(
            attachment_delivery=delivery,
            updated_at_unix_ms=max(record.updated_at_unix_ms, time.time_ns() // 1_000_000),
        )
        return self._attempt_ledger.compare_and_swap(
            expected_sha256=record.record_sha256,
            replacement=replacement,
        )

    @staticmethod
    def _require_unsettled_artifact_dimension(record):
        pair = record.call_result_pair
        if pair is not None and pair.projected_result.lossless_measurement.artifact_bytes.value is not None:
            raise ToolExecutionContextError("attachment delivery cannot extend a known artifact settlement")

    @staticmethod
    def _assert_package(record, values):
        descriptor = record.frozen_envelope.descriptor(record.invocation.descriptor_ref)
        if descriptor is None or (
            descriptor.origin.package_id, descriptor.origin.package_version,
            descriptor.origin.package_digest, descriptor.origin.package_handler_ref,
            record.invocation.attempt_ref, record.invocation.idempotency_key,
        ) != tuple(values[name] for name in (
            "package_id", "package_version", "package_digest", "handler_ref", "attempt_ref", "idempotency_key",
        )):
            raise ToolExecutionContextError("artifact ingress names another frozen package")

    @staticmethod
    def _proof(request, owner, attachment, artifact, package):
        receipt_basis = canonical_sha256([
            request.model_dump(mode="json"), owner.model_dump(mode="json"),
            package["package_id"], package["package_version"], package["package_digest"],
            package["handler_ref"], attachment.attachment_ref, artifact.model_dump(mode="json"),
        ])
        return CanonicalArtifactCommitReadback.create(
            attempt_ref=request.attempt_ref, attachment_ref=attachment.attachment_ref,
            source_sha256=attachment.sha256, source_media_type=attachment.media_type,
            source_size_bytes=len(attachment.data), artifact=artifact,
            commit_receipt_ref=f"tool-artifact-commit:{receipt_basis}",
            committed=True, read_back_verified=True,
        )

    @staticmethod
    def _delivery_size_bound(record, delivery, package, batch_refs):
        # Sizing dictionaries are never published as readback proofs.
        preview = attachment_delivery_facts(delivery)
        proofs = {}
        for item in preview["commitments"]:
            proof = item["readback"]
            if proof is None:
                proof = {
                    "schema_version": "1.0", "attempt_ref": package["attempt_ref"],
                    **{key: item[key] for key in ("attachment_ref", "source_sha256", "source_media_type", "source_size_bytes")},
                    "artifact": {"artifact_ref": "artifact:" + item["source_sha256"], "sha256": item["source_sha256"],
                                 "media_type": item["source_media_type"], "size_bytes": item["source_size_bytes"]},
                    "commit_receipt_ref": "tool-artifact-commit:" + "0" * 64,
                    "committed": True, "read_back_verified": True,
                    "proof_sha256": "0" * 64,
                }
                item["readback"] = proof
            proofs[item["attachment_ref"]] = proof
        batches = {tuple(proof["attachment_ref"] for proof in item["ack"]["commits"]) for item in preview["acknowledgments"]}
        if batch_refs not in batches:
            preview["acknowledgments"].append({
                "ack": {"schema_version": "1.0", **package, "transport_request_sha256": "0" * 64,
                        "commits": [proofs[ref] for ref in batch_refs], "ack_sha256": "0" * 64},
                "receipt": None,
            })
        for item in preview["acknowledgments"]:
            if item["receipt"] is None:
                item["receipt"] = {"schema_version": "1.0", "ack_sha256": "0" * 64,
                                   "attempt_ref": package["attempt_ref"], "receipt_ref": "x" * 192,
                                   "acknowledged": True, "receipt_sha256": "0" * 64}
        projection = [
            {"attachment_ref": proof["attachment_ref"], "artifact": proof["artifact"],
             "commit_receipt_ref": proof["commit_receipt_ref"], "proof_sha256": proof["proof_sha256"]}
            for ref, proof in proofs.items() if ref in batch_refs
        ]
        evidence_preview = {
            "schema_version": "1.0", "kind": "tool_attachment_delivery",
            "attempt_ref": record.invocation.attempt_ref,
            "request_sha256": record.invocation.request_sha256,
            "reservation": record.reservation.model_dump(mode="json"),
            "source_pair_ref": "x" * 192, "source_pair_sha256": "0" * 64,
            "responsibility_receipt_ref": "x" * 192, "delivery": preview,
            "confirmed_attachment_bytes": 32 * 1024 * 1024,
            "unconfirmed_attachment_bytes_upper_bound": 32 * 1024 * 1024,
        }
        return (
            len(canonical_json_bytes(preview)),
            len(canonical_json_bytes(evidence_preview)),
            len(canonical_json_bytes(projection)) + 64,
        )

    def _check_delivery_budget(self, record, snapshot, delivery, package, batch_refs, external_bytes=0):
        metadata_bound, evidence_bound, projection_bound = self._delivery_size_bound(record, delivery, package, batch_refs)
        sources = {item.source_sha256: item.source_size_bytes for item in delivery.commitments}
        if (
            sum(sources.values()) > 32 * 1024 * 1024
            or external_bytes + sum(sources.values()) + 2 * delivery.canonical_result_max_bytes
            + 2 * metadata_bound + evidence_bound + 128 > snapshot.reservation.reserved.artifact_bytes
        ):
            raise ToolExecutionContextError("attachment delivery exceeds its cumulative reserved byte bound")
        return projection_bound

    def commit_batch_and_readback(
        self, *, request, attachments, canonical_result_max_bytes, control,
        outcome_known, cumulative_usage, business_result_size_bytes, **package,
    ) -> tuple[CanonicalArtifactCommitReadback, ...]:
        from .tools.generic_package_host import GenericPackageBinaryAttachment

        record, snapshot = self._scope(request, control)
        self._assert_package(record, package)
        if (
            type(attachments) is not tuple or not (1 <= len(attachments) <= 16)
            or any(type(item) is not GenericPackageBinaryAttachment for item in attachments)
            or len({item.attachment_ref for item in attachments}) != len(attachments)
            or type(canonical_result_max_bytes) is not int or canonical_result_max_bytes <= 0
            or type(business_result_size_bytes) is not int or business_result_size_bytes < 0
        ):
            raise ToolExecutionContextError("artifact ingress batch has foreign request facts")
        previous = record.attachment_delivery
        if previous is not None and previous.final_evidence_artifact is not None:
            raise ToolExecutionContextError("attachment delivery is terminally frozen")
        commitments = {} if previous is None else {item.attachment_ref: item for item in previous.commitments}
        new_refs = set()
        for attachment in attachments:
            item = ToolAttachmentCommitment(
                attachment_ref=attachment.attachment_ref, source_sha256=attachment.sha256,
                source_media_type=attachment.media_type, source_size_bytes=len(attachment.data),
            )
            old = commitments.get(item.attachment_ref)
            if old is not None:
                if old.model_dump(exclude={"readback"}) != item.model_dump(exclude={"readback"}):
                    raise ToolExecutionContextError("attachment ref changed its committed content")
            else:
                commitments[item.attachment_ref] = item
                new_refs.add(item.attachment_ref)
        if len(commitments) > 16:
            raise ToolExecutionContextError("attachment delivery exceeds its frozen result count")
        delivery = ToolAttachmentDelivery(
            commitments=tuple(commitments[key] for key in sorted(commitments)),
            acknowledgments=() if previous is None else previous.acknowledgments,
            canonical_result_max_bytes=canonical_result_max_bytes,
        )
        if previous is not None and previous.canonical_result_max_bytes != canonical_result_max_bytes:
            raise ToolExecutionContextError("attachment result bound changed")
        if record.phase is GatewayAttemptPhase.OUTCOME_UNKNOWN and new_refs and (
            not outcome_known or cumulative_usage.unknown_dimensions()
        ):
            raise ToolExecutionContextError("another unknown result cannot introduce attachments")
        if previous is not None and any(item.receipt is None for item in previous.acknowledgments) and new_refs:
            raise ToolExecutionContextError("a new attachment batch cannot bypass its pending ACK")
        if new_refs or any(item.readback is None for item in commitments.values()):
            self._require_unsettled_artifact_dimension(record)
        batch_refs = tuple(sorted(item.attachment_ref for item in attachments))
        external_bytes = cumulative_usage.artifact_bytes.value
        if external_bytes is None:
            raise ToolExecutionContextError("attachment ingress lacks the external artifact measurement")
        projection_bound = self._check_delivery_budget(record, snapshot, delivery, package, batch_refs, external_bytes)
        if business_result_size_bytes + projection_bound > canonical_result_max_bytes:
            raise ToolExecutionContextError("attachment refs exceed the package result bound")
        record = self._replace_delivery(record, delivery)
        by_digest = {proof.source_sha256: proof.artifact for proof in delivery.readbacks()}
        for attachment in sorted(attachments, key=lambda item: item.attachment_ref):
            item = commitments[attachment.attachment_ref]
            if item.readback is not None:
                self._task_store.read_artifact(request.execution_id, item.readback.artifact)
                continue
            artifact = by_digest.get(attachment.sha256)
            if artifact is None:
                artifact = self._task_store.put_artifact(
                    request.execution_id, attachment.data, media_type=attachment.media_type,
                )
                if self._task_store.read_artifact(request.execution_id, artifact) != attachment.data:
                    raise ToolExecutionContextError("canonical attachment readback differs")
                by_digest[attachment.sha256] = artifact
            if artifact.media_type != attachment.media_type or artifact.size_bytes != len(attachment.data):
                raise ToolExecutionContextError("canonical attachment metadata conflicts")
            proof = self._proof(request, record.invocation.owner, attachment, artifact, package)
            commitments[item.attachment_ref] = item.model_copy(update={"readback": proof})
            delivery = delivery.model_copy(update={"commitments": tuple(commitments[key] for key in sorted(commitments))})
            record = self._replace_delivery(record, delivery)
        return tuple(commitments[ref].readback for ref in batch_refs)

    def prepare_ack(self, *, request, ack, control):
        record, snapshot = self._scope(request, control)
        if type(ack) is not GenericPackageArtifactAck or record.attachment_delivery is None:
            raise ToolExecutionContextError("attachment ACK lacks its committed delivery")
        delivery = record.attachment_delivery
        batch = tuple(proof.proof_sha256 for proof in ack.commits)
        for item in delivery.acknowledgments:
            if tuple(proof.proof_sha256 for proof in item.ack.commits) == batch:
                if item.receipt is None:
                    self._require_unsettled_artifact_dimension(record)
                return item.ack, item.receipt
        self._require_unsettled_artifact_dimension(record)
        acknowledged = {proof.proof_sha256 for item in delivery.acknowledgments for proof in item.ack.commits}
        unacknowledged = {proof.proof_sha256 for proof in delivery.readbacks()} - acknowledged
        if not unacknowledged or not unacknowledged.issubset(batch):
            raise ToolExecutionContextError("new ACK must close its original unacknowledged batch")
        acknowledgments = tuple(sorted(
            (*delivery.acknowledgments, ToolAttachmentAcknowledgment(ack=ack)), key=lambda item: item.ack.ack_sha256,
        ))
        updated = delivery.model_copy(update={"acknowledgments": acknowledgments})
        package = ack.model_dump(mode="python", include={
            "package_id", "package_version", "package_digest", "handler_ref", "attempt_ref", "idempotency_key",
        })
        self._check_delivery_budget(record, snapshot, updated, package, tuple(proof.attachment_ref for proof in ack.commits))
        self._replace_delivery(record, updated)
        return ack, None

    def accept_ack(self, *, request, receipt, control):
        record, _ = self._scope(request, control)
        if type(receipt) is not GenericPackageArtifactAckReceipt or record.attachment_delivery is None:
            raise ToolExecutionContextError("attachment receipt lacks its frozen ACK")
        delivery = record.attachment_delivery
        items = {item.ack.ack_sha256: item for item in delivery.acknowledgments}
        item = items.get(receipt.ack_sha256)
        if item is None or (item.receipt is not None and item.receipt != receipt):
            raise ToolExecutionContextError("attachment receipt changed its original ACK")
        if item.receipt is None:
            self._require_unsettled_artifact_dimension(record)
        items[receipt.ack_sha256] = item.model_copy(update={"receipt": receipt})
        self._replace_delivery(record, delivery.model_copy(update={
            "acknowledgments": tuple(items[key] for key in sorted(items)),
        }))

    def freeze_final_evidence(self, *, request, control):
        record, snapshot = self._scope(request, control)
        delivery = record.attachment_delivery
        if delivery is None or delivery.final_evidence_artifact is not None:
            return record
        if record.phase is not GatewayAttemptPhase.OUTCOME_UNKNOWN:
            raise ToolExecutionContextError("attachment evidence requires its original unknown pair")
        self._require_unsettled_artifact_dimension(record)
        payload = canonical_json_bytes(attachment_delivery_evidence_payload(record))
        sources = {item.source_sha256: item.source_size_bytes for item in delivery.commitments}
        pair = record.call_result_pair
        raw_bytes = pair.projected_result.artifact_bundle.descriptor.artifact.size_bytes
        if (
            sum(sources.values()) + raw_bytes + len(payload) > snapshot.reservation.reserved.artifact_bytes
        ):
            raise ToolExecutionContextError("terminal attachment evidence exceeds its original reservation")
        artifact = self._task_store.put_artifact(request.execution_id, payload, media_type="application/json")
        if self._task_store.read_artifact(request.execution_id, artifact) != payload:
            raise ToolExecutionContextError("terminal attachment evidence readback differs")
        return self._replace_delivery(record, delivery.model_copy(update={"final_evidence_artifact": artifact}))


class _KernelToolArtifactScope:
    def __init__(self, owner, request):
        self._owner = owner
        self._request = request

    def commit_batch_and_readback(self, **values):
        return self._owner.commit_batch_and_readback(request=self._request, **values)

    def prepare_ack(self, **values):
        return self._owner.prepare_ack(request=self._request, **values)

    def accept_ack(self, **values):
        return self._owner.accept_ack(request=self._request, **values)

    def freeze_final_evidence(self, **values):
        return self._owner.freeze_final_evidence(request=self._request, **values)


def _stable_ref(prefix: str, *parts: object) -> str:
    return f"{prefix}:{canonical_sha256([str(item) for item in parts])}"


def _controller_ref(prefix: str, *parts: object) -> str:
    return f"{prefix}-{canonical_sha256([str(item) for item in parts])[:48]}"


class KernelStepToolCallFactory:
    """Bind one model-selected call to current B05 and B04 controller facts."""

    def __init__(
        self,
        *,
        kernel: object,
        prepared: PreparedStepSnapshot,
        envelope: TaskToolEnvelope,
        disclosure: StepToolDisclosure,
    ) -> None:
        self._kernel = kernel
        self._prepared = prepared
        self._envelope = envelope
        self._disclosure = disclosure

    def prepare_call(
        self,
        *,
        request: object,
        attempt_ref: str,
        effect_receipt: EffectStartReceipt,
        envelope: TaskToolEnvelope,
        disclosure: StepToolDisclosure,
    ) -> tuple[ToolGatewayInvocation, ToolAuthorizationDecision]:
        if type(request) is not ToolInvocationRequest:
            raise B05ProposalError("tool call factory requires a typed request")
        prepared = self._prepared
        kernel = self._kernel
        if envelope != self._envelope or disclosure != self._disclosure:
            raise B05CorruptionError("tool call authority changed after Step disclosure")
        view = kernel.composition.lifecycle.read_lifecycle_view(
            prepared.activation.execution_id
        )
        if (
            request.step_id != prepared.step.step_id
            or envelope.execution_id != prepared.activation.execution_id
            or envelope.generation != view.generation
            or disclosure.execution_id != envelope.execution_id
            or disclosure.generation != envelope.generation
            or disclosure.step_id != prepared.step.step_id
            or disclosure.envelope_sha256 != envelope.envelope_sha256
            or request.tool_ref not in disclosure.descriptor_refs
            or request.tool_ref not in prepared.route.capability.allowed_tool_refs
            or effect_receipt.authority_ref != B05_TOOL_EFFECT_AUTHORITY_REF
            or effect_receipt.kind != "tool"
            or effect_receipt.task_execution_id != envelope.execution_id
            or effect_receipt.idempotency_key != attempt_ref
            or effect_receipt.authorized_generation != envelope.generation
            or effect_receipt.resulting_generation != envelope.generation
            or effect_receipt.sink_claim.idempotency_key != attempt_ref
        ):
            raise B05CorruptionError(
                "tool call lacks its exact Step, generation, disclosure, or B04 receipt"
            )
        descriptor = envelope.descriptor(request.tool_ref)
        if descriptor is None:
            raise B05ProposalError("tool descriptor is outside the Task envelope")
        try:
            descriptor.validate_arguments(request.arguments)
        except ValueError as error:
            raise B05ProposalError("tool arguments violate the disclosed schema") from error
        try:
            source_artifacts = bind_disclosed_source_artifacts(
                descriptor=descriptor,
                arguments=request.arguments,
                disclosed_artifacts=prepared.projection.artifact_refs,
            )
        except ToolExecutionContextError as error:
            raise B05ProposalError(str(error)) from error

        state = kernel.composition.b05_codec.read_fold(
            kernel.composition.lifecycle,
            envelope.execution_id,
        )
        open_steps = tuple(
            item
            for item in open_prepared_steps(state)
            if item.step.step_id == prepared.step.step_id
        )
        intents = tuple(
            item.body.cursor
            for item in state.decoded_events
            if isinstance(item.body, StepCursorEventData)
            and item.body.cursor.kind is CursorKind.TOOL_INTENT
            and item.body.cursor.step_id == prepared.step.step_id
            and item.body.cursor.attempt_id == attempt_ref
        )
        if len(open_steps) != 1 or open_steps[0] != prepared or len(intents) != 1:
            raise B05CorruptionError("tool call lacks one durable open-Step intent")
        intent = intents[0]
        if (
            intent.request_sha256 != canonical_sha256(request)
            or intent.frozen_step_sha256 != prepared.frozen_snapshot_sha256
        ):
            raise B05CorruptionError("tool call differs from its durable TOOL_INTENT")

        invocation = ToolGatewayInvocation.create(
            execution_id=envelope.execution_id,
            owner=prepared.step.owner,
            generation=envelope.generation,
            step_id=prepared.step.step_id,
            plan_item_id=prepared.activation.active_plan_item_id,
            plan_revision_id=prepared.activation.plan_revision_id,
            attempt_ref=attempt_ref,
            call_ref=_stable_ref("tool-call", attempt_ref, intent.request_sha256),
            descriptor_ref=request.tool_ref,
            task_envelope_sha256=envelope.envelope_sha256,
            step_disclosure_sha256=disclosure.disclosure_sha256,
            arguments=json.loads(canonical_json_bytes(request.arguments)),
            source_artifacts=source_artifacts,
            idempotency_key=attempt_ref,
            effect_intent_ref=attempt_ref,
            effect_intent_sha256=canonical_sha256(intent),
            effect_authorization_payload_sha256=(
                effect_receipt.authorization_payload_sha256
            ),
            requested_at_unix_ms=effect_receipt.trusted_now_unix_ms,
        )
        decision = ToolAuthorizationDecision.create(
            attempt_ref=attempt_ref,
            descriptor_ref=request.tool_ref,
            allowed=True,
            policy_ref=envelope.policy_ref,
            reason_code="policy.allowed",
            decision_receipt_ref=_stable_ref(
                "tool-decision",
                attempt_ref,
                disclosure.disclosure_sha256,
            ),
        )
        return invocation, decision


class KernelTaskToolExecutionPort:
    """Resolve the one kernel-owned B09 gateway lazily for an open Task Step."""

    def __init__(self, *, kernel: object, execution_id: str) -> None:
        self._kernel = kernel
        self._execution_id = execution_id

    def _prepared(self) -> PreparedStepSnapshot:
        kernel = self._kernel
        state = kernel.composition.b05_codec.read_fold(
            kernel.composition.lifecycle,
            self._execution_id,
        )
        open_steps = open_prepared_steps(state)
        if len(open_steps) != 1:
            raise B05DormantError("tool execution requires one durable open Step")
        return open_steps[0]

    def _recovery_authority(
        self,
        *,
        prepared: PreparedStepSnapshot,
        view,
        envelope: TaskToolEnvelope,
        disclosure: StepToolDisclosure,
    ) -> tuple[TaskToolEnvelope, StepToolDisclosure]:
        """Re-fence a frozen disclosure for a successor Main session.

        B05 keeps the original Step projection immutable.  After a process
        restart, however, the new B04 generation needs a new runtime envelope
        before it can make a fresh B09 Attempt.  An already durable Attempt
        must keep using its original envelope so that reconciliation remains an
        exact replay.
        """

        if envelope.generation == view.generation:
            return envelope, disclosure
        if envelope.generation > view.generation:
            raise B05CorruptionError(
                "durable Step tool authority is ahead of its Task fence"
            )
        kernel = self._kernel
        state = kernel.composition.b05_codec.read_fold(
            kernel.composition.lifecycle,
            self._execution_id,
        )
        recovery_claims = tuple(
            item.body.cursor
            for item in state.decoded_events
            if isinstance(item.body, StepCursorEventData)
            and item.body.cursor.step_id == prepared.step.step_id
            and item.body.cursor.kind is CursorKind.RECOVERY_CLAIM
        )
        session = view.current_session
        if (
            not recovery_claims
            or session is None
            or recovery_claims[-1].recovery_generation != view.generation
            or recovery_claims[-1].recovery_session_id != session.session_id
        ):
            raise B05CorruptionError(
                "durable Step tool authority lacks its current recovery claim"
            )

        tool_intents = tuple(
            item.body.cursor
            for item in state.decoded_events
            if isinstance(item.body, StepCursorEventData)
            and item.body.cursor.step_id == prepared.step.step_id
            and item.body.cursor.kind is CursorKind.TOOL_INTENT
        )
        if len(tool_intents) > 1:
            raise B05CorruptionError("one Step cannot own multiple tool Attempts")
        if tool_intents:
            # Startup recovery may already have terminalized an old B09
            # Attempt.  Reconciliation must receive that Attempt's exact
            # envelope rather than a newly re-fenced one.
            record = B03DurableToolAttemptLedger(
                store=kernel.task_store,
                execution_id=self._execution_id,
            ).read(tool_intents[0].attempt_id)
            if record is not None:
                return record.frozen_envelope, record.frozen_disclosure

        registry = kernel.composition.tool_registry
        try:
            rebound_envelope = registry.freeze_task_envelope(
                TaskToolEnvelopeRequest(
                    created_by_controller=True,
                    execution_id=self._execution_id,
                    generation=view.generation,
                    management_registry_sha256=(
                        registry.management_snapshot.registry_sha256
                    ),
                    allowed_tool_refs=envelope.descriptor_refs,
                    allowed_capability_refs=envelope.allowed_capability_refs,
                    allowed_permission_refs=envelope.allowed_permission_refs,
                    policy_ref=envelope.policy_ref,
                    frozen_at_unix_ms=envelope.frozen_at_unix_ms,
                )
            )
            rebound_disclosure = registry.disclose_step_tools(
                envelope=rebound_envelope,
                step_id=prepared.step.step_id,
                descriptor_refs=disclosure.descriptor_refs,
                policy_receipt_ref=_controller_ref(
                    "step-tool-disclosure",
                    kernel.composition.resolve_execution_materialization(
                        self._execution_id
                    ).context_policy.tool_policy_sha256,
                    prepared.step.step_id,
                    prepared.projection_request.tool_disclosure_intent.value,
                    view.generation,
                ),
                disclosed_at_unix_ms=disclosure.disclosed_at_unix_ms,
            )
        except Exception as error:
            raise B05CorruptionError(
                "durable Step tool authority could not be re-fenced for recovery"
            ) from error
        return rebound_envelope, rebound_disclosure

    def _authority(
        self,
        prepared: PreparedStepSnapshot,
    ) -> tuple[TaskToolEnvelope, StepToolDisclosure]:
        kernel = self._kernel
        view = kernel.composition.lifecycle.read_lifecycle_view(self._execution_id)
        request = prepared.projection_request
        authority = request.tool_authority
        if (
            type(authority) is not FrozenStepToolAuthority
            or authority.execution_id != self._execution_id
            or authority.step_id != prepared.step.step_id
        ):
            raise B05CorruptionError(
                "durable Step tool authority is absent or outside its Task fence"
            )
        try:
            materialization = (
                kernel.composition.resolve_execution_materialization(
                    self._execution_id
                )
            )
            tool_registry = kernel.composition.tool_registry
            registry = tool_registry.management_snapshot
        except Exception as error:
            raise B05CorruptionError(
                "durable Step tool authority lost its admission materialization"
            ) from error
        disclosure_intent = request.tool_disclosure_intent
        if type(disclosure_intent) is not StepToolDisclosureIntent:
            raise B05CorruptionError(
                "durable Step tool authority has an untyped disclosure intent"
            )
        identity = {
            "authority": authority,
            "materialization": materialization,
            "registry": registry,
            "prepared_route": prepared.route,
            "disclosure_intent": disclosure_intent,
            "step_id": prepared.step.step_id,
        }

        def accept() -> _AcceptedStepToolAuthority:
            if authority.schema_version == "2.0":
                catalog = authority.task_catalog_ref
                disclosure_ref = authority.step_disclosure_ref
                if catalog is None or disclosure_ref is None:
                    raise B05CorruptionError(
                        "durable Step tool authority reference is incomplete"
                    )
                cached_value = getattr(
                    getattr(kernel, "task_store", None),
                    "_cached_live_value",
                    None,
                )
                def build_catalog():
                    return _AcceptedTaskToolCatalog(
                        tool_registry.accept_referenced_task_envelope(
                            catalog,
                            kernel.task_store.read_artifact(
                                self._execution_id,
                                catalog.catalog_artifact,
                            ),
                        ),
                        catalog.catalog_artifact,
                    )
                try:
                    if not callable(cached_value):
                        accepted_catalog = build_catalog()
                    else:
                        catalog_cell = cached_value(
                            self._execution_id,
                            "tool-authority.task-envelope.v2",
                            "current",
                            _AcceptedTaskToolCatalogCell,
                            immutable=True,
                        )
                        if type(catalog_cell) is not _AcceptedTaskToolCatalogCell:
                            raise ToolEnvelopeViolation(
                                "Task tool catalog cache contains a foreign value"
                            )
                        accepted_catalog = catalog_cell.resolve(
                            key=task_tool_catalog_cache_key(catalog),
                            artifact=catalog.catalog_artifact,
                            builder=build_catalog,
                        )
                    envelope = accepted_catalog.envelope
                    disclosure = tool_registry.accept_referenced_step_disclosure(
                        envelope=envelope,
                        reference=disclosure_ref,
                    )
                except ToolEnvelopeViolation as error:
                    raise B05CorruptionError(
                        "durable Step tool authority reference is corrupt"
                    ) from error
            else:
                envelope, disclosure = self._parse_authority(authority)
            authority.bind_runtime_authority(envelope, disclosure)
            allowed_refs = tuple(
                sorted(materialization.route.capability.allowed_tool_refs)
            )
            registered = {
                item.descriptor_ref: item for item in registry.descriptors
            }
            expected_descriptors = tuple(
                registered.get(ref) for ref in allowed_refs
            )
            if any(item is None for item in expected_descriptors):
                raise B05CorruptionError(
                    "durable Step tool authority names an unregistered descriptor"
                )
            expected_capabilities = tuple(
                sorted(
                    {
                        capability
                        for descriptor in expected_descriptors
                        for capability in descriptor.required_capability_refs
                    }
                )
            )
            expected_permissions = tuple(
                sorted(
                    {
                        permission
                        for descriptor in expected_descriptors
                        for permission in descriptor.security.permission_refs
                    }
                )
            )
            try:
                disclosed_refs = controller_step_disclosure_refs(
                    allowed_descriptor_refs=allowed_refs,
                    disclosure_intent=disclosure_intent.value,
                )
            except ToolEnvelopeViolation as error:
                raise B05CorruptionError(
                    "durable Step tool authority has an invalid disclosure subset"
                ) from error
            accepted = _AcceptedStepToolAuthority(
                **identity,
                envelope=envelope,
                disclosure=disclosure,
                allowed_refs=allowed_refs,
                expected_descriptors=expected_descriptors,
                expected_capabilities=expected_capabilities,
                expected_permissions=expected_permissions,
                disclosed_refs=disclosed_refs,
                expected_disclosed_descriptors=tuple(
                    registered[ref] for ref in disclosed_refs
                ),
            )
            accepted.validate_runtime_authority(envelope, disclosure)
            return accepted

        cached = getattr(
            getattr(kernel, "task_store", None),
            "_cached_live_value",
            None,
        )
        if callable(cached):
            cell = cached(
                self._execution_id,
                "tool-runtime.accepted-step-authority.v1",
                "current",
                _AcceptedStepToolAuthorityCell,
                immutable=True,
            )
            if type(cell) is not _AcceptedStepToolAuthorityCell:
                raise B05CorruptionError(
                    "durable Step tool authority cache contains a foreign value"
                )
            accepted = cell.resolve(builder=accept, **identity)
        else:
            accepted = accept()
        envelope, disclosure = accepted.envelope, accepted.disclosure
        if envelope.generation > view.generation:
            raise B05CorruptionError(
                "durable Step tool authority is ahead of its Task fence"
            )
        if envelope.generation != view.generation:
            envelope, disclosure = self._recovery_authority(
                prepared=prepared,
                view=view,
                envelope=envelope,
                disclosure=disclosure,
            )
            accepted.validate_runtime_authority(envelope, disclosure)
        return envelope, disclosure

    @staticmethod
    def _parse_authority(
        authority: FrozenStepToolAuthority,
    ) -> tuple[TaskToolEnvelope, StepToolDisclosure]:
        if authority.task_envelope is None or authority.step_disclosure is None:
            raise B05CorruptionError("durable Step tool authority is not legacy inline")
        try:
            return (
                TaskToolEnvelope.model_validate_json(
                    canonical_json_bytes(authority.task_envelope)
                ),
                StepToolDisclosure.model_validate_json(
                    canonical_json_bytes(authority.step_disclosure)
                ),
            )
        except (TypeError, ValueError) as error:
            raise B05CorruptionError("durable Step tool authority is corrupt") from error

    def _gateway(self):
        kernel = self._kernel
        try:
            return kernel.tool_gateway(self._execution_id)
        except Exception as error:
            raise B05DormantError(
                "Task B09 gateway must be published before effect-start"
            ) from error

    def ensure_ready(self, prepared: PreparedStepSnapshot) -> bool:
        envelope, disclosure = self._authority(prepared)
        refs = frozenset(disclosure.descriptor_refs)
        if not refs:
            return False
        with self._kernel._management_lock:
            existing = self._kernel._tool_gateways.get(self._execution_id)
            existing_refs = self._kernel._tool_gateway_descriptor_refs.get(
                self._execution_id
            )
        if existing is not None:
            if existing_refs != envelope.descriptor_refs:
                raise B05DormantError(
                    "Task B09 gateway differs from its frozen tool envelope"
                )
            self._kernel.tool_gateway(self._execution_id)
            return False
        self._kernel.compose_tool_runtime(
            execution_id=self._execution_id,
            envelope=envelope,
        )
        return True

    def _adapter(self) -> B05ToolExecutionPortAdapter:
        prepared = self._prepared()
        envelope, disclosure = self._authority(prepared)
        if not disclosure.descriptor_refs:
            raise B05ProposalError("the current Step disclosed no executable tools")
        gateway = self._gateway()
        return B05ToolExecutionPortAdapter(
            gateway=gateway,
            envelope=envelope,
            disclosure=disclosure,
            call_factory=KernelStepToolCallFactory(
                kernel=self._kernel,
                prepared=prepared,
                envelope=envelope,
                disclosure=disclosure,
            ),
        )

    def reconcile(self, *, attempt_id: str):
        return self._adapter().reconcile(attempt_id=attempt_id)

    def dispatch_claimed(
        self,
        *,
        request: ToolInvocationRequest,
        attempt_id: str,
        claim: EffectStartReceipt,
    ):
        return self._adapter().dispatch_claimed(
            request=request,
            attempt_id=attempt_id,
            claim=claim,
        )


class KernelChildToolExecutionPort(ChildToolExecutionPort):
    """Execute durable B08 intents through the Task's one B09 gateway."""

    def __init__(self, *, kernel: object, child_intent_reader: object) -> None:
        self._kernel = kernel
        self._intents = child_intent_reader

    def _authority(self, intent: ChildToolIntent, *, recovering: bool = False):
        kernel = self._kernel
        view = kernel.composition.lifecycle.read_lifecycle_view(
            intent.task_execution_id
        )
        assignment = next(
            item for item in view.child_assignments
            if item.assignment_id == intent.assignment_id
        )
        materialization = kernel.composition.resolve_execution_materialization(
            intent.task_execution_id
        )
        registry = kernel.composition.tool_registry
        allowed_refs = tuple(sorted(materialization.route.capability.allowed_tool_refs))
        descriptors = tuple(
            registry.management_snapshot.descriptor(ref) for ref in allowed_refs
        )
        if (
            intent != self._intents.child_tool_intent_for_task(
                intent.task_execution_id, intent.attempt_ref
            )
            or (
                view.generation != intent.task_generation
                and not (recovering and view.generation > intent.task_generation)
            )
            or assignment.child_identity != intent.child_identity
            or (
                assignment.current_generation != intent.runtime_generation
                and not (
                    recovering
                    and assignment.current_generation > intent.runtime_generation
                )
            )
            or not set(intent.capability_subset).issubset(allowed_refs)
            or intent.call.tool_ref not in intent.capability_subset
            or any(item is None for item in descriptors)
        ):
            raise B05CorruptionError("Child tool intent lost its assignment authority")
        envelope = registry.freeze_task_envelope(
            TaskToolEnvelopeRequest(
                created_by_controller=True,
                execution_id=intent.task_execution_id,
                generation=view.generation,
                management_registry_sha256=registry.management_snapshot.registry_sha256,
                allowed_tool_refs=allowed_refs,
                allowed_capability_refs=tuple(sorted({
                    cap for item in descriptors for cap in item.required_capability_refs
                })),
                allowed_permission_refs=tuple(sorted({
                    permission for item in descriptors
                    for permission in item.security.permission_refs
                })),
                policy_ref=materialization.context_policy.tool_policy_ref,
                frozen_at_unix_ms=intent.requested_at_unix_ms,
            )
        )
        disclosure = registry.disclose_step_tools(
            envelope=envelope,
            step_id=intent.step_id,
            descriptor_refs=intent.capability_subset,
            policy_receipt_ref=_controller_ref(
                "child-tool-disclosure", intent.assignment_id,
                intent.runtime_generation, intent.turn_index,
            ),
            disclosed_at_unix_ms=intent.requested_at_unix_ms,
        )
        return view, assignment, envelope, disclosure

    def execute(self, *, intent: ChildToolIntent):
        kernel = self._kernel
        durable = B03DurableToolAttemptLedger(
            store=kernel.task_store,
            execution_id=intent.task_execution_id,
        ).read(intent.attempt_ref)
        view, assignment, envelope, disclosure = self._authority(
            intent,
            recovering=durable is not None,
        )
        gateway = kernel.compose_tool_runtime(
            execution_id=intent.task_execution_id,
            envelope=envelope,
        )
        existing = gateway.read_attempt(intent.attempt_ref)
        if existing is not None:
            pair = gateway.reconcile(
                envelope=existing.frozen_envelope,
                disclosure=existing.frozen_disclosure,
                attempt_ref=intent.attempt_ref,
            )
            return self._model_result(gateway, pair)
        descriptor = envelope.descriptor(intent.call.tool_ref)
        if descriptor is None:
            raise B05ProposalError("Child tool is outside its frozen envelope")
        descriptor.validate_arguments(intent.call.arguments)
        source_artifacts = bind_disclosed_source_artifacts(
            descriptor=descriptor,
            arguments=intent.call.arguments,
            disclosed_artifacts=intent.input_artifacts,
        )
        session = view.current_session
        if session is None or session.lease_id is None or session.lease_owner_ref is None:
            raise B05DormantError("Child tool requires the current Main lease")
        lease_fence = EffectLeaseFence(
            task_execution_id=view.execution_id,
            session_id=session.session_id,
            lease_id=session.lease_id,
            lease_owner_ref=session.lease_owner_ref,
            generation=view.generation,
            ledger_sequence=view.head_sequence,
            lease_deadline_unix_ms=session.lease_deadline_unix_ms,
        )
        request = ToolEffectStartRequest(
            authority_ref=B05_TOOL_EFFECT_AUTHORITY_REF,
            task_execution_id=view.execution_id,
            command_id=_controller_ref("child-tool-effect-start", intent.attempt_ref),
            idempotency_key=intent.attempt_ref,
            expected_head_sequence=view.head_sequence,
            expected_head_transaction_sha256=view.head_transaction_sha256,
            expected_generation=view.generation,
            subject_ref=intent.step_id,
            intent_ref=intent.attempt_ref,
            intent_sha256=canonical_sha256(intent),
            start_deadline_unix_ms=session.lease_deadline_unix_ms,
            lease_fence=lease_fence,
            lease_owner_ref=session.lease_owner_ref,
            artifact_refs=intent.input_artifacts,
        )
        effect_receipt = kernel.composition.lease_manager.start_if_current(request)
        child_owner = AgentExecutionOwner(
            task_execution_id=view.execution_id,
            identity=intent.child_identity,
            parent_main_agent=assignment.parent_main_agent.as_ref(),
            assignment_id=intent.assignment_id,
        )
        invocation = ToolGatewayInvocation.create(
            execution_id=view.execution_id,
            owner=child_owner,
            generation=view.generation,
            step_id=intent.step_id,
            plan_item_id=intent.assignment_id,
            plan_revision_id=_controller_ref("child-tool-plan", intent.assignment_id),
            attempt_ref=intent.attempt_ref,
            call_ref=_stable_ref("child-tool-call", intent.attempt_ref),
            descriptor_ref=intent.call.tool_ref,
            task_envelope_sha256=envelope.envelope_sha256,
            step_disclosure_sha256=disclosure.disclosure_sha256,
            arguments=json.loads(canonical_json_bytes(intent.call.arguments)),
            source_artifacts=source_artifacts,
            idempotency_key=intent.attempt_ref,
            effect_intent_ref=intent.attempt_ref,
            effect_intent_sha256=canonical_sha256(intent),
            effect_authorization_payload_sha256=effect_receipt.authorization_payload_sha256,
            requested_at_unix_ms=effect_receipt.trusted_now_unix_ms,
        )
        decision = ToolAuthorizationDecision.create(
            attempt_ref=intent.attempt_ref,
            descriptor_ref=intent.call.tool_ref,
            allowed=True,
            policy_ref=envelope.policy_ref,
            reason_code="policy.allowed",
            decision_receipt_ref=_stable_ref("child-tool-decision", intent.attempt_ref),
        )
        pair = gateway.execute(
            envelope=envelope,
            disclosure=disclosure,
            invocation=invocation,
            effect_receipt=effect_receipt,
            authorization=decision,
        )
        return self._model_result(gateway, pair)

    @staticmethod
    def _model_result(gateway, pair):
        from .tools.result_projection import tool_result_feedback

        pair = gateway.complete_unknown_result(pair)
        result = pair.projected_result.result
        return {"tool_feedback": tool_result_feedback(result), "content": result.model_projection}


__all__ = ["KernelChildToolExecutionPort", "KernelStepToolCallFactory", "KernelTaskToolExecutionPort", "KernelToolArtifactCommitter"]
