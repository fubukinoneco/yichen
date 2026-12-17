from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime, timezone
from collections.abc import Callable, Iterable
import threading
from typing import Mapping, Protocol

from ..automation_event_policy import (
    is_registered_automation_trigger_event,
    is_trusted_automation_trigger_event,
)
from ..contracts import (
    InboundEvent,
    InteractionResponsePayload,
    ResponseDeliveryResult,
    ResponseDeliveryStatus,
    canonical_json_hash,
    utc_now,
)
from ..errors import HubRuntimeError
from ..experience_journal import (
    ExperienceAppendRequest,
    ExperienceConflict,
    ExperienceContent,
    ExperienceEnvelope,
    ExperienceJournalService,
    ExperienceObjectReference,
)
from ..experience_journal.errors import HUB_EXPERIENCE_PAYLOAD_TOO_LARGE
from .adapters import (
    LegacyHubResponseAdapter,
    LegacyInboundEventAdapter,
    formal_audit_extensions,
)
from .contracts import (
    AudienceVisibility,
    ChannelActor,
    ChannelNormalizedInformation,
    ChannelPath,
    CompletenessStatus,
    FinalStandardInformation,
    GovernanceProjection,
    IdentityProjection,
    InformationActorKind,
    InformationAudience,
    InformationCategory,
    InformationCompleteness,
    InformationDirection,
    IngressDomain,
    InformationRelation,
    InformationTarget,
    ModelProjectionDescription,
    ModelRole,
    ModelVisibleInformation,
    ProjectionEvidence,
    ProjectionStatus,
    RawEvidence,
    RawEvidenceStatus,
    RelationKind,
    RuntimeCorrelation,
    SourceProof,
    StructuredInformationPart,
    TargetKind,
    ThoughtCompleteness,
    ThoughtRepresentation,
    build_final_inbound,
    build_final_internal,
    build_final_outbound,
    build_model_visible_information,
    inbound_handling_extension_declared,
    inbound_handling_from_extensions,
    inbound_handling_label,
)
from .ports import (
    GovernanceProjectionPort,
    GovernanceProjectionRequest,
    IdentityProjectionPort,
    IdentityProjectionRequest,
    NoOpGovernanceProjectionPort,
    NoOpIdentityProjectionPort,
)
from .repository import SQLiteInformationControlRepository
from .self_identity import is_beichen_self_identity
from .state import InformationRecord, InformationRecordStatus


INFORMATION_NOT_READY = "beichen.information_control.not_ready"
INFORMATION_JOURNAL_CONFLICT = "beichen.information_control.journal_conflict"


class _BlockedDeliveryProjection(HubRuntimeError):
    """The exact delivery's information record has a durable local failure."""


class ExperienceJournalPort(Protocol):
    def append(self, request: ExperienceAppendRequest): ...


@dataclass(frozen=True, slots=True)
class PreparedInboundInformation:
    record: InformationRecord
    final_information: FinalStandardInformation
    model_visible_information: ModelVisibleInformation | None


@dataclass(frozen=True, slots=True)
class PreparedOutboundInformation:
    record: InformationRecord
    final_information: FinalStandardInformation


class InformationControlService:
    """Closes admission -> final information -> M01 before model access."""

    component_name = "information_control"

    def __init__(
        self,
        repository: SQLiteInformationControlRepository,
        journal: ExperienceJournalPort | ExperienceJournalService,
        *,
        identity_port: IdentityProjectionPort | None = None,
        governance_port: GovernanceProjectionPort | None = None,
        adapter: LegacyInboundEventAdapter | None = None,
        outbound_adapter: LegacyHubResponseAdapter | None = None,
    ) -> None:
        self._repository = repository
        self._journal = journal
        self._identity_port = identity_port or NoOpIdentityProjectionPort()
        self._governance_port = governance_port or NoOpGovernanceProjectionPort()
        self._adapter = adapter or LegacyInboundEventAdapter()
        self._outbound_adapter = outbound_adapter or LegacyHubResponseAdapter()
        self._delivered_source: (
            Callable[[], Iterable[ResponseDeliveryResult]] | None
        ) = None
        self._final_information_observer: (
            Callable[[FinalStandardInformation, str], None] | None
        ) = None
        self._final_information_observer_strict = False
        self._final_information_observer_lock = threading.RLock()
        self._pending_final_information_observations: dict[
            str, tuple[FinalStandardInformation, str]
        ] = {}
        self._started = False
        self._reconciled = 0
        self._last_error: str | None = None
        self._reconciled_deliveries = 0
        self._legacy_deliveries_skipped = 0
        self._delivery_reconciliation_blocked_count = 0
        self._blocked_delivery_projections: tuple[dict[str, str], ...] = ()
        self._projection_error_count = 0
        self._last_projection_error: str | None = None

    def bind_delivered_source(
        self,
        source: Callable[[], Iterable[ResponseDeliveryResult]],
    ) -> None:
        self._delivered_source = source

    def bind_final_information_observer(
        self,
        observer: Callable[[FinalStandardInformation, str], None],
        *,
        strict: bool = False,
    ) -> None:
        if not isinstance(strict, bool):
            raise TypeError("final information observer strict must be a bool")
        with self._final_information_observer_lock:
            self._final_information_observer = observer
            self._final_information_observer_strict = strict

    def final_information_for_event(
        self, event_id: str
    ) -> FinalStandardInformation | None:
        """Read an already journaled M01 fact for recovery correlation only."""

        record = self._repository.query(event_id=event_id)
        if (
            record is None
            or record.status != InformationRecordStatus.JOURNALED
            or record.final_information is None
        ):
            return None
        return record.final_information

    def start(self) -> None:
        if self._started:
            return
        self._started = True
        try:
            self._retry_pending_final_information_observations()
            self._reconciled = self.reconcile_pending_journal()
            self._reconciled_deliveries = self.reconcile_delivered_responses()
            self._last_error = None
        except Exception as exc:
            self._started = False
            self._last_error = type(exc).__name__
            raise

    def stop(self) -> None:
        self._started = False

    def health(self) -> Mapping[str, object]:
        with self._final_information_observer_lock:
            pending_observations = len(
                self._pending_final_information_observations
            )
        return {
            "status": "ready" if self._started else "stopped",
            "ready": self._started,
            "reconciled_pending_journal": self._reconciled,
            "reconciled_delivered_responses": self._reconciled_deliveries,
            "legacy_deliveries_skipped": self._legacy_deliveries_skipped,
            "delivery_reconciliation_blocked_count": self._delivery_reconciliation_blocked_count,
            "blocked_delivery_projections": [dict(item) for item in self._blocked_delivery_projections],
            "projection_error_count": self._projection_error_count,
            "last_projection_error": self._last_projection_error,
            "pending_final_information_observations": pending_observations,
            "last_error": self._last_error,
            "journal_delivery": self._repository.pending_journal_health(),
        }

    def prepare_inbound(
        self,
        event: InboundEvent,
        run_id: str,
    ) -> PreparedInboundInformation:
        # A delivered reply is already terminal in the response outbox. Repair its
        # post-delivery projection before building any later conversation context,
        # without acknowledging or sending that reply again.
        self._retry_pending_final_information_observations()
        record = self._repository.query(event_id=event.event_id)
        if record is None:
            raise HubRuntimeError(
                INFORMATION_NOT_READY,
                "The durable information admission was not found.",
            )
        if record.run_id != run_id:
            raise HubRuntimeError(
                INFORMATION_NOT_READY,
                "The information admission belongs to a different Run.",
            )
        if record.status in {
            InformationRecordStatus.CONFLICT,
            InformationRecordStatus.FAILED,
        }:
            raise HubRuntimeError(
                record.error_code or INFORMATION_NOT_READY,
                record.error_message or "The information record cannot enter the model.",
            )
        if record.status == InformationRecordStatus.ADMITTED:
            raise HubRuntimeError(
                INFORMATION_NOT_READY,
                "The information has not reached Beichen's receive boundary.",
            )

        if record.final_information is None:
            record = self._finalize_claimed(record, event)
        record = self._ensure_journaled(record)
        final = record.final_information
        if final is None or record.status != InformationRecordStatus.JOURNALED:
            raise HubRuntimeError(
                INFORMATION_NOT_READY,
                "The final information is not durably journaled.",
            )
        self._observe_final_information(
            final,
            event_id=event.event_id,
        )
        return PreparedInboundInformation(
            record=record,
            final_information=final,
            model_visible_information=(
                self._model_projection(final)
                if self._main_prompt_projection_requested(final)
                else None
            ),
        )

    def project_journaled_root(self, event_id: str, run_id: str) -> ModelVisibleInformation:
        """Recover the original model input without admitting or observing it again."""
        record = self._repository.query(event_id=event_id)
        if (
            record is None
            or record.run_id != run_id
            or record.status != InformationRecordStatus.JOURNALED
            or record.final_information is None
            or not self._main_prompt_projection_requested(record.final_information)
        ):
            raise HubRuntimeError(
                INFORMATION_NOT_READY,
                "The original input has no journaled model projection for this Run.",
            )
        return self._model_projection(record.final_information)

    def reconcile_pending_journal(self, *, limit: int = 1_000) -> int:
        reconciled = 0
        after_order = 0
        while True:
            pending = self._repository.list_pending_journal(limit=limit, after_experience_order=after_order)
            if not pending:
                return reconciled
            for record in pending:
                after_order = max(after_order, record.experience_order or 0)
                try:
                    self._ensure_journaled(record)
                    reconciled += 1
                except Exception:
                    # One poisoned record must not abort recovery of independent
                    # final results or be marked journaled to bypass its failure.
                    continue
            if len(pending) < limit:
                return reconciled

    def record_delivered_response(
        self,
        result: ResponseDeliveryResult,
    ) -> PreparedOutboundInformation | None:
        from ..framework_channel import is_legacy_framework_status_only

        if (
            result.status != ResponseDeliveryStatus.DELIVERED
            or result.response is None
            or result.sent_at is None
        ):
            raise ValueError("a delivered response with sent_at is required")
        response = result.response
        existing = self._repository.query(response_id=response.response_id)
        if existing is not None:
            prepared = self._prepare_existing_outbound(existing)
            self._observe_final_outbound(
                prepared,
                event_id=response.inbound_event_id,
            )
            return prepared
        # This ACK settles the legacy consumer's lease, not a message. Previously
        # registered information still follows its original replay path above.
        if is_legacy_framework_status_only(response):
            return None
        source_record = self._repository.query(event_id=response.inbound_event_id)
        if (
            source_record is None
            or source_record.final_information is None
            or source_record.status != InformationRecordStatus.JOURNALED
        ):
            self._legacy_deliveries_skipped += 1
            return None
        source = source_record.final_information
        channel_information = self._outbound_adapter.adapt(
            response,
            source_information=source,
            output_modality=result.output_modality,
        )
        record = self._repository.register_outbound_boundary(
            channel_information,
            response_id=response.response_id,
            run_id=response.run_id,
            sent_at=result.sent_at,
        )
        prepared = self._prepare_existing_outbound(record)
        self._observe_final_outbound(
            prepared,
            event_id=response.inbound_event_id,
        )
        return prepared

    def record_response_delivery_result(
        self,
        result: ResponseDeliveryResult,
    ) -> PreparedOutboundInformation | FinalStandardInformation | None:
        if result.status == ResponseDeliveryStatus.DELIVERED:
            return self.record_delivered_response(result)
        if result.status != ResponseDeliveryStatus.DEAD_LETTER:
            return None
        if result.response is None:
            raise ValueError("a dead-letter response payload is required")
        if result.terminal_at is None:
            raise ValueError("a dead-letter response with terminal_at is required")
        response = result.response
        source_record = self._repository.query(event_id=response.inbound_event_id)
        if source_record is None or source_record.final_information is None:
            self._legacy_deliveries_skipped += 1
            return None
        source = source_record.final_information
        information_id = f"delivery-dead-letter:{response.response_id}"
        channel = ChannelNormalizedInformation(
            information_id=information_id,
            idempotency_key=information_id,
            category=InformationCategory.SYSTEM_NOTIFICATION,
            direction=InformationDirection.INTERNAL,
            external_time=None,
            queued_at=response.created_at,
            path=source.path,
            actor=ChannelActor(
                kind=InformationActorKind.SYSTEM_COMPONENT,
                channel_account_id="beichen.response_delivery",
                display_name_snapshot="北辰响应交付",
                channel_role="runtime",
            ),
            target=source.target,
            audience=source.audience,
            content=(
                StructuredInformationPart(
                    part_id=f"{information_id}:part:0",
                    content_type="beichen.response_delivery.dead_letter",
                    data={
                        "response_id": response.response_id,
                        "run_id": response.run_id,
                        "inbound_event_id": response.inbound_event_id,
                        "error_code": result.error_code,
                        "delivery_status": result.status.value,
                    },
                ),
            ),
            relations=(
                InformationRelation(
                    kind=RelationKind.CAUSED_BY,
                    reference_id=response.response_id,
                ),
                InformationRelation(
                    kind=RelationKind.REPLY,
                    reference_id=source.information_id,
                    reference_revision=source.final_hash,
                ),
            ),
            source_proof=SourceProof(
                connector_id="beichen.response_delivery",
                adapter="beichen.runtime.outbox",
                protocol="response-outbox-v1",
                normalization_version="delivery-result-v1",
            ),
            extensions=formal_audit_extensions(source),
            raw_evidence=RawEvidence(status=RawEvidenceStatus.UNAVAILABLE),
            completeness=InformationCompleteness(
                status=CompletenessStatus.COMPLETE
            ),
        )
        record = self._repository.register_internal_boundary(
            channel,
            observed_at=result.terminal_at,
            run_id=response.run_id,
        )
        self._require_delivery_record_available(record)
        if record.final_information is None:
            evidence = (
                ProjectionEvidence(
                    provider="beichen.response_delivery",
                    evidence_id=response.response_id,
                    revision="delivery-result-v1",
                ),
            )
            identity = IdentityProjection(
                status=ProjectionStatus.RESOLVED,
                revision="beichen.response_delivery:v1",
                evidence=evidence,
                canonical_subject_id="system:beichen.response_delivery",
                canonical_display_name="北辰响应交付",
            )
            governance = GovernanceProjection(
                status=ProjectionStatus.RESOLVED,
                revision="beichen.response_delivery:v1",
                evidence=evidence,
                administrative_identity=False,
                allowed_scopes=("runtime.delivery.observe",),
                denied_scopes=("system.admin",),
            )
            source_revision = canonical_json_hash(
                {
                    "provider": "beichen.response_delivery",
                    "status": result.status.value,
                    "error_code": result.error_code,
                }
            )
            if record.boundary_at is None:
                raise HubRuntimeError(
                    INFORMATION_NOT_READY,
                    "The dead-letter information boundary is incomplete.",
                )
            final = build_final_internal(
                channel,
                observed_at=record.boundary_at,
                experience_order=record.experience_order or 1,
                standardized_at=utc_now(),
                identity=identity,
                governance=governance,
                source_revision=source_revision,
                runtime=RuntimeCorrelation(run_id=response.run_id),
            )
            record = self._repository.finalize(
                record.information_id,
                final,
                expected_revision=record.revision,
                _current=record,
            )
        record = self._journal_delivery_record(record)
        final = record.final_information
        if final is None:
            raise HubRuntimeError(
                INFORMATION_NOT_READY,
                "The dead-letter result did not produce final information.",
            )
        self._observe_final_outbound(
            PreparedOutboundInformation(record=record, final_information=final),
            event_id=response.inbound_event_id,
        )
        return final

    def record_repair_evidence(
        self,
        *,
        sequence: int,
        evidence_id: str,
        request_id: str,
        person_id: str,
        session_id: str,
        source_instance_id: str,
        activity_scope: str,
        actor_external_id: str,
        role: str,
        kind: str,
        text: str,
        code: str | None,
        occurred_at_unix_ms: int,
    ) -> FinalStandardInformation:
        """Import one desktop-owned repair transcript row through canonical M01."""

        if (
            role not in {"user", "assistant", "system"}
            or kind not in {"user_message", "assistant_message", "terminal"}
            or not evidence_id
            or not request_id
            or not person_id
            or not session_id
            or not source_instance_id
            or not activity_scope
            or not actor_external_id
            or not isinstance(sequence, int)
            or isinstance(sequence, bool)
            or sequence < 1
            or not isinstance(occurred_at_unix_ms, int)
            or isinstance(occurred_at_unix_ms, bool)
            or occurred_at_unix_ms < 0
            or not isinstance(text, str)
        ):
            raise ValueError("beichen.repair_evidence_request_invalid")
        if code is not None and (not isinstance(code, str) or not code):
            raise ValueError("beichen.repair_evidence_request_invalid")
        observed_at = datetime.fromtimestamp(
            occurred_at_unix_ms / 1000,
            tz=timezone.utc,
        )
        information_id = (
            "repair-evidence:"
            + canonical_json_hash({"repair_entry_id": evidence_id})[:40]
        )
        data: dict[str, object] = {
            "role": role,
            "kind": kind,
            "text": text,
            "code": code,
            "repair_entry_id": evidence_id,
            "request_id": request_id,
            "person_id": person_id,
            "actor_external_id": actor_external_id,
            "source_instance_id": source_instance_id,
            "activity_scope": activity_scope,
            "occurred_at_unix_ms": occurred_at_unix_ms,
            "sequence": sequence,
        }
        channel = ChannelNormalizedInformation(
            information_id=information_id,
            idempotency_key=f"repair-evidence:{evidence_id}",
            category=InformationCategory.REPAIR_EVENT,
            direction=InformationDirection.INTERNAL,
            external_time=None,
            queued_at=observed_at,
            path=ChannelPath(
                ingress_domain=IngressDomain.SYSTEM_INTERNAL,
                stable_endpoint=source_instance_id,
                activity_scope=activity_scope,
            ),
            actor=ChannelActor(
                kind=InformationActorKind.SYSTEM_COMPONENT,
                channel_account_id="beichen.recovery.repair_shell",
                display_name_snapshot="北辰修复壳",
                channel_role="repair_evidence_owner",
            ),
            target=InformationTarget(
                kind=TargetKind.THREAD,
                target_id=session_id,
                thread_id=session_id,
            ),
            audience=InformationAudience(visibility=AudienceVisibility.INTERNAL),
            content=(
                StructuredInformationPart(
                    part_id=f"{information_id}:part:0",
                    content_type="beichen.recovery.repair_evidence",
                    data=data,
                ),
            ),
            relations=(
                InformationRelation(
                    kind=RelationKind.CAUSED_BY,
                    reference_id=request_id,
                ),
            ),
            source_proof=SourceProof(
                connector_id="beichen.recovery.repair_shell",
                adapter="desktop.repair_evidence_owner",
                protocol="beichen-repair-evidence-v1",
                external_message_id=evidence_id,
                normalization_version="beichen-repair-evidence-v1",
            ),
            raw_evidence=RawEvidence(status=RawEvidenceStatus.UNAVAILABLE),
            completeness=InformationCompleteness(status=CompletenessStatus.COMPLETE),
        )
        record = self._repository.register_internal_boundary(
            channel,
            observed_at=observed_at,
            run_id=None,
        )
        if record.final_information is None:
            evidence = (
                ProjectionEvidence(
                    provider="beichen.recovery.repair_shell",
                    evidence_id=evidence_id,
                    revision="beichen-repair-evidence-v1",
                ),
            )
            final = build_final_internal(
                channel,
                observed_at=record.boundary_at or observed_at,
                experience_order=record.experience_order or 1,
                standardized_at=utc_now(),
                identity=IdentityProjection(
                    status=ProjectionStatus.RESOLVED,
                    revision="beichen.recovery.repair_shell:v1",
                    evidence=evidence,
                    canonical_subject_id="system:beichen.recovery.repair_shell",
                    canonical_display_name="北辰修复壳",
                ),
                governance=GovernanceProjection(
                    status=ProjectionStatus.RESOLVED,
                    revision="beichen.recovery.repair_shell:v1",
                    evidence=evidence,
                    administrative_identity=False,
                    allowed_scopes=("recovery.evidence.observe",),
                    denied_scopes=("system.admin",),
                ),
                source_revision=canonical_json_hash(data),
                runtime=RuntimeCorrelation(),
            )
            record = self._repository.finalize(
                record.information_id,
                final,
                expected_revision=record.revision,
                _current=record,
            )
        record = self._ensure_journaled(record)
        final = record.final_information
        if final is None:
            raise HubRuntimeError(
                INFORMATION_NOT_READY,
                "The repair evidence did not produce final information.",
            )
        self._observe_final_information(final, event_id=evidence_id)
        return final

    def record_lifecycle_information(
        self,
        *,
        event: InboundEvent,
        run_id: str,
        event_name: str,
        observed_at: datetime,
        data: Mapping[str, object],
        idempotency_key: str,
        step_id: str | None = None,
    ) -> FinalStandardInformation:
        source_record = self._repository.query(event_id=event.event_id)
        if source_record is None or source_record.final_information is None:
            raise HubRuntimeError(
                INFORMATION_NOT_READY,
                "Lifecycle information requires a journaled source experience.",
            )
        source = source_record.final_information
        information_id = (
            "lifecycle:"
            + canonical_json_hash(
                {
                    "run_id": run_id,
                    "event_name": event_name,
                    "idempotency_key": idempotency_key,
                }
            )[:40]
        )
        channel = ChannelNormalizedInformation(
            information_id=information_id,
            idempotency_key=idempotency_key,
            category=InformationCategory.SYSTEM_NOTIFICATION,
            direction=InformationDirection.INTERNAL,
            external_time=None,
            queued_at=observed_at,
            path=source.path,
            actor=ChannelActor(
                kind=InformationActorKind.SYSTEM_COMPONENT,
                channel_account_id="beichen.runtime.lifecycle",
                display_name_snapshot="北辰运行内核",
                channel_role="runtime",
            ),
            target=source.target,
            audience=source.audience,
            content=(
                StructuredInformationPart(
                    part_id=f"{information_id}:part:0",
                    content_type=f"beichen.runtime.lifecycle.{event_name}",
                    data={"event_name": event_name, **dict(data)},
                ),
            ),
            relations=(
                InformationRelation(
                    kind=RelationKind.CAUSED_BY,
                    reference_id=run_id,
                ),
                InformationRelation(
                    kind=RelationKind.REPLY,
                    reference_id=source.information_id,
                    reference_revision=source.final_hash,
                ),
            ),
            source_proof=SourceProof(
                connector_id="beichen.runtime.lifecycle",
                adapter="beichen.runtime",
                protocol="runtime-lifecycle-v1",
                normalization_version="runtime-lifecycle-v1",
            ),
            extensions=formal_audit_extensions(source),
            raw_evidence=RawEvidence(status=RawEvidenceStatus.UNAVAILABLE),
            completeness=InformationCompleteness(
                status=CompletenessStatus.COMPLETE
            ),
        )
        record = self._repository.register_internal_boundary(
            channel,
            observed_at=observed_at,
            run_id=run_id,
        )
        if record.final_information is None:
            evidence = (
                ProjectionEvidence(
                    provider="beichen.runtime.lifecycle",
                    evidence_id=idempotency_key,
                    revision="runtime-lifecycle-v1",
                ),
            )
            final = build_final_internal(
                channel,
                observed_at=record.boundary_at or observed_at,
                experience_order=record.experience_order or 1,
                standardized_at=utc_now(),
                identity=IdentityProjection(
                    status=ProjectionStatus.RESOLVED,
                    revision="beichen.runtime.lifecycle:v1",
                    evidence=evidence,
                    canonical_subject_id="system:beichen.runtime.lifecycle",
                    canonical_display_name="北辰运行内核",
                ),
                governance=GovernanceProjection(
                    status=ProjectionStatus.RESOLVED,
                    revision="beichen.runtime.lifecycle:v1",
                    evidence=evidence,
                    administrative_identity=False,
                    allowed_scopes=("runtime.lifecycle.observe",),
                    denied_scopes=("system.admin",),
                ),
                source_revision=canonical_json_hash(
                    {
                        "event_name": event_name,
                        "data": dict(data),
                        "protocol": "runtime-lifecycle-v1",
                    }
                ),
                runtime=RuntimeCorrelation(
                    run_id=run_id,
                    step_id=step_id,
                    interaction_id=(
                        event.payload.interaction_id
                        if isinstance(event.payload, InteractionResponsePayload)
                        else None
                    ),
                ),
            )
            record = self._repository.finalize(
                record.information_id,
                final,
                expected_revision=record.revision,
                _current=record,
            )
        record = self._ensure_journaled(record)
        final = record.final_information
        if final is None:
            raise HubRuntimeError(
                INFORMATION_NOT_READY,
                "Lifecycle information did not produce final information.",
            )
        self._observe_final_information(final, event_id=event.event_id)
        return final

    def record_model_thought(
        self,
        *,
        event: InboundEvent,
        run_id: str,
        invocation_id: str,
        reasoning: str | None,
        provider_channel_id: str,
        provider_model_id: str,
        provider_response_id: str | None = None,
        representation: ThoughtRepresentation = (
            ThoughtRepresentation.PROVIDER_UNSPECIFIED
        ),
        provider_completeness: ThoughtCompleteness = (
            ThoughtCompleteness.PROVIDER_UNSPECIFIED
        ),
        observed_at: datetime | None = None,
        host_output_kind: str | None = None,
        host_tool_names: tuple[str, ...] = (),
    ) -> FinalStandardInformation | None:
        """Persist provider-exposed reasoning as M01 internal information.

        The provider route proves where the exposed text came from, but it does
        not prove whether that text is raw, summarized, or complete. Callers
        must therefore leave both qualifiers unspecified unless the provider
        contract explicitly supplies them.
        """

        text = reasoning.strip() if reasoning is not None else ""
        if not text:
            return None
        if not run_id or not invocation_id:
            raise ValueError("thought run_id and invocation_id cannot be empty")
        if not provider_channel_id or not provider_model_id:
            raise ValueError("thought provider route cannot be empty")
        if host_output_kind not in {None, "tool", "reply", "unknown"}:
            raise ValueError("thought host output kind is invalid")

        source_record = self._repository.query(event_id=event.event_id)
        if (
            source_record is None
            or source_record.final_information is None
            or source_record.status != InformationRecordStatus.JOURNALED
            or source_record.run_id != run_id
        ):
            raise HubRuntimeError(
                INFORMATION_NOT_READY,
                "Model thought requires its journaled source experience.",
            )
        source = source_record.final_information
        provider: dict[str, str] = {
            "channel_id": provider_channel_id,
            "model_id": provider_model_id,
        }
        if provider_response_id is not None and provider_response_id.strip():
            provider["response_id"] = provider_response_id.strip()
        thought_data = {
            "text": text,
            "representation": representation.value,
            "completeness": provider_completeness.value,
            "provider": provider,
        }
        if host_output_kind is not None:
            thought_data["host_output_binding"] = {
                "schema_version": 1, "owner": "beichen.agent.runner",
                "run_id": run_id, "invocation_id": invocation_id,
                "output_kind": host_output_kind,
                "requested_tool_names": list(host_tool_names) if host_output_kind == "tool" else [],
            }
        content_hash = canonical_json_hash(
            {
                "run_id": run_id,
                "invocation_id": invocation_id,
                "content": thought_data,
            }
        )
        information_id = f"model-thought:{content_hash[:40]}"
        channel = ChannelNormalizedInformation(
            information_id=information_id,
            idempotency_key=f"model-thought:{content_hash}",
            category=InformationCategory.BEICHEN_THOUGHT,
            direction=InformationDirection.INTERNAL,
            path=source.path,
            actor=ChannelActor(
                kind=InformationActorKind.BEICHEN,
                channel_account_id="beichen:self",
                display_name_snapshot="我",
                channel_role="personality_model",
            ),
            target=InformationTarget(
                kind=TargetKind.TASK,
                target_id=run_id,
                thread_id=source.target.thread_id,
            ),
            audience=InformationAudience(
                visibility=AudienceVisibility.INTERNAL,
            ),
            content=(
                StructuredInformationPart(
                    part_id=f"{information_id}:part:0",
                    content_type="beichen.model.thought.v1",
                    data=thought_data,
                ),
            ),
            relations=(
                InformationRelation(
                    kind=RelationKind.CAUSED_BY,
                    reference_id=invocation_id,
                ),
                InformationRelation(
                    kind=RelationKind.REPLY,
                    reference_id=source.information_id,
                    reference_revision=source.final_hash,
                ),
            ),
            source_proof=SourceProof(
                connector_id="beichen.llm_gateway",
                adapter="beichen.model_output_adapter",
                protocol="provider-reasoning-output-v1",
                external_message_id=provider.get("response_id"),
                normalization_version="beichen-thought-v1",
            ),
            extensions=formal_audit_extensions(source),
            raw_evidence=RawEvidence(status=RawEvidenceStatus.UNAVAILABLE),
            completeness=InformationCompleteness(
                status=CompletenessStatus.COMPLETE
            ),
        )
        boundary_at = observed_at or utc_now()
        record = self._repository.register_internal_boundary(
            channel,
            observed_at=boundary_at,
            run_id=run_id,
        )
        if record.final_information is None:
            evidence = (
                ProjectionEvidence(
                    provider="beichen.llm_gateway",
                    evidence_id=invocation_id,
                    revision="provider-reasoning-output-v1",
                ),
            )
            final = build_final_internal(
                channel,
                observed_at=record.boundary_at or boundary_at,
                experience_order=record.experience_order or 1,
                standardized_at=utc_now(),
                identity=IdentityProjection(
                    status=ProjectionStatus.RESOLVED,
                    revision="beichen-self-v1",
                    evidence=evidence,
                    canonical_subject_id="beichen:self",
                    canonical_display_name="我",
                ),
                governance=GovernanceProjection(
                    status=ProjectionStatus.RESOLVED,
                    revision="beichen-thought-v1",
                    evidence=evidence,
                    administrative_identity=False,
                    allowed_scopes=("beichen.thought.observe",),
                    denied_scopes=("system.admin",),
                ),
                source_revision=canonical_json_hash(
                    {
                        "protocol": "provider-reasoning-output-v1",
                        "content_hash": content_hash,
                        "provider": provider,
                        "representation": representation.value,
                        "completeness": provider_completeness.value,
                    }
                ),
                runtime=RuntimeCorrelation(
                    run_id=run_id,
                    step_id=invocation_id,
                    interaction_id=(
                        event.payload.interaction_id
                        if isinstance(event.payload, InteractionResponsePayload)
                        else None
                    ),
                ),
            )
            record = self._repository.finalize(
                record.information_id,
                final,
                expected_revision=record.revision,
                _current=record,
            )
        record = self._ensure_journaled(record)
        final = record.final_information
        if final is None:
            raise HubRuntimeError(
                INFORMATION_NOT_READY,
                "Model thought did not produce final information.",
            )
        self._observe_final_information(final, event_id=event.event_id)
        return final

    def reconcile_delivered_responses(self) -> int:
        if self._delivered_source is None:
            return 0
        reconciled = 0
        blocked_count = 0
        blocked: list[dict[str, str]] = []
        for result in self._delivered_source():
            try:
                if self.record_response_delivery_result(result) is not None:
                    reconciled += 1
            except _BlockedDeliveryProjection as exc:
                # The outbox is already terminal and M01 keeps the original
                # failure. Only this projection is blocked, not later records.
                blocked_count += 1
                if len(blocked) < 20:
                    blocked.append({
                        "response_id": result.response_id,
                        "information_id": exc.details["information_id"],
                        "error_code": exc.code,
                    })
        self._delivery_reconciliation_blocked_count = blocked_count
        self._blocked_delivery_projections = tuple(blocked)
        return reconciled

    def _finalize_claimed(
        self,
        record: InformationRecord,
        event: InboundEvent,
    ) -> InformationRecord:
        information = record.channel_information
        if (
            record.status != InformationRecordStatus.CLAIMED
            or information is None
            or record.run_id is None
            or record.boundary_at is None
            or record.experience_order is None
        ):
            raise HubRuntimeError(
                INFORMATION_NOT_READY,
                "The claimed information boundary is incomplete.",
            )
        if is_trusted_automation_trigger_event(event) or is_registered_automation_trigger_event(event):
            # A free-plan message enters M01 and the model, but its sender is the scheduler,
            # not a person. Any registered grant is revalidated by the plan owner at the effect boundary.
            identity = self._not_requested_identity("automation-scheduler-not-person")
            governance = self._not_requested_governance("automation-scheduler-not-person")
        elif not self._main_prompt_projection_requested(information):
            identity = self._not_requested_identity("main-prompt-not-requested")
            governance = self._not_requested_governance("main-prompt-not-requested")
            if LegacyInboundEventAdapter.is_napcat_self_echo(event, information):
                try:
                    echo_identity = self._identity_port.resolve_identity(
                        IdentityProjectionRequest(
                            run_id=record.run_id, path=information.path, actor=information.actor
                        )
                    )
                except Exception as exc:
                    # Optional echo enrichment must never prevent journaling.
                    self._projection_error_count += 1
                    self._last_projection_error = type(exc).__name__
                else:
                    if is_beichen_self_identity(echo_identity):
                        identity = echo_identity
        else:
            identity = self._identity_port.resolve_identity(
                IdentityProjectionRequest(
                    run_id=record.run_id,
                    path=information.path,
                    actor=information.actor,
                )
            )
            if (
                identity.status == ProjectionStatus.RESOLVED
                and identity.permission_group_id is not None
                and not is_beichen_self_identity(identity)
            ):
                governance = self._governance_port.project_governance(
                    GovernanceProjectionRequest(
                        run_id=record.run_id,
                        path=information.path,
                        actor=information.actor,
                        identity=identity,
                        category=information.category,
                        direction=information.direction,
                    )
                )
            else:
                governance = self._not_requested_governance(
                    "identity-not-governance-eligible"
                )
        source_revision = canonical_json_hash(
            {
                "normalization": information.source_proof.normalization_version,
                "identity_revision": identity.revision,
                "governance_revision": governance.revision,
            }
        )
        final = build_final_inbound(
            information,
            received_at=record.boundary_at,
            experience_order=record.experience_order,
            standardized_at=utc_now(),
            identity=identity,
            governance=governance,
            source_revision=source_revision,
            runtime=RuntimeCorrelation(
                run_id=record.run_id,
                interaction_id=(
                    event.payload.interaction_id
                    if isinstance(event.payload, InteractionResponsePayload)
                    else None
                ),
            ),
        )
        return self._repository.finalize(
            record.information_id,
            final,
            expected_revision=record.revision,
            _current=record,
        )

    def _ensure_journaled(self, record: InformationRecord) -> InformationRecord:
        if record.status == InformationRecordStatus.JOURNALED:
            return record
        final = record.final_information
        if final is None:
            raise HubRuntimeError(
                INFORMATION_NOT_READY,
                "Information cannot be journaled before finalization.",
            )
        if record.status == InformationRecordStatus.STANDARDIZED:
            record = self._repository.mark_journal_pending(
                record.information_id,
                expected_revision=record.revision,
                _current=record,
            )
        if record.status != InformationRecordStatus.JOURNAL_PENDING:
            raise HubRuntimeError(
                INFORMATION_NOT_READY,
                "Information is not in a recoverable journal delivery state.",
            )
        try:
            result = self._journal.append(self._append_request(final))
        except Exception as exc:
            self._repository.record_journal_error(
                record.information_id,
                error_code=exc.code if isinstance(exc, HubRuntimeError) else type(exc).__name__,
                error_message=str(exc),
            )
            raise
        if isinstance(result, ExperienceConflict):
            self._repository.mark_conflict(
                record.information_id,
                expected_revision=record.revision,
                error_code=INFORMATION_JOURNAL_CONFLICT,
                error_message=f"M01 conflict: {result.conflict_id}",
            )
            raise HubRuntimeError(
                INFORMATION_JOURNAL_CONFLICT,
                "The final information conflicts with its existing experience.",
            )
        return self._repository.mark_journaled(
            record.information_id,
            result,
            expected_revision=record.revision,
            _current=record,
        )

    def _prepare_existing_outbound(
        self,
        record: InformationRecord,
    ) -> PreparedOutboundInformation:
        self._require_delivery_record_available(record)
        if record.final_information is None:
            record = self._finalize_outbound(record)
        record = self._journal_delivery_record(record)
        final = record.final_information
        if final is None:
            raise HubRuntimeError(
                INFORMATION_NOT_READY,
                "The outbound information is incomplete.",
            )
        return PreparedOutboundInformation(record=record, final_information=final)

    @staticmethod
    def _require_delivery_record_available(record: InformationRecord) -> None:
        if record.status in {InformationRecordStatus.CONFLICT, InformationRecordStatus.FAILED}:
            raise _BlockedDeliveryProjection(
                record.error_code or INFORMATION_NOT_READY,
                record.error_message or "The delivery information is unavailable.",
                details={"information_id": record.information_id},
            )

    def _journal_delivery_record(self, record: InformationRecord) -> InformationRecord:
        self._require_delivery_record_available(record)
        try:
            journaled = self._ensure_journaled(record)
        except HubRuntimeError as exc:
            if exc.code not in {INFORMATION_JOURNAL_CONFLICT, HUB_EXPERIENCE_PAYLOAD_TOO_LARGE}:
                raise
            # These errors already wrote an exact record's conflict or pending
            # reason. Database and strict observer failures still propagate.
            raise _BlockedDeliveryProjection(
                exc.code, exc.message, details={"information_id": record.information_id}
            ) from exc
        self._require_delivery_record_available(journaled)
        return journaled

    def _observe_final_outbound(
        self,
        prepared: PreparedOutboundInformation,
        *,
        event_id: str,
    ) -> None:
        self._observe_final_information(
            prepared.final_information,
            event_id=event_id,
        )

    def _observe_final_information(
        self,
        information: FinalStandardInformation,
        *,
        event_id: str,
    ) -> None:
        with self._final_information_observer_lock:
            observer = self._final_information_observer
            strict = self._final_information_observer_strict
        if observer is None:
            return
        pending_key = f"{information.information_id}:{information.final_hash}"
        try:
            observer(information, event_id)
            with self._final_information_observer_lock:
                self._pending_final_information_observations.pop(
                    pending_key,
                    None,
                )
            self._last_projection_error = None
        except Exception as exc:
            self._projection_error_count += 1
            self._last_projection_error = type(exc).__name__
            if strict:
                with self._final_information_observer_lock:
                    self._pending_final_information_observations[pending_key] = (
                        information,
                        event_id,
                    )
                raise

    def _retry_pending_final_information_observations(self) -> None:
        with self._final_information_observer_lock:
            pending = tuple(self._pending_final_information_observations.values())
        for information, event_id in pending:
            self._observe_final_information(information, event_id=event_id)

    def _finalize_outbound(self, record: InformationRecord) -> InformationRecord:
        information = record.channel_information
        if (
            record.status != InformationRecordStatus.CLAIMED
            or information is None
            or record.boundary_at is None
            or record.experience_order is None
        ):
            raise HubRuntimeError(
                INFORMATION_NOT_READY,
                "The outbound experience boundary is incomplete.",
            )
        identity = IdentityProjection(
            status=ProjectionStatus.RESOLVED,
            revision="beichen-self-v1",
            evidence=(
                ProjectionEvidence(
                    provider="beichen.information_control",
                    evidence_id="identity:beichen:self",
                    revision="v1",
                ),
            ),
            canonical_subject_id="beichen:self",
            canonical_display_name="我",
        )
        governance = GovernanceProjection(
            status=ProjectionStatus.RESOLVED,
            revision="beichen-self-v1",
            evidence=(
                ProjectionEvidence(
                    provider="beichen.information_control",
                    evidence_id="governance:beichen:self",
                    revision="v1",
                ),
            ),
            administrative_identity=True,
            dynamic_groups=("beichen-self",),
            allowed_scopes=("beichen.expression",),
        )
        source_revision = canonical_json_hash(
            {
                "normalization": information.source_proof.normalization_version,
                "identity_revision": identity.revision,
                "governance_revision": governance.revision,
            }
        )
        final = build_final_outbound(
            information,
            sent_at=record.boundary_at,
            experience_order=record.experience_order,
            standardized_at=utc_now(),
            identity=identity,
            governance=governance,
            source_revision=source_revision,
            runtime=RuntimeCorrelation(run_id=record.run_id),
        )
        return self._repository.finalize(
            record.information_id,
            final,
            expected_revision=record.revision,
            _current=record,
        )

    @staticmethod
    def _append_request(final: FinalStandardInformation) -> ExperienceAppendRequest:
        source_references = (
            ExperienceObjectReference(
                owner_module="beichen.information_control",
                reference_kind="final_standard_information",
                reference_id=final.information_id,
                version_id=final.final_hash,
            ),
        )
        correlations = tuple(
            ExperienceObjectReference(
                owner_module="beichen.runtime",
                reference_kind=kind,
                reference_id=value,
            )
            for kind, value in (
                ("run", final.runtime.run_id),
                ("step", final.runtime.step_id),
                ("interaction", final.runtime.interaction_id),
            )
            if value is not None
        )
        boundary_at = final.received_at or final.sent_at or final.observed_at
        return ExperienceAppendRequest(
            producer_id="beichen.information_control",
            idempotency_key=(
                f"final-information:{final.information_id}:{final.final_hash}"
            ),
            envelope=ExperienceEnvelope(
                kind=_experience_kind(final.category),
                occurred_at=final.external_time,
                received_at=boundary_at,
                source_references=source_references,
                correlation_references=correlations,
                content=ExperienceContent(
                    inline_snapshot=final.model_dump(mode="json")
                ),
                extensions={
                    "beichen_information": {
                        "experience_order": final.experience_order,
                        "direction": final.direction.value,
                        "final_hash": final.final_hash,
                    }
                },
            ),
        )

    @staticmethod
    def _main_prompt_projection_requested(
        information: ChannelNormalizedInformation | FinalStandardInformation,
    ) -> bool:
        handling = inbound_handling_from_extensions(information.extensions)
        if handling is not None:
            return handling.main_prompt_eligible
        return not inbound_handling_extension_declared(information.extensions)

    @staticmethod
    def _not_requested_identity(reason: str) -> IdentityProjection:
        return IdentityProjection(
            status=ProjectionStatus.NOT_REQUESTED,
            revision="information-control:not-requested:v1",
            evidence=(
                ProjectionEvidence(
                    provider="beichen.information_control",
                    evidence_id=reason,
                ),
            ),
        )

    @staticmethod
    def _not_requested_governance(reason: str) -> GovernanceProjection:
        return GovernanceProjection(
            status=ProjectionStatus.NOT_REQUESTED,
            revision="information-control:not-requested:v1",
            evidence=(
                ProjectionEvidence(
                    provider="beichen.information_control",
                    evidence_id=reason,
                ),
            ),
        )

    @staticmethod
    def _model_projection(final: FinalStandardInformation) -> ModelVisibleInformation:
        role = {
            "inbound": ModelRole.USER,
            "outbound": ModelRole.ASSISTANT,
            "internal": ModelRole.SYSTEM,
        }[final.direction.value]
        description = ModelProjectionDescription(
            projection_version="current-information-v1",
            purpose="primary-personality-model",
            selected_part_ids=tuple(part.part_id for part in final.content),
            source_revisions=(
                final.source_revision,
                final.identity.revision,
                final.governance.revision,
            ),
            limitations=(
                "raw-evidence-excluded",
                "provider-route-excluded",
                "credential-excluded",
            ),
        )
        return build_model_visible_information(
            projection_id=(
                f"current:{final.information_id}:{final.final_hash[:16]}"
            ),
            source=final,
            role=role,
            actor_display_name=final.actor.display_name_snapshot,
            handling_label=inbound_handling_label(
                inbound_handling_from_extensions(final.extensions)
            ),
            content=final.content,
            projection=description,
        )

def _experience_kind(category: InformationCategory) -> str:
    return {
        InformationCategory.HUMAN_MESSAGE: "perception.message",
        InformationCategory.INTERACTION_RESPONSE: "perception.interaction_response",
        InformationCategory.BEICHEN_EXPRESSION: "expression.message",
        InformationCategory.SYSTEM_NOTIFICATION: "system.notification",
        InformationCategory.AUTOMATION_WAKEUP: "attention.automation_wakeup",
        InformationCategory.WORKBENCH_CALLBACK: "perception.workbench_callback",
        InformationCategory.TOOL_EVENT: "action.tool_event",
        InformationCategory.REPAIR_EVENT: "system.recovery.event",
        InformationCategory.SENSOR_OBSERVATION: "perception.sensor_observation",
        InformationCategory.BEICHEN_THOUGHT: "assimilation.beichen_thought",
    }[category]


__all__ = [
    "INFORMATION_JOURNAL_CONFLICT",
    "INFORMATION_NOT_READY",
    "InformationControlService",
    "PreparedInboundInformation",
    "PreparedOutboundInformation",
]
