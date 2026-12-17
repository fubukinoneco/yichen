from __future__ import annotations

import hashlib
import json
import threading
from collections.abc import Callable, Iterable, Mapping
from typing import Any

from .capture_evidence import VISION_OBSERVER_SCOPE_KEY
from .contracts import (
    ActorKind,
    ActorReference,
    EventType,
    InboundEvent,
    OutboundIntent,
    OutboundIntentStatus,
    OutboundRouteAvailability,
    OutboundRouteProjection,
    OutboundSendRequest,
    OutboundSegmentReceipt,
    OutboundSegmentStatus,
    SessionContext,
    SessionScope,
    SourceContext,
    SystemEventPayload,
    TextContentPart,
)
from .errors import HubRuntimeError
from .outbound_event_policy import (
    OUTBOUND_TERMINAL_ACTOR,
    OUTBOUND_TERMINAL_EVENT_NAME,
    OUTBOUND_TERMINAL_SOURCE_MODULE,
)
from .state_store.outbound import (
    OUTBOUND_ROUTE_CHANGED,
    OUTBOUND_ROUTE_UNAVAILABLE,
    SQLiteOutboundIntentRepository,
)


OUTBOUND_DELIVERY_FAILED = "beichen.outbound.delivery_failed"
OUTBOUND_PUBLICATION_UNCERTAIN = "beichen.outbound.publication_uncertain"
OUTBOUND_ROUTE_QUERY_MAX_LENGTH = 128


class DesktopOutboundPrePublicationError(RuntimeError):
    """The durable desktop message was not created, so nothing was delivered."""


class OutboundRouteRegistry:
    """Revisioned, principal-scoped logical routes with hidden physical targets."""

    def __init__(self) -> None:
        self._routes: dict[str, OutboundRouteProjection] = {}
        self._lock = threading.RLock()

    def replace(
        self,
        *,
        owner_id: str,
        principal_id: str,
        routes: Iterable[OutboundRouteProjection],
    ) -> tuple[OutboundRouteProjection, ...]:
        incoming = tuple(routes)
        if any(
            route.owner_id != owner_id or route.principal_id != principal_id
            for route in incoming
        ):
            raise ValueError("outbound route scope does not match replacement scope")
        with self._lock:
            retained = {
                route_id: route
                for route_id, route in self._routes.items()
                if route.owner_id != owner_id or route.principal_id != principal_id
            }
            for route in incoming:
                retained[route.route_id] = route
            self._routes = retained
        return incoming

    def upsert(self, routes: Iterable[OutboundRouteProjection]) -> None:
        incoming = tuple(routes)
        with self._lock:
            updated = dict(self._routes)
            for route in incoming:
                updated[route.route_id] = route
            self._routes = updated

    def list_public(
        self,
        owner_id: str,
        principal_id: str,
        *,
        query: str | None = None,
    ) -> tuple[dict[str, Any], ...]:
        normalized_query = _normalize_route_query(query)
        with self._lock:
            routes = sorted(
                (
                    route
                    for route in self._routes.values()
                    if route.owner_id == owner_id
                    and route.principal_id == principal_id
                    and route.enabled
                    and _route_matches_query(route, normalized_query)
                ),
                key=lambda route: (route.display_label, route.route_id),
            )
        return tuple(route.public_projection() for route in routes)

    def resolve(
        self,
        owner_id: str,
        principal_id: str,
        route_id: str,
    ) -> OutboundRouteProjection:
        with self._lock:
            route = self._routes.get(route_id)
        if (
            route is None
            or route.owner_id != owner_id
            or route.principal_id != principal_id
        ):
            raise HubRuntimeError(
                OUTBOUND_ROUTE_CHANGED,
                "The outbound route is unavailable for this principal.",
            )
        if not route.enabled or route.availability == OutboundRouteAvailability.UNAVAILABLE:
            raise HubRuntimeError(
                OUTBOUND_ROUTE_UNAVAILABLE,
                "The selected outbound route is currently offline.",
                retryable=True,
                details={"route_id": route.route_id},
            )
        return route


class OutboundRecoveryEventSource:
    component_name = "outbound_recovery_event_source"

    def __init__(
        self,
        recovered_intents: Callable[[], Iterable[OutboundIntent]],
        controller: "OutboundMessagingController",
    ) -> None:
        self._recovered_intents = recovered_intents
        self._controller = controller
        self._submitted = 0

    def start(self, *, submit_event, get_run) -> None:
        del get_run
        self._controller.bind_terminal_event_sink(submit_event)
        recovered = tuple(self._recovered_intents())
        for intent in recovered:
            if self._controller.notify_recovered_failure(intent):
                self._submitted += 1

    def stop(self) -> None:
        return None

    def health(self) -> dict[str, Any]:
        return {"status": "ready", "submitted": self._submitted}


class OutboundMessagingController:
    def __init__(
        self,
        repository: SQLiteOutboundIntentRepository,
        routes: OutboundRouteRegistry,
        *,
        terminal_event_sink: Callable[[InboundEvent], Any] | None = None,
        desktop_sender: Callable[[str, OutboundIntent], Mapping[str, Any]] | None = None,
    ) -> None:
        self._repository = repository
        self._routes = routes
        self._terminal_event_sink = terminal_event_sink
        self._desktop_sender = desktop_sender
        self._live_created = None
        self._live_settled = None

    def bind_live_projection(self, created, settled) -> None:
        self._live_created, self._live_settled = created, settled

    def _observe_live(self, observer, intent) -> None:
        if observer is not None and intent.physical_target.get(VISION_OBSERVER_SCOPE_KEY) is not True:
            try:
                observer(intent)
            except Exception:
                pass

    def bind_terminal_event_sink(
        self,
        terminal_event_sink: Callable[[InboundEvent], Any],
    ) -> None:
        self._terminal_event_sink = terminal_event_sink

    def list_routes(
        self,
        owner_id: str,
        principal_id: str,
        *,
        query: str | None = None,
    ) -> tuple[dict[str, Any], ...]:
        return self._routes.list_public(owner_id, principal_id, query=query)

    def project_routes(
        self,
        *,
        owner_id: str,
        principal_id: str,
        session_id: str,
        desktop_session_id: str | None = None,
        workspace_id: str | None,
        qq_targets: Iterable[Any] = (),
        qq_connector_instance: str = "napcat-main",
        qq_available: bool = True,
        additional_routes: Iterable[OutboundRouteProjection] = (),
        query: str | None = None,
    ) -> tuple[dict[str, Any], ...]:
        routes = []
        if self._desktop_sender is not None and workspace_id:
            routes.append(
                _desktop_route(owner_id=owner_id, principal_id=principal_id, session_id=desktop_session_id or session_id,
                               workspace_id=workspace_id, origin_session_id=session_id)
            )
        for target in qq_targets:
            if not getattr(target, "enabled", False):
                continue
            target_kind = str(getattr(target, "target_kind", ""))
            target_id = str(getattr(target, "target_id", ""))
            if target_kind not in {"private", "group"} or not target_id:
                continue
            routes.append(
                stable_outbound_route(
                    owner_id=owner_id,
                    principal_id=principal_id,
                    connector_id="napcat.qq.main",
                    connector_instance=qq_connector_instance,
                    display_label=str(getattr(target, "label", "QQ 主动目标")),
                    channel_kind=f"qq_{target_kind}",
                    physical_target={
                        "scope": "group" if target_kind == "group" else "direct",
                        "group_id" if target_kind == "group" else "user_id": target_id,
                        "origin_session_id": session_id,
                        **({"workspace_id": workspace_id} if workspace_id else {}),
                    },
                    route_revision=int(getattr(target, "revision", 1)),
                    availability=(
                        OutboundRouteAvailability.AVAILABLE
                        if qq_available
                        else OutboundRouteAvailability.UNAVAILABLE
                    ),
                )
            )
        routes.extend(additional_routes)
        self._routes.replace(
            owner_id=owner_id,
            principal_id=principal_id,
            routes=routes,
        )
        return self.list_routes(owner_id, principal_id, query=query)

    def project_vision_observer_routes(
        self, *, owner_id: str, principal_id: str, session_id: str, workspace_id: str, query: str | None = None,
    ) -> tuple[dict[str, Any], ...]:
        if self._desktop_sender is None:
            return ()
        route = _desktop_route(owner_id=owner_id, principal_id=principal_id, session_id=session_id,
                               workspace_id=workspace_id, origin_session_id=session_id, vision_observer=True)
        return (route.public_projection(),) if _route_matches_query(route, _normalize_route_query(query)) else ()

    def request_send(
        self,
        *,
        owner_id: str,
        principal_id: str,
        request: OutboundSendRequest,
        origin_run_id: str | None = None,
    ) -> OutboundIntent:
        route = self._routes.resolve(owner_id, principal_id, request.route_id)
        return self._request_send(route, request, origin_run_id=origin_run_id)

    def request_vision_observer_send(
        self, *, owner_id: str, principal_id: str, session_id: str, workspace_id: str,
        request: OutboundSendRequest, origin_run_id: str,
    ) -> OutboundIntent:
        # Never consult or replace the ordinary, concurrently shared outbound routes.
        route = _desktop_route(owner_id=owner_id, principal_id=principal_id, session_id=session_id,
                               workspace_id=workspace_id, origin_session_id=session_id, vision_observer=True)
        if self._desktop_sender is None or request.route_id != route.route_id:
            raise HubRuntimeError(OUTBOUND_ROUTE_CHANGED, "The local vision observer alert route is unavailable.")
        # A second model-issued key must not repeat a possibly published alert from this observation.
        request = request.model_copy(update={"idempotency_key": f"vision-observer:{origin_run_id}"})
        return self._request_send(route, request, origin_run_id=origin_run_id)

    def _request_send(self, route: OutboundRouteProjection, request: OutboundSendRequest, *,
                      origin_run_id: str | None) -> OutboundIntent:
        prepared = self._repository.prepare(
            route=route,
            request=request,
            owner_id=route.owner_id,
            principal_id=route.principal_id,
            origin_run_id=origin_run_id,
        )
        if prepared.status != OutboundIntentStatus.PREPARED:
            return prepared
        queued = self._repository.transition(
            prepared,
            expected_status=OutboundIntentStatus.PREPARED,
            next_status=OutboundIntentStatus.QUEUED,
        )
        self._observe_live(self._live_created, queued)
        return queued

    def deliver_desktop(self, intent: OutboundIntent, *, run_id: str) -> OutboundIntent:
        if intent.connector_id != "native.interaction.main":
            return intent
        if intent.status != OutboundIntentStatus.QUEUED:
            return intent
        if self._desktop_sender is None:
            raise HubRuntimeError(
                OUTBOUND_ROUTE_CHANGED,
                "The Desktop outbound route is unavailable.",
            )
        consumer_id = f"desktop:{run_id}"
        try:
            leased = self._repository.claim_intent(
                intent.intent_id,
                consumer_id=consumer_id,
            )
        except HubRuntimeError:
            current = self._repository.inspect(intent.intent_id)
            if current is not None and current.status != OutboundIntentStatus.QUEUED:
                return current
            raise
        sending = self.begin_sending(
            leased.intent_id,
            consumer_id=consumer_id,
            lease_id=leased.lease_id or "",
        )
        if sending.status != OutboundIntentStatus.SENDING:
            return sending
        try:
            result = dict(self._desktop_sender(run_id, sending))
            delivery_id = result.get("delivery_id")
            if set(result) != {"accepted", "delivery_id"}:
                raise ValueError("desktop outbound receipt has unknown fields")
            if result.get("accepted") is not True:
                raise ValueError("desktop outbound receipt was not affirmative")
            if not isinstance(delivery_id, str) or not 1 <= len(delivery_id) <= 512:
                raise ValueError("desktop outbound receipt omitted its delivery ID")
        except DesktopOutboundPrePublicationError:
            return self.settle_sending(
                sending.intent_id,
                status=OutboundIntentStatus.FAILED,
                error_code="desktop_history_write_failed",
                segments=(
                    OutboundSegmentReceipt(
                        ordinal=0,
                        status=OutboundSegmentStatus.FAILED,
                        crossed_send_boundary=False,
                        error_code="desktop_history_write_failed",
                    ),
                ),
            )
        except Exception:
            return self.settle_sending(
                sending.intent_id,
                status=OutboundIntentStatus.PUBLICATION_UNCERTAIN,
                error_code="desktop_publication_uncertain",
                segments=(
                    OutboundSegmentReceipt(
                        ordinal=0,
                        status=OutboundSegmentStatus.PUBLICATION_UNCERTAIN,
                        crossed_send_boundary=True,
                        error_code="desktop_publication_uncertain",
                    ),
                ),
            )
        return self.settle_sending(
            sending.intent_id,
            status=OutboundIntentStatus.ACKED,
            segments=(
                OutboundSegmentReceipt(
                    ordinal=0,
                    status=OutboundSegmentStatus.ACKED,
                    crossed_send_boundary=True,
                    platform_receipt_id=delivery_id,
                ),
            ),
        )

    def claim(
        self,
        *,
        connector_id: str,
        connector_instance: str,
        consumer_id: str,
        limit: int = 1,
        lease_seconds: float = 30.0,
        admission_timeout_seconds: float | None = None,
    ) -> tuple[OutboundIntent, ...]:
        return self._repository.claim(
            connector_id=connector_id,
            connector_instance=connector_instance,
            consumer_id=consumer_id,
            limit=limit,
            lease_seconds=lease_seconds,
            **({"admission_timeout_seconds": admission_timeout_seconds} if admission_timeout_seconds is not None else {}),
        )

    def settle_leased(
        self,
        intent_id: str,
        *,
        consumer_id: str,
        lease_id: str,
        status: OutboundIntentStatus,
        error_code: str | None = None,
        partial_delivery: bool = False,
        segments: tuple[OutboundSegmentReceipt, ...] = (),
    ) -> OutboundIntent:
        settled = self._repository.settle_leased(
            intent_id,
            consumer_id=consumer_id,
            lease_id=lease_id,
            status=status,
            error_code=error_code,
            partial_delivery=partial_delivery,
            segments=segments,
        )
        if status in {
            OutboundIntentStatus.FAILED,
            OutboundIntentStatus.PUBLICATION_UNCERTAIN,
        }:
            self._notify_failure(settled)
        return settled

    def fail_before_sending(
        self,
        intent_id: str,
        *,
        consumer_id: str,
        lease_id: str,
        error_code: str,
        segments: tuple[OutboundSegmentReceipt, ...] = (),
    ) -> OutboundIntent:
        settled = self._repository.fail_before_sending(
            intent_id,
            consumer_id=consumer_id,
            lease_id=lease_id,
            error_code=error_code,
            segments=segments,
        )
        self._notify_failure(settled)
        return settled

    def begin_sending(
        self,
        intent_id: str,
        *,
        consumer_id: str,
        lease_id: str,
    ) -> OutboundIntent:
        return self._repository.begin_sending_leased(
            intent_id,
            consumer_id=consumer_id,
            lease_id=lease_id,
        )

    def settle_sending(
        self,
        intent_id: str,
        *,
        status: OutboundIntentStatus,
        error_code: str | None = None,
        partial_delivery: bool = False,
        segments: tuple[OutboundSegmentReceipt, ...] = (),
    ) -> OutboundIntent:
        settled = self._repository.settle_sending(
            intent_id,
            status=status,
            error_code=error_code,
            partial_delivery=partial_delivery,
            segments=segments,
        )
        self._observe_live(self._live_settled, settled)
        if status in {
            OutboundIntentStatus.FAILED,
            OutboundIntentStatus.PUBLICATION_UNCERTAIN,
        }:
            self._notify_failure(settled)
        return settled

    def mark_terminal(
        self,
        intent: OutboundIntent,
        *,
        expected_status: OutboundIntentStatus,
        status: OutboundIntentStatus,
        error_code: str | None = None,
        partial_delivery: bool = False,
        segments: tuple[OutboundSegmentReceipt, ...] = (),
    ) -> OutboundIntent:
        if not status.terminal:
            raise ValueError("outbound terminal transition requires terminal status")
        settled = self._repository.transition(
            intent,
            expected_status=expected_status,
            next_status=status,
            error_code=error_code,
            partial_delivery=partial_delivery,
            segments=segments,
        )
        if status in {
            OutboundIntentStatus.FAILED,
            OutboundIntentStatus.PUBLICATION_UNCERTAIN,
        }:
            self._notify_failure(settled)
        return settled

    def _notify_failure(self, intent: OutboundIntent) -> bool:
        if intent.terminal_revision is None:
            return False
        if intent.physical_target.get(VISION_OBSERVER_SCOPE_KEY) is True:
            # A poll may not spawn a new unscoped Run to retry on another route.
            try:
                self._repository.mark_terminal_event_submitted(intent.intent_id, terminal_revision=intent.terminal_revision)
            except Exception:
                pass  # Startup repeats only this bookkeeping, never a notification.
            return False
        if self._terminal_event_sink is None:
            return False
        try:
            current = self._repository.inspect(intent.intent_id)
        except Exception:
            return False
        if (
            current is None
            or current.terminal_revision != intent.terminal_revision
            or not current.terminal_event_pending
        ):
            return False
        intent = current
        uncertain = intent.status == OutboundIntentStatus.PUBLICATION_UNCERTAIN
        origin_session_id = intent.physical_target.get("origin_session_id")
        if not isinstance(origin_session_id, str) or not origin_session_id.strip():
            origin_session_id = f"outbound:{intent.owner_id}"
        workspace_id = intent.physical_target.get("workspace_id")
        if not isinstance(workspace_id, str) or not workspace_id.strip():
            workspace_id = None
        terminal_marker = {
            "owner_id": intent.owner_id,
            "principal_id": intent.principal_id,
            "origin_session_id": origin_session_id,
            "workspace_id": workspace_id,
            "intent_id": intent.intent_id,
            "terminal_revision": intent.terminal_revision,
        }
        event = InboundEvent(
            deduplication_key=(
                f"outbound:{intent.intent_id}:{intent.terminal_revision}"
            ),
            event_type=EventType.SYSTEM_EVENT,
            occurred_at=intent.updated_at,
            source=SourceContext(
                adapter="beichen_internal",
                instance_id="outbound_messaging",
                module_id=OUTBOUND_TERMINAL_SOURCE_MODULE,
            ),
            actor=ActorReference(
                kind=ActorKind.SERVICE,
                external_id=OUTBOUND_TERMINAL_ACTOR,
                display_name="主动消息控制器",
            ),
            session=SessionContext(
                session_id=origin_session_id,
                scope=SessionScope.INTERNAL,
            ),
            reply_target=None,
            payload=SystemEventPayload(
                event_name=OUTBOUND_TERMINAL_EVENT_NAME,
                content=[
                    TextContentPart(
                        text=(
                            f"主动消息未能确认送达至 {intent.route_label}。"
                            + ("消息可能已送达，禁止自动重发。" if uncertain else "")
                            + "这是终态回报，不是新的用户消息。由北辰自行决定保持静默、"
                            "记为待办，或由北辰自行评估是否改发其它渠道；可能已送达时不要盲目重发，"
                            "应评估重复风险。若决定改发，可重新列出当前可用路由并显式选择 route_id；"
                            "不得把旧 route 直接当作当前接口。"
                        )
                    )
                ],
                data={
                    "intent_id": intent.intent_id,
                    "terminal_revision": intent.terminal_revision,
                    "status": intent.status.value,
                    "owner_id": intent.owner_id,
                    "principal_id": intent.principal_id,
                    "route_label": intent.route_label,
                    "error_code": intent.error_code,
                    "message_summary": intent.message_summary,
                    "possibly_delivered": uncertain,
                    "partial_delivery": intent.partial_delivery,
                },
            ),
            metadata={
                "trusted_internal_event": True,
                "outbound_terminal": terminal_marker,
            },
        )
        try:
            submission = self._terminal_event_sink(event)
        except Exception:
            return False
        if getattr(submission, "accepted", True) is False:
            return False
        try:
            self._repository.mark_terminal_event_submitted(
                intent.intent_id,
                terminal_revision=intent.terminal_revision,
            )
        except Exception:
            try:
                current = self._repository.inspect(intent.intent_id)
            except Exception:
                return False
            return bool(
                current is not None
                and current.terminal_revision == intent.terminal_revision
                and not current.terminal_event_pending
            )
        return True

    def notify_recovered_failure(self, intent: OutboundIntent) -> bool:
        if intent.status not in {
            OutboundIntentStatus.FAILED,
            OutboundIntentStatus.PUBLICATION_UNCERTAIN,
        }:
            raise ValueError("recovered outbound notification requires failed status")
        return self._notify_failure(intent)


def _normalize_route_query(query: str | None) -> str | None:
    if query is None:
        return None
    if not isinstance(query, str):
        raise TypeError("outbound route query must be text")
    normalized = query.strip()
    if len(normalized) > OUTBOUND_ROUTE_QUERY_MAX_LENGTH:
        raise ValueError(
            "outbound route query exceeds "
            f"{OUTBOUND_ROUTE_QUERY_MAX_LENGTH} characters"
        )
    return normalized or None


def _route_matches_query(
    route: OutboundRouteProjection,
    query: str | None,
) -> bool:
    if query is None:
        return True
    # Search the target record, not ownership, revisions or transport metadata.
    searchable_values = (
        route.route_id,
        route.display_label,
        route.channel_kind,
        route.availability.value,
        *route.supported_content,
    )
    if route.connector_id == "napcat.qq.main":
        target_key = "group_id" if route.channel_kind == "qq_group" else "user_id"
        target_id = route.physical_target.get(target_key)
        if isinstance(target_id, str):
            searchable_values += (target_id,)
    normalized_query = query.casefold()
    return any(normalized_query in value.casefold() for value in searchable_values)


def _desktop_route(*, owner_id: str, principal_id: str, session_id: str, workspace_id: str,
                   origin_session_id: str, vision_observer: bool = False) -> OutboundRouteProjection:
    return stable_outbound_route(
        owner_id=owner_id,
        principal_id=principal_id,
        connector_id="native.interaction.main",
        connector_instance="native-default",
        display_label="当前易辰桌面",
        channel_kind="desktop_conversation",
        physical_target={
            "session_id": session_id,
            "workspace_id": workspace_id,
            "origin_session_id": origin_session_id,
            **({VISION_OBSERVER_SCOPE_KEY: True} if vision_observer else {}),
        },
        route_revision=1,
    )


def stable_outbound_route(
    *,
    owner_id: str,
    principal_id: str,
    connector_id: str,
    connector_instance: str,
    display_label: str,
    channel_kind: str,
    physical_target: dict[str, Any],
    route_revision: int,
    availability: OutboundRouteAvailability = OutboundRouteAvailability.AVAILABLE,
) -> OutboundRouteProjection:
    canonical = json.dumps(
        {
            "owner_id": owner_id,
            "principal_id": principal_id,
            "connector_id": connector_id,
            "connector_instance": connector_instance,
            "physical_target": physical_target,
        },
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8")
    digest = hashlib.sha256(canonical).hexdigest()
    return OutboundRouteProjection(
        route_id=f"route_{digest[:32]}",
        owner_id=owner_id,
        principal_id=principal_id,
        connector_id=connector_id,
        connector_instance=connector_instance,
        display_label=display_label,
        channel_kind=channel_kind,
        availability=availability,
        route_revision=route_revision,
        route_fingerprint=digest,
        physical_target=physical_target,
    )
