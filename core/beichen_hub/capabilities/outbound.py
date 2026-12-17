from __future__ import annotations

from typing import Any

from ..capture_evidence import trusted_desktop_capture_scope
from ..contracts import (
    CapabilityDefinition,
    CapabilityFailurePolicy,
    CapabilitySideEffect,
    OutboundIntentStatus,
    OutboundSendRequest,
)
from ..errors import HubRuntimeError
from ..outbound import (
    OUTBOUND_DELIVERY_FAILED,
    OUTBOUND_PUBLICATION_UNCERTAIN,
    OUTBOUND_ROUTE_CHANGED,
    OUTBOUND_ROUTE_QUERY_MAX_LENGTH,
    OutboundMessagingController,
)
from ..outbound_event_policy import trusted_outbound_terminal_identity
from ..vision_observer import is_vision_observer_context, vision_observer_context_scope
from .packages import BEICHEN_PACKAGE_ID
from .provider import CapabilityRegistration, ToolExecutionContext


_TRUSTED_HOST_SCOPE_METADATA = "beichen_trusted_host_scope"


def _model_send_request_schema() -> dict[str, Any]:
    schema = OutboundSendRequest.model_json_schema()
    properties = dict(schema["properties"])
    properties.pop("expected_route_revision")
    required = [
        field for field in schema.get("required", [])
        if field != "expected_route_revision"
    ]
    return {**schema, "properties": properties, "required": required}


def _model_route_projection(route: dict[str, Any]) -> dict[str, Any]:
    return {key: value for key, value in route.items() if key != "route_revision"}


class _ListOutboundRoutesHandler:
    def __init__(
        self,
        controller: OutboundMessagingController,
        qq_targets,
        qq_available,
        additional_routes,
    ) -> None:
        self._controller = controller
        self._qq_targets = qq_targets
        self._qq_available = qq_available
        self._additional_routes = additional_routes

    def execute(self, arguments: dict[str, Any], context: ToolExecutionContext) -> Any:
        observer_scope = _vision_observer_route_scope(context)
        if observer_scope is not None:
            return {"routes": [_model_route_projection(route) for route in self._controller.project_vision_observer_routes(
                **observer_scope, query=arguments.get("query"),
            )]}
        owner_id, principal_id = _scope(context)
        desktop_session_id = _desktop_session_id(context)
        route_scope = {
            "owner_id": owner_id,
            "principal_id": principal_id,
            "session_id": context.session.session_id,
            "workspace_id": _workspace_id(context),
            "qq_targets": self._qq_targets(),
            "qq_available": self._qq_available(),
            "query": arguments.get("query"),
            "additional_routes": self._additional_routes(context, owner_id, principal_id),
        }
        if desktop_session_id is not None:
            route_scope["desktop_session_id"] = desktop_session_id
        return {
            "routes": [
                _model_route_projection(route)
                for route in self._controller.project_routes(**route_scope)
            ]
        }


class _SendOutboundTextHandler:
    def __init__(
        self,
        controller: OutboundMessagingController,
        qq_targets,
        qq_available,
        additional_routes,
    ) -> None:
        self._controller = controller
        self._qq_targets = qq_targets
        self._qq_available = qq_available
        self._additional_routes = additional_routes

    def execute(self, arguments: dict[str, Any], context: ToolExecutionContext) -> Any:
        observer_scope = _vision_observer_route_scope(context)
        if observer_scope is not None:
            routes = self._controller.project_vision_observer_routes(**observer_scope)
            send = self._controller.request_vision_observer_send
            send_scope = observer_scope
        else:
            owner_id, principal_id = _scope(context)
            desktop_session_id = _desktop_session_id(context)
            send_scope = {"owner_id": owner_id, "principal_id": principal_id}
            route_scope = {
                **send_scope,
                "session_id": context.session.session_id,
                "workspace_id": _workspace_id(context),
                "qq_targets": self._qq_targets(),
                "qq_available": self._qq_available(),
                "additional_routes": self._additional_routes(context, owner_id, principal_id),
            }
            if desktop_session_id is not None:
                route_scope["desktop_session_id"] = desktop_session_id
            routes = self._controller.project_routes(**route_scope)
            send = self._controller.request_send
        route_id = str(arguments["route_id"])
        route = next(
            (item for item in routes if item.get("route_id") == route_id),
            None,
        )
        if route is None:
            raise HubRuntimeError(
                OUTBOUND_ROUTE_CHANGED,
                "The selected outbound route is no longer available.",
            )
        intent = send(
            **send_scope,
            request=OutboundSendRequest(
                route_id=route_id,
                expected_route_revision=int(route["route_revision"]),
                text=str(arguments["text"]),
                mention_target=arguments.get("mention_target"),
                idempotency_key=str(arguments["idempotency_key"]),
                reason=str(arguments["reason"]),
            ),
            origin_run_id=str(context.run_id),
        )
        settled = self._controller.deliver_desktop(intent, run_id=str(context.run_id))
        if settled.status in {
            OutboundIntentStatus.FAILED,
            OutboundIntentStatus.PUBLICATION_UNCERTAIN,
            OutboundIntentStatus.CANCELLED,
            OutboundIntentStatus.QUARANTINED,
        }:
            uncertain = settled.status == OutboundIntentStatus.PUBLICATION_UNCERTAIN
            raise HubRuntimeError(
                (
                    OUTBOUND_PUBLICATION_UNCERTAIN
                    if uncertain
                    else OUTBOUND_DELIVERY_FAILED
                ),
                (
                    "Outbound publication crossed the send boundary but no delivery "
                    "receipt was confirmed; do not resend automatically."
                    if uncertain
                    else "The outbound message was not delivered."
                ),
                retryable=False,
                details={
                    "intent_id": settled.intent_id,
                    "state": settled.status.value,
                    "error_code": settled.error_code,
                },
            )
        return {
            "accepted": True,
            "intent_id": settled.intent_id,
            "state": settled.status.value,
        }


class OutboundMessagingCapabilityProvider:
    provider_id = "beichen.outbound"

    def __init__(
        self,
        controller: OutboundMessagingController,
        qq_targets=lambda: (),
        qq_available=lambda: True,
        additional_routes=lambda context, owner_id, principal_id: (),
    ) -> None:
        self._controller = controller
        self._qq_targets = qq_targets
        self._qq_available = qq_available
        self._additional_routes = additional_routes

    def load(self) -> tuple[CapabilityRegistration, ...]:
        return (
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.outbound.list_routes",
                    llm_name="beichen_outbound_list_routes",
                    description="列出我当前可用的主动文本消息路由。",
                    package_id=BEICHEN_PACKAGE_ID,
                    input_schema={
                        "type": "object",
                        "properties": {
                            "query": {
                                "type": "string",
                                "maxLength": OUTBOUND_ROUTE_QUERY_MAX_LENGTH,
                                "description": (
                                    "可选。默认对整个路由目标记录做大小写无关的包含检索："
                                    "route_id、备注、渠道类型、内容类型、可用性及 QQ 私聊/群号；"
                                    "不必指定或猜测字段，号码可用片段，返回结果仍隐藏实际号码。"
                                    "省略或留空列出全部；多个命中全部返回，发送时明确选择 route_id。"
                                ),
                            }
                        },
                        "additionalProperties": False,
                    },
                    strict=True,
                    side_effect=CapabilitySideEffect.READ,
                ),
                handler=_ListOutboundRoutesHandler(
                    self._controller,
                    self._qq_targets,
                    self._qq_available,
                    self._additional_routes,
                ),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.outbound.send_text",
                    llm_name="beichen_outbound_send_text",
                    description=(
                        "使用当前 route_id 发送一次主动文本消息。仅 QQ 群或易辰框架群可用可选的 mention_target 点名单个成员。同步返回真实状态；"
                        "QQ 已入队时返回 queued，桌面写入成功返回 acked，失败直接返回错误；"
                        "异步失败或可能已送达会作为受信系统事件返回。"
                    ),
                    package_id=BEICHEN_PACKAGE_ID,
                    input_schema=_model_send_request_schema(),
                    strict=True,
                    side_effect=CapabilitySideEffect.EXTERNAL,
                    failure_policy=CapabilityFailurePolicy.CONTINUE,
                ),
                handler=_SendOutboundTextHandler(
                    self._controller,
                    self._qq_targets,
                    self._qq_available,
                    self._additional_routes,
                ),
            ),
        )


def _vision_observer_route_scope(context: ToolExecutionContext) -> dict[str, str] | None:
    if not is_vision_observer_context(context):
        return None
    scope = vision_observer_context_scope(context)
    if scope is None:
        raise HubRuntimeError(OUTBOUND_ROUTE_CHANGED, "The local vision observer alert route is unavailable.")
    return {
        "owner_id": scope["owner_id"], "principal_id": scope["principal_id"],
        "session_id": scope["desktop_session_id"], "workspace_id": scope["workspace_id"],
    }


def _scope(context: ToolExecutionContext) -> tuple[str, str]:
    if context.root_event is not None:
        terminal_identity = trusted_outbound_terminal_identity(context.root_event)
        if terminal_identity is not None:
            return terminal_identity.outbound_scope
    host_scope = _trusted_host_scope(context)
    if host_scope is not None:
        return host_scope["owner_id"], host_scope["principal_id"]
    governance_binding = getattr(context, "governance_caller_binding", None)
    if governance_binding is not None:
        principal_id = governance_binding.principal_id
        return context.actor.external_id, principal_id
    authorization = context.source.metadata.get("authorization")
    principal_id = (
        authorization.get("principal_id")
        if isinstance(authorization, dict)
        else context.actor.external_id
    )
    if not isinstance(principal_id, str) or not principal_id.strip():
        principal_id = context.actor.external_id
    owner_id = context.actor.external_id
    return owner_id, principal_id


def _workspace_id(context: ToolExecutionContext) -> str | None:
    if context.root_event is not None:
        terminal_identity = trusted_outbound_terminal_identity(context.root_event)
        if terminal_identity is not None:
            return terminal_identity.workspace_id
    host_scope = _trusted_host_scope(context)
    if host_scope is not None:
        return host_scope["workspace_id"]
    return _source_workspace_id(context.source)


def _desktop_session_id(context: ToolExecutionContext) -> str | None:
    host_scope = _trusted_host_scope(context)
    return host_scope["desktop_session_id"] if host_scope is not None else None


def _trusted_host_scope(context: ToolExecutionContext) -> dict[str, Any] | None:
    value = context.source.metadata.get(_TRUSTED_HOST_SCOPE_METADATA)
    return value if isinstance(value, dict) and trusted_desktop_capture_scope(value) is not None else None


def _source_workspace_id(source) -> str | None:
    metadata = source.metadata
    candidates = [metadata.get("workspace_id")]
    nested_source = metadata.get("source")
    if isinstance(nested_source, dict):
        nested_metadata = nested_source.get("metadata")
        if isinstance(nested_metadata, dict):
            candidates.append(nested_metadata.get("workspace_id"))
    for candidate in candidates:
        if isinstance(candidate, str) and candidate.strip() == candidate and candidate:
            return candidate
    return None
