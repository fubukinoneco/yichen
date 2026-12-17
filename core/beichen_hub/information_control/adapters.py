from __future__ import annotations

from collections.abc import Callable, Mapping
from dataclasses import dataclass
from datetime import datetime, timezone
from typing import Any, Literal
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError

from ..contracts.content import (
    AttachmentContentPart,
    MentionContentPart,
    ReferenceContentPart,
    StructuredContentPart,
    TextContentPart,
)
from ..contracts.event import (
    ActorKind,
    EventType,
    InboundEvent,
    InteractionResponsePayload,
    MessagePayload,
    ScheduledTaskTriggerPayload,
    SessionScope,
    SystemEventPayload,
)
from ..contracts.response import (
    HubResponse,
    ResponseAttachmentItem,
    ResponseConfirmationRequestItem,
    ResponseErrorItem,
    ResponseInputRequestItem,
    ResponseStatusItem,
    ResponseTextItem,
    ResponseFormalTaskTerminalItem,
    HubResponseKind,
)
from ..contracts.delivery import OutputDeliveryModality
from ..contracts.connector import ReplyDecision, ReplyDecisionReason
from .contracts import (
    AttachmentInformationPart,
    AudienceVisibility,
    ChannelActor,
    ChannelNormalizedInformation,
    ChannelPath,
    CompletenessStatus,
    ExtensionVisibility,
    FinalStandardInformation,
    INBOUND_HANDLING_EXTENSION_NAMESPACE,
    INBOUND_HANDLING_EXTENSION_TYPE_NAME,
    INBOUND_HANDLING_EXTENSION_VERSION,
    INTERACTION_MODALITY_EXTENSION_NAMESPACE,
    INTERACTION_MODALITY_EXTENSION_TYPE_NAME,
    INTERACTION_MODALITY_EXTENSION_VERSION,
    InboundHandlingExtensionValue,
    InboundProcessingAnnotation,
    InformationActorKind,
    InformationAudience,
    InformationCategory,
    InformationCompleteness,
    InformationDirection,
    InformationExtension,
    InteractionModalityExtensionValue,
    InformationRelation,
    InformationTarget,
    IngressDomain,
    MentionInformationPart,
    OrderedInformationPart,
    RawEvidence,
    RawEvidenceStatus,
    ReferenceInformationPart,
    RelationKind,
    SourceProof,
    StructuredInformationPart,
    TargetKind,
    TextInformationPart,
    canonical_json_hash,
)


_DROP_STRUCTURED_KEYS = {
    "credential",
    "credential_ref",
    "metadata",
    "model_route",
    "private",
    "raw",
    "raw_payload",
    "route",
    "sender",
}


SOURCE_TIME_EXTENSION_NAMESPACE = "beichen.information"
SOURCE_TIME_EXTENSION_TYPE_NAME = "source_time"
SOURCE_TIME_EXTENSION_VERSION = "1"

FORMAL_AUDIT_EXTENSION_NAMESPACE = "beichen.xingshi"
FORMAL_AUDIT_EXTENSION_TYPE_NAME = "formal_audit"


def formal_audit_extensions(
    source: ChannelNormalizedInformation,
) -> tuple[InformationExtension, ...]:
    """Carry only the host's audit disposition into derived information."""
    if (
        source.path.ingress_domain != IngressDomain.SYSTEM_INTERNAL
        or source.path.stable_endpoint != "module:xingshi_graph"
    ):
        return ()
    return tuple(
        extension
        for extension in source.extensions
        if extension.namespace == FORMAL_AUDIT_EXTENSION_NAMESPACE
        and extension.type_name == FORMAL_AUDIT_EXTENSION_TYPE_NAME
        and extension.version == "1"
        and extension.visibility == ExtensionVisibility.FACT_ONLY
        and isinstance(extension.value.get("job_id"), str)
        and source.path.activity_scope == f"activity:{extension.value['job_id']}"
    )


@dataclass(frozen=True, slots=True)
class _ExternalTimeResolution:
    value: datetime
    raw_source_time: str | None
    resolution: Literal[
        "explicit_offset",
        "inferred_workspace_timezone",
        "event_occurred_at",
        "degraded_received_at",
    ]
    assumed_timezone: str | None
    sort_basis: Literal["external_time", "received_at"]


def _mapping(value: Any) -> Mapping[str, Any]:
    return value if isinstance(value, Mapping) else {}


def _text(value: Any) -> str | None:
    return value if isinstance(value, str) and value.strip() else None


def _safe_structured(value: Any) -> Any:
    if isinstance(value, Mapping):
        return {
            str(key): _safe_structured(item)
            for key, item in value.items()
            if isinstance(key, str) and not _is_private_key(key)
        }
    if isinstance(value, list):
        return [_safe_structured(item) for item in value]
    if value is None or isinstance(value, (str, int, float, bool)):
        return value
    return str(value)


def _is_private_key(key: str) -> bool:
    normalized = key.lower()
    if normalized in _DROP_STRUCTURED_KEYS:
        return True
    return any(
        normalized.startswith(prefix)
        for prefix in (
            "credential_",
            "model_route_",
            "private_",
            "raw_",
            "sender_",
        )
    )


def _safe_filename(value: str | None) -> str | None:
    if value is None:
        return None
    return value.replace("\\", "/").rsplit("/", 1)[-1]


class LegacyInboundEventAdapter:
    normalization_version = "legacy-inbound-event-v1"
    default_timezone = "Etc/UTC"

    def __init__(
        self,
        *,
        timezone_provider: Callable[[], str] | None = None,
    ) -> None:
        """Create an adapter with the workspace timezone used for naive source times.

        Legacy events are already required to carry an aware ``received_at`` by
        the event contract.  Only the optional source timestamp can be naive or
        malformed, so the fallback remains deliberately local to this adapter.
        """

        self._timezone_provider = timezone_provider

    def __call__(self, event: InboundEvent) -> ChannelNormalizedInformation:
        return self.adapt(event)

    def channel_path(self, event: InboundEvent) -> ChannelPath:
        return self._path(event, self._standard_snapshot(event))

    def adapt(self, event: InboundEvent) -> ChannelNormalizedInformation:
        standard = self._standard_snapshot(event)
        path = self._path(event, standard)
        target = self._target(event, standard)
        content = self._content(event)
        raw_hash = canonical_json_hash(event.raw_payload)
        external_time = self._external_time_resolution(event, standard)
        return ChannelNormalizedInformation(
            information_id=(
                _text(standard.get("information_id")) or str(event.event_id)
            ),
            idempotency_key=str(event.deduplication_key),
            category=self._category(event, standard),
            direction=InformationDirection.INBOUND,
            external_time=external_time.value,
            queued_at=None,
            path=path,
            actor=self._actor(event, standard),
            target=target,
            audience=self._audience(target),
            content=content,
            relations=self._relations(event),
            source_proof=self._source_proof(event, standard),
            raw_evidence=RawEvidence(
                status=RawEvidenceStatus.LEGACY_EPHEMERAL,
                sha256=raw_hash,
            ),
            completeness=InformationCompleteness(status=CompletenessStatus.COMPLETE),
            extensions=self._extensions(event, standard, external_time),
        )

    @staticmethod
    def _standard_snapshot(event: InboundEvent) -> Mapping[str, Any]:
        return _mapping(event.metadata.get("standard_information"))

    @staticmethod
    def _extensions(
        event: InboundEvent,
        standard: Mapping[str, Any],
        external_time: "_ExternalTimeResolution",
    ) -> tuple[InformationExtension, ...]:
        extensions: list[InformationExtension] = []
        handling = LegacyInboundEventAdapter._formal_handling_extension(event)
        if handling is None:
            handling = LegacyInboundEventAdapter._framework_handling_extension(event, standard)
        if handling is None:
            handling = LegacyInboundEventAdapter._napcat_handling_extension(
                event,
                standard,
            )
        if handling is not None:
            extensions.append(handling)
        audit = LegacyInboundEventAdapter._formal_audit_extension(event)
        if audit is None:
            audit = LegacyInboundEventAdapter._task_boundary_audit_extension(event)
        if audit is not None:
            extensions.append(audit)
        modality = LegacyInboundEventAdapter._interaction_modality_extension(standard)
        if modality is not None:
            extensions.append(modality)
        extensions.append(
            LegacyInboundEventAdapter._source_time_extension(external_time)
        )
        return tuple(extensions)

    @staticmethod
    def _task_boundary_audit_extension(event: InboundEvent) -> InformationExtension | None:
        from ..xingshi_notice_policy import is_trusted_xingshi_task_boundary

        if not is_trusted_xingshi_task_boundary(event):
            return None
        notice = event.payload.data["notice"]
        data = notice["data"]
        return InformationExtension(
            namespace="beichen.xingshi", type_name="task_boundary_audit", version="1",
            visibility=ExtensionVisibility.FACT_ONLY,
            value={
                "schema_version": 1,
                "notice_id": notice["notice_id"], "source_id": notice["source_id"],
                "actor_id": notice["actor_id"], "workspace_id": notice["workspace_id"],
                "database_workspace_id": data["database_workspace_id"],
                "formal_run_id": data["formal_run_id"], "generation": data["generation"],
                "task_kind": data["task_kind"], "phase": data["phase"], "phase_version": 1,
                "outcome_id": data.get("outcome_id"),
                "frozen_boundary_text_sha256": event.payload.data["frozen_boundary_text_sha256"],
                "trusted_host_scope": event.source.metadata["beichen_trusted_host_scope"],
            },
        )

    @staticmethod
    def _formal_audit_extension(
        event: InboundEvent,
    ) -> InformationExtension | None:
        source = event.source
        job_id = _text(source.metadata.get("formal_job_id"))
        if (
            source.adapter != "xingshi_formal"
            or source.instance_id != "formal-analysis-v1"
            or source.module_id != "xingshi_graph"
            or source.metadata.get("context_policy") != "formal_input_only"
            or source.metadata.get("memory_policy") != "audit_only"
            or source.metadata.get("tool_policy")
            not in {"formal_no_tools", "formal_long_task"}
            or event.event_type != EventType.SCHEDULED_TASK_TRIGGER
            or event.session.scope != SessionScope.INTERNAL
            or event.actor.kind != ActorKind.SERVICE
            or job_id is None
            or event.session.external_id != job_id
        ):
            return None
        return InformationExtension(
            namespace=FORMAL_AUDIT_EXTENSION_NAMESPACE,
            type_name=FORMAL_AUDIT_EXTENSION_TYPE_NAME,
            version="1",
            visibility=ExtensionVisibility.FACT_ONLY,
            value={"job_id": job_id},
        )

    @staticmethod
    def _source_time_extension(
        resolution: _ExternalTimeResolution,
    ) -> InformationExtension:
        value: dict[str, Any] = {
            "raw_source_time": resolution.raw_source_time,
            "resolution": resolution.resolution,
            "sort_basis": resolution.sort_basis,
        }
        if resolution.assumed_timezone is not None:
            value["assumed_timezone"] = resolution.assumed_timezone
        return InformationExtension(
            namespace=SOURCE_TIME_EXTENSION_NAMESPACE,
            type_name=SOURCE_TIME_EXTENSION_TYPE_NAME,
            version=SOURCE_TIME_EXTENSION_VERSION,
            visibility=ExtensionVisibility.FACT_ONLY,
            value=value,
        )

    @staticmethod
    def _formal_handling_extension(
        event: InboundEvent,
    ) -> InformationExtension | None:
        source = event.source
        if (
            source.adapter != "xingshi_formal"
            or source.instance_id != "formal-analysis-v1"
            or source.module_id != "xingshi_graph"
            or source.metadata.get("context_policy") != "formal_input_only"
        ):
            return None
        handling = InboundHandlingExtensionValue(main_prompt_eligible=False)
        return InformationExtension(
            namespace=INBOUND_HANDLING_EXTENSION_NAMESPACE,
            type_name=INBOUND_HANDLING_EXTENSION_TYPE_NAME,
            version=INBOUND_HANDLING_EXTENSION_VERSION,
            visibility=ExtensionVisibility.MODEL_ELIGIBLE,
            value=handling.model_dump(mode="json"),
        )

    @staticmethod
    def _interaction_modality_extension(
        standard: Mapping[str, Any],
    ) -> InformationExtension | None:
        if _text(standard.get("input_modality")) != "voice":
            return None
        value = InteractionModalityExtensionValue(
            note="语音输入",
            input_modality="voice",
        )
        return InformationExtension(
            namespace=INTERACTION_MODALITY_EXTENSION_NAMESPACE,
            type_name=INTERACTION_MODALITY_EXTENSION_TYPE_NAME,
            version=INTERACTION_MODALITY_EXTENSION_VERSION,
            visibility=ExtensionVisibility.FACT_ONLY,
            value=value.model_dump(mode="json"),
        )

    @staticmethod
    def _framework_handling_extension(event: InboundEvent, standard: Mapping[str, Any]) -> InformationExtension | None:
        from ..connectors.framework import FRAMEWORK_ADAPTER, FRAMEWORK_CONNECTOR_ID
        from ..framework_pdi import PDI_ROUTE_KEY, native_event_route, session_for

        source = _mapping(standard.get("source"))
        actor = _mapping(standard.get("actor"))
        target = _mapping(standard.get("target"))
        address = _mapping(target.get("address"))
        candidate = event.metadata.get("inbound_handling_candidate")
        kind = address.get("scope")
        pdi = native_event_route(event, standard) if PDI_ROUTE_KEY in event.metadata else None
        if PDI_ROUTE_KEY in event.metadata and pdi is None:
            return None
        expected_session = (session_for(pdi) if pdi is not None else
            f"framework:{event.source.instance_id}:{kind}:{target.get('target_id')}")
        if (
            event.event_type != EventType.MESSAGE
            or event.source.adapter != FRAMEWORK_ADAPTER
            or event.source.module_id != FRAMEWORK_CONNECTOR_ID
            or standard.get("connector_id") != FRAMEWORK_CONNECTOR_ID
            or source.get("platform") != FRAMEWORK_ADAPTER
            or (actor.get("kind"), event.actor.kind.value) not in {
                ("user", "user"), ("bot", "service"),
            }
            or actor.get("external_id") != event.actor.external_id
            or standard.get("memory_policy") != "write"
            or kind not in {"group", "direct"}
            or address.get("workspace_id") != event.source.instance_id
            or event.session.session_id != expected_session
            or not isinstance(candidate, Mapping)
            or candidate != standard.get("reply_decision")
        ):
            return None
        try:
            decision = ReplyDecision.model_validate(candidate)
        except ValueError:
            return None
        if standard.get("reply_policy") != ("should_reply" if decision.should_reply else "no_reply"):
            return None
        return InformationExtension(
            namespace=INBOUND_HANDLING_EXTENSION_NAMESPACE,
            type_name=INBOUND_HANDLING_EXTENSION_TYPE_NAME,
            version=INBOUND_HANDLING_EXTENSION_VERSION,
            visibility=ExtensionVisibility.MODEL_ELIGIBLE,
            value=InboundHandlingExtensionValue(main_prompt_eligible=decision.should_reply).model_dump(mode="json"),
        )

    @staticmethod
    def _napcat_handling_extension(
        event: InboundEvent,
        standard: Mapping[str, Any],
    ) -> InformationExtension | None:
        if not LegacyInboundEventAdapter._is_napcat_human_message(standard):
            return None
        candidate = event.metadata.get("inbound_handling_candidate")
        snapshot = standard.get("reply_decision")
        if not isinstance(candidate, Mapping) or candidate != snapshot:
            return None
        try:
            decision = ReplyDecision.model_validate(candidate)
        except ValueError:
            return None
        expected_policy = "should_reply" if decision.should_reply else "no_reply"
        if _text(standard.get("reply_policy")) != expected_policy:
            return None
        handling = InboundHandlingExtensionValue(
            main_prompt_eligible=decision.should_reply,
            annotations=(
                (
                    InboundProcessingAnnotation(
                        code="reply_trigger_suppressed",
                        note="已拒收",
                        reason="qq_refused_id",
                        policy_revision="napcat.reply-decision@1",
                    ),
                )
                if decision.annotation == "已拒收"
                else ()
            ),
        )
        return InformationExtension(
            namespace=INBOUND_HANDLING_EXTENSION_NAMESPACE,
            type_name=INBOUND_HANDLING_EXTENSION_TYPE_NAME,
            version=INBOUND_HANDLING_EXTENSION_VERSION,
            visibility=ExtensionVisibility.MODEL_ELIGIBLE,
            value=handling.model_dump(mode="json"),
        )

    @staticmethod
    def _is_napcat_human_message(standard: Mapping[str, Any]) -> bool:
        source = _mapping(standard.get("source"))
        source_metadata = _mapping(source.get("metadata"))
        actor = _mapping(standard.get("actor"))
        return (
            _text(standard.get("connector_id")) == "napcat.qq.main"
            and _text(source.get("platform")) == "qq"
            and _text(source_metadata.get("post_type")) == "message"
            and _text(actor.get("kind")) == "user"
        )

    @staticmethod
    def is_napcat_self_echo(event: InboundEvent, information: ChannelNormalizedInformation) -> bool:
        """Allow identity enrichment for trusted OneBot self echoes, not other silent messages."""
        if (
            event.event_type != EventType.MESSAGE
            or event.source.adapter != "napcat.qq.main"
            or event.source.module_id != "napcat.qq.main"
            or event.direct_user_interaction
            or event.source.metadata.get("reply_policy") != "no_reply"
            or information.path.ingress_domain != IngressDomain.EXTERNAL_CHANNEL
        ):
            return False
        standard = _mapping(event.metadata.get("standard_information"))
        actor = _mapping(standard.get("actor"))
        self_id = _mapping(actor.get("metadata")).get("self_id")
        if (
            not LegacyInboundEventAdapter._is_napcat_human_message(standard)
            or not isinstance(self_id, str)
            or not self_id.isascii()
            or not self_id.isdecimal()
            or self_id != event.actor.external_id
            or self_id != actor.get("external_id")
            or self_id != information.actor.channel_account_id
            or information.path.stable_endpoint != f"qq:{self_id}"
            or standard.get("reply_policy") != "no_reply"
        ):
            return False
        candidate = event.metadata.get("inbound_handling_candidate")
        if not isinstance(candidate, Mapping) or candidate != standard.get("reply_decision"):
            return False
        try:
            decision = ReplyDecision.model_validate(candidate)
        except ValueError:
            return False
        return not decision.should_reply and decision.reason == ReplyDecisionReason.SELF_MESSAGE

    def _workspace_timezone(self) -> tuple[str, ZoneInfo]:
        timezone_name: str | None = None
        if self._timezone_provider is not None:
            try:
                candidate = self._timezone_provider()
            except Exception:
                candidate = None
            if isinstance(candidate, str):
                timezone_name = candidate.strip() or None
        timezone_name = timezone_name or self.default_timezone
        try:
            return timezone_name, ZoneInfo(timezone_name)
        except (ZoneInfoNotFoundError, ValueError):
            return self.default_timezone, ZoneInfo(self.default_timezone)

    @staticmethod
    def _raw_source_time(value: Any) -> str | None:
        if value is None:
            return None
        if isinstance(value, datetime):
            return value.isoformat()
        if isinstance(value, str):
            return value
        return str(value)

    def _external_time_resolution(
        self, event: InboundEvent, standard: Mapping[str, Any]
    ) -> _ExternalTimeResolution:
        value = standard.get("timestamp")
        raw_source_time = self._raw_source_time(value)
        if value is None or (
            isinstance(value, str) and not value.strip()
        ):
            return _ExternalTimeResolution(
                value=event.occurred_at,
                raw_source_time=raw_source_time,
                resolution="event_occurred_at",
                assumed_timezone=None,
                sort_basis="external_time",
            )
        parsed: datetime | None = None
        if isinstance(value, datetime):
            parsed = value
        elif isinstance(value, str):
            candidate = value.strip()
            if candidate:
                if candidate[-1:] in {"Z", "z"}:
                    candidate = candidate[:-1] + "+00:00"
                try:
                    parsed = datetime.fromisoformat(candidate)
                except ValueError:
                    parsed = None

        if parsed is not None and parsed.tzinfo is not None:
            try:
                offset = parsed.utcoffset()
            except (OverflowError, ValueError):
                offset = None
            if offset is not None:
                return _ExternalTimeResolution(
                    value=parsed.astimezone(timezone.utc),
                    raw_source_time=raw_source_time,
                    resolution="explicit_offset",
                    assumed_timezone=None,
                    sort_basis="external_time",
                )

        if parsed is not None:
            timezone_name, zone = self._workspace_timezone()
            return _ExternalTimeResolution(
                value=parsed.replace(tzinfo=zone).astimezone(timezone.utc),
                raw_source_time=raw_source_time,
                resolution="inferred_workspace_timezone",
                assumed_timezone=timezone_name,
                sort_basis="external_time",
            )

        return _ExternalTimeResolution(
            value=event.received_at,
            raw_source_time=raw_source_time,
            resolution="degraded_received_at",
            assumed_timezone=None,
            sort_basis="received_at",
        )

    def _external_time(
        self, event: InboundEvent, standard: Mapping[str, Any]
    ) -> datetime:
        """Compatibility helper for callers that only need the normalized time."""

        return self._external_time_resolution(event, standard).value

    def _path(
        self, event: InboundEvent, standard: Mapping[str, Any]
    ) -> ChannelPath:
        source = _mapping(standard.get("source"))
        source_metadata = _mapping(source.get("metadata"))
        actor = _mapping(standard.get("actor"))
        actor_metadata = _mapping(actor.get("metadata"))
        target = _mapping(standard.get("target"))
        platform = (_text(source.get("platform")) or "").lower()
        connector_id = (
            _text(standard.get("connector_id"))
            or _text(event.source.module_id)
            or event.source.adapter
        )
        adapter = event.source.adapter.lower()
        target_id = (
            _text(target.get("target_id"))
            or _text(event.session.external_id)
            or event.session.session_id
        )
        target_kind = (_text(target.get("kind")) or event.session.scope.value).lower()

        if platform == "yichen_framework" and event.source.adapter == "yichen_framework":
            from ..framework_pdi import PDI_ROUTE_KEY, PDI_ROUTE_V2, native_event_route, digest

            pdi = native_event_route(event, standard) if PDI_ROUTE_KEY in event.metadata else None
            if PDI_ROUTE_KEY in event.metadata and pdi is None:
                raise ValueError("framework.pdi_scope_invalid")
            activity = f"{'group' if 'group' in target_kind else 'direct'}:{target_id}"
            if pdi is not None:
                namespace=(digest([pdi['host_source_ref'],pdi['delivery']['scope'],
                    pdi['delivery']['recipient_actor_ref'],pdi['delivery']['target_source_ref']])
                    if pdi['route_version']==PDI_ROUTE_V2 else pdi['host_device_id'])
                activity = f"{pdi['route_version']}:{namespace}:{activity}"
            return ChannelPath(
                ingress_domain=IngressDomain.EXTERNAL_CHANNEL,
                stable_endpoint=f"yichen_framework:{event.source.instance_id}",
                activity_scope=activity,
            )

        if platform == "native" or "native" in adapter or connector_id.startswith(
            "native."
        ):
            return ChannelPath(
                ingress_domain=IngressDomain.YICHEN_NATIVE,
                stable_endpoint="beichen-global",
                activity_scope=f"conversation:{target_id}",
            )

        if event.source.adapter == "napcat.qq.main":
            receiver_id = (
                _text(actor_metadata.get("self_id"))
                or _text(source_metadata.get("self_id"))
                or event.source.instance_id
            )
            scope_kind = "group" if "group" in target_kind else "direct"
            return ChannelPath(
                ingress_domain=IngressDomain.EXTERNAL_CHANNEL,
                stable_endpoint=f"qq:{receiver_id}",
                activity_scope=f"{scope_kind}:{target_id}",
            )

        if event.session.scope in {
            SessionScope.INTERNAL,
            SessionScope.SYSTEM,
            SessionScope.TASK,
        } or event.actor.kind in {ActorKind.SYSTEM, ActorKind.SERVICE}:
            scope_kind = "task" if event.session.scope == SessionScope.TASK else "activity"
            return ChannelPath(
                ingress_domain=IngressDomain.SYSTEM_INTERNAL,
                stable_endpoint=f"module:{connector_id}",
                activity_scope=f"{scope_kind}:{target_id}",
            )

        endpoint_name = platform if platform and platform not in {"qq", "onebot"} else connector_id.lower()
        instance_id = _text(source_metadata.get("instance_id")) or event.source.instance_id
        return ChannelPath(
            ingress_domain=IngressDomain.EXTERNAL_CHANNEL,
            stable_endpoint=f"{endpoint_name}:{instance_id}",
            activity_scope=f"{target_kind}:{target_id}",
        )

    @staticmethod
    def _actor(
        event: InboundEvent, standard: Mapping[str, Any]
    ) -> ChannelActor:
        actor = _mapping(standard.get("actor"))
        actor_metadata = _mapping(actor.get("metadata"))
        kind_value = (_text(actor.get("kind")) or event.actor.kind.value).lower()
        kind = {
            "user": InformationActorKind.HUMAN,
            "sensor": InformationActorKind.SENSOR,
            "system": InformationActorKind.SYSTEM_COMPONENT,
            "connector": InformationActorKind.SYSTEM_COMPONENT,
            "service": InformationActorKind.SERVICE,
            "bot": InformationActorKind.SERVICE,
        }.get(kind_value, InformationActorKind.UNKNOWN)
        role = _text(actor_metadata.get("channel_role")) or _text(
            actor_metadata.get("role")
        )
        return ChannelActor(
            kind=kind,
            channel_account_id=(
                _text(actor.get("external_id")) or event.actor.external_id
            ),
            display_name_snapshot=(
                _text(actor.get("display_name")) or event.actor.display_name
            ),
            channel_role=role,
        )

    @staticmethod
    def _target(
        event: InboundEvent, standard: Mapping[str, Any]
    ) -> InformationTarget:
        target = _mapping(standard.get("target"))
        raw_kind = _text(target.get("kind"))
        fallback_kind = {
            SessionScope.DIRECT: TargetKind.DIRECT_SESSION,
            SessionScope.GROUP: TargetKind.GROUP_SESSION,
            SessionScope.CHANNEL: TargetKind.CHANNEL,
            SessionScope.THREAD: TargetKind.THREAD,
            SessionScope.TASK: TargetKind.TASK,
            SessionScope.SYSTEM: TargetKind.SYSTEM,
            SessionScope.INTERNAL: TargetKind.INTERNAL,
        }[event.session.scope]
        try:
            kind = TargetKind(raw_kind) if raw_kind is not None else fallback_kind
        except ValueError:
            kind = fallback_kind
        return InformationTarget(
            kind=kind,
            target_id=(
                _text(target.get("target_id"))
                or _text(event.session.external_id)
                or event.session.session_id
            ),
            thread_id=(
                _text(target.get("thread_id")) or _text(event.session.thread_id)
            ),
        )

    @staticmethod
    def _audience(target: InformationTarget) -> InformationAudience:
        visibility = {
            TargetKind.DIRECT_SESSION: AudienceVisibility.DIRECT,
            TargetKind.GROUP_SESSION: AudienceVisibility.GROUP,
            TargetKind.CHANNEL: AudienceVisibility.CHANNEL,
            TargetKind.THREAD: AudienceVisibility.CHANNEL,
            TargetKind.ENVIRONMENT: AudienceVisibility.INTERNAL,
            TargetKind.SYSTEM: AudienceVisibility.INTERNAL,
            TargetKind.INTERNAL: AudienceVisibility.INTERNAL,
            TargetKind.TASK: AudienceVisibility.INTERNAL,
        }[target.kind]
        account_ids = (
            (target.target_id,) if target.kind == TargetKind.DIRECT_SESSION else ()
        )
        return InformationAudience(
            visibility=visibility,
            channel_account_ids=account_ids,
        )

    @staticmethod
    def _category(
        event: InboundEvent,
        standard: Mapping[str, Any],
    ) -> InformationCategory:
        if LegacyInboundEventAdapter._is_agent_task_feedback(event):
            return InformationCategory.WORKBENCH_CALLBACK
        if LegacyInboundEventAdapter._is_napcat_human_message(standard):
            return InformationCategory.HUMAN_MESSAGE
        from ..connectors.framework import FRAMEWORK_ADAPTER, FRAMEWORK_CONNECTOR_ID
        if (event.source.adapter == FRAMEWORK_ADAPTER
                and event.source.module_id == FRAMEWORK_CONNECTOR_ID
                and _mapping(standard.get("actor")).get("kind") == "bot"
                and event.actor.kind.value == "service"):
            return InformationCategory.SYSTEM_NOTIFICATION
        source_name = f"{event.source.adapter}:{event.source.module_id or ''}".lower()
        if event.event_type == EventType.SCHEDULED_TASK_TRIGGER:
            return InformationCategory.AUTOMATION_WAKEUP
        if event.event_type == EventType.INTERACTION_RESPONSE:
            return InformationCategory.INTERACTION_RESPONSE
        if "workbench" in source_name or "subagent" in source_name:
            return InformationCategory.WORKBENCH_CALLBACK
        if "repair" in source_name:
            return InformationCategory.REPAIR_EVENT
        if isinstance(event.payload, SystemEventPayload):
            if event.payload.event_name == "observation" or "camera" in source_name:
                return InformationCategory.SENSOR_OBSERVATION
            if "tool" in event.payload.event_name:
                return InformationCategory.TOOL_EVENT
            return InformationCategory.SYSTEM_NOTIFICATION
        return InformationCategory.HUMAN_MESSAGE

    @staticmethod
    def _is_agent_task_feedback(event: InboundEvent) -> bool:
        metadata = event.metadata
        return (
            event.event_type == EventType.MESSAGE
            and metadata.get("beichen_agent_task_feedback") is True
            and metadata.get("feedback_schema_version") == "1.0"
            and isinstance(event.payload, MessagePayload)
            and any(
                isinstance(part, StructuredContentPart)
                and part.content_type == "application/vnd.beichen.agent-task-feedback+json"
                for part in event.payload.content
            )
        )

    def _content(self, event: InboundEvent) -> tuple[OrderedInformationPart, ...]:
        source_parts: list[Any] = []
        if isinstance(event.payload, (MessagePayload, ScheduledTaskTriggerPayload)):
            source_parts.extend(event.payload.content)
        elif isinstance(event.payload, SystemEventPayload):
            source_parts.extend(event.payload.content)
            if not self._is_napcat_human_message(self._standard_snapshot(event)):
                safe_data = _safe_structured(event.payload.data)
                if safe_data or not source_parts:
                    source_parts.append(
                        StructuredContentPart(
                            content_type=f"legacy.system.{event.payload.event_name}",
                            data={
                                "event_name": event.payload.event_name,
                                "data": safe_data,
                            },
                        )
                    )
        elif isinstance(event.payload, InteractionResponsePayload):
            source_parts.extend(event.payload.content)
            # Input already carries the resolved option or free answer. The
            # channel's raw selector stays on the event, not in the dialogue.
            if event.payload.decision is not None and event.payload.reply_text is not None:
                source_parts.append(TextContentPart(text=event.payload.reply_text))
            if event.payload.decision is not None or not source_parts:
                source_parts.append(
                    StructuredContentPart(
                        content_type="legacy.interaction_response",
                        data={
                            "run_id": event.payload.run_id,
                            "interaction_id": event.payload.interaction_id,
                            "interaction_kind": event.payload.interaction_kind.value,
                            "decision": (
                                event.payload.decision.value
                                if event.payload.decision is not None
                                else None
                            ),
                            **({"decision_feedback": event.payload.decision_feedback}
                               if event.payload.decision_feedback is not None else {}),
                        },
                    )
                )
        return tuple(
            self._content_part(event, index, part)
            for index, part in enumerate(source_parts)
        )

    @staticmethod
    def _content_part(
        event: InboundEvent, index: int, part: Any
    ) -> OrderedInformationPart:
        part_id = f"{event.event_id}:part:{index}"
        if isinstance(part, TextContentPart):
            return TextInformationPart(part_id=part_id, text=part.text)
        if isinstance(part, AttachmentContentPart):
            attachment = part.attachment
            filename = _safe_filename(attachment.filename)
            descriptor = {
                "attachment_id": attachment.attachment_id,
                "filename": filename,
                "media_type": attachment.media_type.value,
                "mime_type": attachment.mime_type,
                "size_bytes": attachment.size_bytes,
            }
            return AttachmentInformationPart(
                part_id=part_id,
                media_type=attachment.media_type.value,
                durable_reference=next(
                    (locator.value for locator in attachment.locators
                     if attachment.media_type.value == "file"
                     and locator.kind.value == "local_path"),
                    f"legacy-attachment:{attachment.attachment_id}",
                ),
                evidence_sha256=canonical_json_hash(descriptor),
                filename=filename,
                mime_type=attachment.mime_type,
                size_bytes=attachment.size_bytes,
            )
        if isinstance(part, MentionContentPart):
            return MentionInformationPart(
                part_id=part_id,
                target_kind=part.target_kind.value,
                channel_account_id=part.external_id,
                display_name_snapshot=part.display_name,
            )
        if isinstance(part, ReferenceContentPart):
            return ReferenceInformationPart(
                part_id=part_id,
                reference_kind=part.reference_kind.value,
                reference_id=part.reference_id,
                excerpt=part.excerpt,
            )
        if isinstance(part, StructuredContentPart):
            return StructuredInformationPart(
                part_id=part_id,
                content_type=part.content_type,
                data=_safe_structured(part.data),
            )
        raise TypeError(f"unsupported legacy content part: {type(part).__name__}")

    @staticmethod
    def _relations(event: InboundEvent) -> tuple[InformationRelation, ...]:
        relations: list[InformationRelation] = []
        seen: set[tuple[RelationKind, str]] = set()

        def append(kind: RelationKind, reference_id: str | None) -> None:
            if not reference_id or (kind, reference_id) in seen:
                return
            seen.add((kind, reference_id))
            relations.append(InformationRelation(kind=kind, reference_id=reference_id))

        if event.reply_target is not None:
            append(
                RelationKind.REPLY,
                event.reply_target.reply_to_external_message_id,
            )
        payload_content = getattr(event.payload, "content", ())
        for part in payload_content:
            if isinstance(part, MentionContentPart):
                append(RelationKind.MENTION, part.external_id)
            elif isinstance(part, ReferenceContentPart):
                append(RelationKind.QUOTE, part.reference_id)
        if isinstance(event.payload, InteractionResponsePayload):
            append(RelationKind.WAIT, event.payload.interaction_id)
        if isinstance(event.payload, ScheduledTaskTriggerPayload):
            append(RelationKind.CAUSED_BY, event.payload.schedule_id)
        return tuple(relations)

    def _source_proof(
        self, event: InboundEvent, standard: Mapping[str, Any]
    ) -> SourceProof:
        source = _mapping(standard.get("source"))
        source_metadata = _mapping(source.get("metadata"))
        connector_id = (
            _text(standard.get("connector_id"))
            or _text(event.source.module_id)
            or event.source.adapter
        )
        protocol = (
            _text(source_metadata.get("protocol_family"))
            or _text(source.get("channel"))
            or _text(source.get("platform"))
            or event.source.adapter
        )
        return SourceProof(
            connector_id=connector_id,
            adapter=event.source.adapter,
            protocol=protocol,
            external_message_id=(
                _text(source.get("external_event_id"))
                or _text(event.source.external_event_id)
            ),
            normalization_version=self.normalization_version,
        )


class LegacyHubResponseAdapter:
    normalization_version = "legacy-hub-response-v1"

    def adapt(
        self,
        response: HubResponse,
        *,
        source_information: "FinalStandardInformation",
        output_modality: OutputDeliveryModality | None = None,
    ) -> ChannelNormalizedInformation:
        from ..framework_channel import legacy_framework_status_is_display_only

        status_is_display_only = legacy_framework_status_is_display_only(response)
        extensions = formal_audit_extensions(source_information)
        formal_terminals = tuple(item for item in response.items if isinstance(item, ResponseFormalTaskTerminalItem))
        if formal_terminals and (
            not extensions
            or source_information.source_proof.adapter != "xingshi_formal"
            or response.reply_target.adapter != "xingshi_formal"
            or response.reply_target.instance_id != "formal-analysis-v1"
            or response.reply_target.address.get("job_id") != extensions[0].value["job_id"]
            or response.kind != HubResponseKind.FINAL
            or source_information.runtime.run_id != response.run_id
            or len(formal_terminals) != 1
            or formal_terminals[0].beichen_run_id != response.run_id
        ):
            raise ValueError("formal terminal audit requires the matching internal formal source")
        if output_modality in {
            OutputDeliveryModality.VOICE,
            OutputDeliveryModality.TEXT_AND_VOICE,
        }:
            output_modalities = (
                ("voice",)
                if output_modality == OutputDeliveryModality.VOICE
                else ("text", "voice")
            )
            value = InteractionModalityExtensionValue(
                note=(
                    "语音输出"
                    if output_modality == OutputDeliveryModality.VOICE
                    else "语音、文字同时回复"
                ),
                output_modalities=output_modalities,
            )
            extensions += (
                InformationExtension(
                    namespace=INTERACTION_MODALITY_EXTENSION_NAMESPACE,
                    type_name=INTERACTION_MODALITY_EXTENSION_TYPE_NAME,
                    version=INTERACTION_MODALITY_EXTENSION_VERSION,
                    visibility=ExtensionVisibility.FACT_ONLY,
                    value=value.model_dump(mode="json"),
                ),
            )
        return ChannelNormalizedInformation(
            information_id=str(response.response_id),
            idempotency_key=f"response:{response.response_id}",
            category=InformationCategory.SYSTEM_NOTIFICATION if formal_terminals else InformationCategory.BEICHEN_EXPRESSION,
            direction=InformationDirection.OUTBOUND,
            external_time=None,
            queued_at=response.created_at,
            path=source_information.path,
            actor=ChannelActor(
                kind=InformationActorKind.BEICHEN,
                channel_account_id="beichen:self",
                display_name_snapshot="我",
                channel_role="self",
            ),
            target=source_information.target,
            audience=source_information.audience,
            content=tuple(
                self._content_part(response, index, item, formal_audit=bool(formal_terminals))
                for index, item in enumerate(response.items)
                if not (status_is_display_only and isinstance(item, ResponseStatusItem))
            ),
            relations=(
                InformationRelation(
                    kind=RelationKind.REPLY,
                    reference_id=source_information.information_id,
                    reference_revision=source_information.final_hash,
                ),
            ),
            source_proof=SourceProof(
                connector_id=response.reply_target.adapter,
                adapter=response.reply_target.adapter,
                protocol=response.reply_target.adapter,
                external_message_id=str(response.response_id),
                normalization_version=self.normalization_version,
            ),
            raw_evidence=RawEvidence(
                status=RawEvidenceStatus.LEGACY_EPHEMERAL,
                sha256=canonical_json_hash(response.model_dump(mode="json")),
            ),
            completeness=InformationCompleteness(status=CompletenessStatus.COMPLETE),
            extensions=extensions,
        )

    @staticmethod
    def _content_part(
        response: HubResponse,
        index: int,
        item: Any,
        *,
        formal_audit: bool = False,
    ) -> OrderedInformationPart:
        part_id = f"{response.response_id}:part:{index}"
        if isinstance(item, ResponseFormalTaskTerminalItem):
            if not formal_audit:
                raise ValueError("formal terminal item is not a public response")
            return StructuredInformationPart(
                part_id=part_id,
                content_type="beichen.xingshi.formal_task_terminal.v1",
                data={"beichen_run_id": item.beichen_run_id,
                      "formal_run_id": item.formal_run_id,
                      "formal_step_id": item.formal_step_id,
                      "proposal_sha256": item.proposal_sha256,
                      "finish_sealed": True, "business_committed": False},
            )
        if isinstance(item, (ResponseTextItem, ResponseStatusItem)):
            return TextInformationPart(part_id=part_id, text=item.text)
        if isinstance(item, ResponseAttachmentItem):
            attachment = item.attachment
            meme = attachment.metadata.get("meme")
            if attachment.media_type.value == "image" and isinstance(meme, dict):
                meme_id, category, tags = meme.get("id"), meme.get("category"), meme.get("tags")
                values = [meme_id, category, *(tags if isinstance(tags, list) else [])]
                if (
                    isinstance(tags, list)
                    and len(tags) <= 64
                    and all(
                        isinstance(value, str)
                        and 0 < len(value) <= 256
                        and not any(ord(character) < 32 or ord(character) == 127 for character in value)
                        for value in values
                    )
                ):
                    return TextInformationPart(
                        part_id=part_id,
                        text=(
                            f"发送了表情包（分类：{category}；"
                            f"标签：{'、'.join(tags) if tags else '无'}；编号：{meme_id}）"
                        ),
                    )
            descriptor = attachment.model_dump(mode="json")
            return AttachmentInformationPart(
                part_id=part_id,
                media_type=attachment.media_type.value,
                durable_reference=next(
                    (locator.value for locator in attachment.locators
                     if attachment.media_type.value == "file"
                     and locator.kind.value == "local_path"),
                    f"legacy-attachment:{attachment.attachment_id}",
                ),
                evidence_sha256=canonical_json_hash(descriptor),
                filename=_safe_filename(attachment.filename),
                mime_type=attachment.mime_type,
                size_bytes=attachment.size_bytes,
            )
        if isinstance(item, ResponseInputRequestItem):
            return StructuredInformationPart(
                part_id=part_id,
                content_type="beichen.interaction.input_request",
                data={
                    "interaction_id": item.interaction_id,
                    "prompt": item.prompt,
                    "expected_format": _safe_structured(item.expected_format),
                    "options": item.options,
                    "expires_at": (
                        item.expires_at.isoformat() if item.expires_at else None
                    ),
                },
            )
        if isinstance(item, ResponseConfirmationRequestItem):
            return StructuredInformationPart(
                part_id=part_id,
                content_type="beichen.interaction.confirmation_request",
                data={
                    "interaction_id": item.interaction_id,
                    "prompt": item.prompt,
                    "subject": item.subject,
                    "expires_at": (
                        item.expires_at.isoformat() if item.expires_at else None
                    ),
                },
            )
        if isinstance(item, ResponseErrorItem):
            return StructuredInformationPart(
                part_id=part_id,
                content_type="beichen.response.error",
                data={
                    "code": item.code,
                    "message": item.message,
                    "retryable": item.retryable,
                },
            )
        raise TypeError(f"unsupported response item: {type(item).__name__}")
