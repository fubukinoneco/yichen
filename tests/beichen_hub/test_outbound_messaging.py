from __future__ import annotations

import sqlite3
from types import SimpleNamespace

import pytest

from core.beichen_hub.authz import BeichenAuthorizationCapabilityPolicy
from core.beichen_hub.capabilities import (
    GovernanceCallerBinding,
    OutboundMessagingCapabilityProvider,
)
from core.beichen_hub.capabilities.outbound import _scope
from core.beichen_hub.capabilities.packages import (
    capability_operation_guide,
    metadata_for_capability,
    package_operation_guide,
)
from core.beichen_hub.command_router import CommandRoutingProcessor
from core.beichen_hub.contracts import (
    CapabilityDefinition,
    CapabilityExposureMode,
    CapabilityPolicyOutcome,
    OutboundIntentStatus,
    OutboundRouteAvailability,
    OutboundSegmentReceipt,
    OutboundSegmentStatus,
    OutboundSendRequest,
    RunDirective,
    RunDirectiveKind,
)
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.outbound import (
    OUTBOUND_DELIVERY_FAILED,
    DesktopOutboundPrePublicationError,
    OutboundMessagingController,
    OutboundRecoveryEventSource,
    OutboundRouteRegistry,
    stable_outbound_route,
)
from core.beichen_hub.outbound_event_policy import (
    trusted_outbound_terminal_identity,
)
from core.beichen_hub.state_store import (
    RuntimeStateConfig,
    RuntimeStateService,
)
from core.beichen_hub.state_store.schema import RUNTIME_STATE_SCHEMA_VERSION
from core.beichen_hub.state_store.outbound import (
    OUTBOUND_IDEMPOTENCY_CONFLICT,
    OUTBOUND_ROUTE_CHANGED,
    OUTBOUND_ROUTE_UNAVAILABLE,
    OUTBOUND_STATE_CONFLICT,
)


def _service(tmp_path) -> RuntimeStateService:
    service = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path))
    )
    service.start()
    return service


def _route(*, revision: int = 1, target: str = "session-1"):
    return stable_outbound_route(
        owner_id="person-1",
        principal_id="principal-1",
        connector_id="native.interaction.main",
        connector_instance="native-default",
        display_label="当前易辰桌面",
        channel_kind="desktop_conversation",
        physical_target={
            "session_id": target,
            "workspace_id": "workspace-1",
            "origin_session_id": target,
        },
        route_revision=revision,
    )


def _request(route, *, key: str = "send-1", text: str = "hello"):
    return OutboundSendRequest(
        route_id=route.route_id,
        expected_route_revision=route.route_revision,
        text=text,
        idempotency_key=key,
        reason="notify user",
    )


def _desktop_sender(run_id, intent):
    assert run_id
    assert intent.status == OutboundIntentStatus.SENDING
    return {"accepted": True, "delivery_id": f"desktop:{intent.intent_id}"}


def test_outbound_send_binds_the_current_route_inside_the_host() -> None:
    controller = OutboundMessagingController(
        SimpleNamespace(),
        OutboundRouteRegistry(),
    )
    provider = OutboundMessagingCapabilityProvider(controller)
    definitions = {
        item.definition.capability_id: item.definition for item in provider.load()
    }

    send = definitions["beichen.outbound.send_text"]
    projected = metadata_for_capability(send)

    assert projected["exposure_mode"] == CapabilityExposureMode.DISCOVERABLE
    assert projected["prerequisite_kind"] is None
    assert "beichen_outbound_list_routes" in package_operation_guide(
        "beichen.behavior.communication.delivery"
    )
    assert "route_revision" not in capability_operation_guide(send.capability_id)
    assert "expected_route_revision" not in send.input_schema["properties"]


def test_outbound_scope_prefers_trusted_host_scope_before_governance_binding() -> None:
    context = SimpleNamespace(
        root_event=None,
        actor=SimpleNamespace(external_id="channel-account"),
        source=SimpleNamespace(
            metadata={
                "authorization": {"principal_id": "forged-metadata"},
                "beichen_trusted_host_scope": {
                    "owner_id": "desktop-owner",
                    "principal_id": "a" * 64,
                    "workspace_id": "workspace-personal",
                    "desktop_session_id": "session-desktop",
                    "desktop_worker_generation": 7,
                },
            }
        ),
        governance_caller_binding=GovernanceCallerBinding(
            run_id="run_scope_test",
            principal_id="PID_CANONICAL",
            permission_group_id="PGR_GROUP",
            governance_revision=9,
        ),
    )

    assert _scope(context) == ("desktop-owner", "a" * 64)


def test_route_projection_hides_physical_target_and_revision_fences_send(tmp_path) -> None:
    service = _service(tmp_path)
    registry = OutboundRouteRegistry()
    controller = OutboundMessagingController(service.outbound_intents, registry)
    route = _route()
    registry.replace(
        owner_id=route.owner_id,
        principal_id=route.principal_id,
        routes=(route,),
    )
    try:
        projected = controller.list_routes("person-1", "principal-1")
        assert projected == (
            {
                "route_id": route.route_id,
                "display_label": "当前易辰桌面",
                "channel_kind": "desktop_conversation",
                "supported_content": ["text"],
                "enabled": True,
                "availability": "available",
                "route_revision": 1,
            },
        )
        assert "physical_target" not in projected[0]
        with pytest.raises(HubRuntimeError) as error:
            controller.request_send(
                owner_id="person-1",
                principal_id="principal-1",
                request=_request(route).model_copy(
                    update={"expected_route_revision": 2}
                ),
            )
        assert error.value.code == OUTBOUND_ROUTE_CHANGED
        with pytest.raises(HubRuntimeError) as cross_scope:
            controller.request_send(
                owner_id="person-1",
                principal_id="principal-attacker",
                request=_request(route),
            )
        assert cross_scope.value.code == OUTBOUND_ROUTE_CHANGED
    finally:
        service.stop()


def test_default_desktop_and_explicit_qq_routes_do_not_expose_target_values(tmp_path) -> None:
    service = _service(tmp_path)
    controller = OutboundMessagingController(
        service.outbound_intents,
        OutboundRouteRegistry(),
        desktop_sender=_desktop_sender,
    )

    class Target:
        enabled = True
        target_kind = "private"
        target_id = "123456"
        label = "测试联系人"
        revision = 3

    class GroupTarget:
        enabled = True
        target_kind = "group"
        target_id = "654321"
        label = "测试群"
        revision = 4

    try:
        routes = controller.project_routes(
            owner_id="person-1",
            principal_id="principal-1",
            session_id="session-current",
            workspace_id="workspace-1",
            qq_targets=(Target(), GroupTarget()),
        )
        assert {item["channel_kind"] for item in routes} == {
            "desktop_conversation",
            "qq_private",
            "qq_group",
        }
        assert {
            item["channel_kind"]: item["display_label"]
            for item in routes
            if item["channel_kind"].startswith("qq_")
        } == {"qq_private": "测试联系人", "qq_group": "测试群"}
        assert all("connector_id" not in item for item in routes)
        assert "123456" not in str(routes)
        assert "654321" not in str(routes)
        assert "session-current" not in str(routes)
    finally:
        service.stop()


def test_qq_route_query_matches_number_or_label_without_exposing_target(tmp_path) -> None:
    service = _service(tmp_path)
    controller = OutboundMessagingController(
        service.outbound_intents,
        OutboundRouteRegistry(),
    )

    class Target:
        enabled = True
        target_kind = "private"
        target_id = "123456"
        label = "测试联系人"
        revision = 3

    class GroupTarget:
        enabled = True
        target_kind = "group"
        target_id = "654321"
        label = "Research Group"
        revision = 4

    try:
        all_routes = controller.project_routes(
            owner_id="person-1",
            principal_id="principal-1",
            session_id="session-current",
            workspace_id=None,
            qq_targets=(Target(), GroupTarget()),
        )
        private_route = next(
            route for route in all_routes if route["channel_kind"] == "qq_private"
        )
        group_route = next(
            route for route in all_routes if route["channel_kind"] == "qq_group"
        )

        assert controller.list_routes("person-1", "principal-1", query=" ") == tuple(
            all_routes
        )
        assert controller.list_routes("person-1", "principal-1", query="123456") == (
            private_route,
        )
        assert controller.list_routes("person-1", "principal-1", query="654321") == (
            group_route,
        )
        assert controller.list_routes(
            "person-1", "principal-1", query=private_route["route_id"]
        ) == (private_route,)
        assert controller.list_routes("person-1", "principal-1", query="123") == (
            private_route,
        )
        assert controller.list_routes("person-1", "principal-1", query="654") == (
            group_route,
        )
        assert controller.list_routes("person-1", "principal-1", query="research") == (
            group_route,
        )
        assert controller.list_routes("person-1", "principal-1", query="missing") == ()
        with pytest.raises(ValueError):
            controller.list_routes("person-1", "principal-1", query="x" * 129)
        assert "123456" not in str(
            controller.list_routes("person-1", "principal-1", query="123456")
        )
        assert "654321" not in str(
            controller.list_routes("person-1", "principal-1", query="654321")
        )

        intent = controller.request_send(
            owner_id="person-1",
            principal_id="principal-1",
            request=OutboundSendRequest(
                route_id=private_route["route_id"],
                expected_route_revision=private_route["route_revision"],
                text="按 route_id 发送",
                idempotency_key="qq-route-id-only",
                reason="verify QQ route selection",
            ),
        )
        assert intent.route_id == private_route["route_id"]
        assert intent.physical_target["user_id"] == "123456"
    finally:
        service.stop()


def test_route_query_scans_target_records_and_preserves_all_scoped_matches() -> None:
    registry = OutboundRouteRegistry()
    controller = OutboundMessagingController(SimpleNamespace(), registry)
    groups = tuple(
        stable_outbound_route(
            owner_id=owner_id,
            principal_id="principal-1",
            connector_id="napcat.qq.main",
            connector_instance="hidden-connector",
            display_label=label,
            channel_kind="qq_group",
            physical_target={
                "group_id": target_id,
                "origin_session_id": "hidden-session",
                "workspace_id": "hidden-workspace",
            },
            route_revision=7,
            availability=availability,
        )
        for label, target_id, owner_id, availability in (
            ("Science Room", "654321", "person-1", OutboundRouteAvailability.AVAILABLE),
            ("Archive Room", "654987", "person-1", OutboundRouteAvailability.UNAVAILABLE),
            ("Foreign Room", "654111", "foreign-owner", OutboundRouteAvailability.AVAILABLE),
            ("Disabled Room", "654000", "person-1", OutboundRouteAvailability.AVAILABLE),
        )
    )
    first_group, second_group, foreign_group, disabled_group = groups
    desktop = _route()
    registry.upsert(
        (
            first_group,
            second_group,
            foreign_group,
            disabled_group.model_copy(update={"enabled": False}),
            desktop,
        )
    )
    expected_groups = (second_group.public_projection(), first_group.public_projection())
    expected_all = (*expected_groups, desktop.public_projection())

    for query in (None, "", " ", "TEXT", "route_"):
        assert controller.list_routes("person-1", "principal-1", query=query) == expected_all
    for query in ("654", "qq_group", "ROOM"):
        assert controller.list_routes("person-1", "principal-1", query=query) == expected_groups
    assert controller.list_routes("person-1", "principal-1", query="654321") == (
        first_group.public_projection(),
    )
    assert controller.list_routes("person-1", "principal-1", query="unavailable") == (
        second_group.public_projection(),
    )
    for query in ("桌面", desktop.route_id[:22].upper()):
        assert controller.list_routes("person-1", "principal-1", query=query) == (
            desktop.public_projection(),
        )
    for query in (
        "hidden-", "napcat", "person-1", "principal-1", "foreign-owner",
        "foreign", "disabled", "missing", "group_id",
    ):
        assert controller.list_routes("person-1", "principal-1", query=query) == ()
    assert all(target not in str(expected_all) for target in ("654321", "654987", "hidden-"))


def test_list_routes_capability_accepts_number_query_without_disclosing_it(tmp_path) -> None:
    service = _service(tmp_path)
    controller = OutboundMessagingController(
        service.outbound_intents,
        OutboundRouteRegistry(),
    )

    class Target:
        enabled = True
        target_kind = "private"
        target_id = "2317025915"
        label = "安装根用户"
        revision = 6

    class GroupTarget:
        enabled = True
        target_kind = "group"
        target_id = "654321"
        label = "Science Room"
        revision = 4

    provider = OutboundMessagingCapabilityProvider(
        controller,
        qq_targets=lambda: (Target(), GroupTarget()),
    )
    registration = next(
        item
        for item in provider.load()
        if item.definition.capability_id == "beichen.outbound.list_routes"
    )
    context = SimpleNamespace(
        root_event=None,
        actor=SimpleNamespace(external_id="person-1"),
        source=SimpleNamespace(metadata={"workspace_id": "workspace-1"}),
        session=SimpleNamespace(session_id="session-current"),
        governance_caller_binding=GovernanceCallerBinding(
            run_id="run-route-query",
            principal_id="principal-1",
            permission_group_id="PGR_GROUP",
            governance_revision=9,
        ),
    )
    try:
        result = registration.handler.execute({"query": "2317025915"}, context)
        assert len(result["routes"]) == 1
        assert result["routes"][0]["display_label"] == "安装根用户"
        assert "2317025915" not in str(result)
        for query in ("654321", "654", "qq_group", "science"):
            group_result = registration.handler.execute({"query": query}, context)
            assert len(group_result["routes"]) == 1
            assert group_result["routes"][0]["display_label"] == "Science Room"
            assert "654321" not in str(group_result)
            assert "route_revision" not in group_result["routes"][0]
        assert len(registration.handler.execute({"query": "qq"}, context)["routes"]) == 2
        assert registration.handler.execute({"query": "missing"}, context) == {"routes": []}
        assert registration.definition.input_schema["properties"] == {
            "query": {
                "type": "string",
                "maxLength": 128,
                "description": (
                    "可选。默认对整个路由目标记录做大小写无关的包含检索："
                    "route_id、备注、渠道类型、内容类型、可用性及 QQ 私聊/群号；"
                    "不必指定或猜测字段，号码可用片段，返回结果仍隐藏实际号码。"
                    "省略或留空列出全部；多个命中全部返回，发送时明确选择 route_id。"
                ),
            },
        }
        assert registration.definition.input_schema["additionalProperties"] is False
        assert "整个目标记录" in capability_operation_guide(registration.definition.capability_id)
        assert "宽泛检索整个路由目标记录" in package_operation_guide(
            "beichen.behavior.communication.delivery"
        )
    finally:
        service.stop()


def test_offline_qq_route_remains_visible_but_cannot_queue_an_intent(tmp_path) -> None:
    service = _service(tmp_path)
    controller = OutboundMessagingController(
        service.outbound_intents,
        OutboundRouteRegistry(),
    )

    class Target:
        enabled = True
        target_kind = "private"
        target_id = "123456"
        label = "离线联系人"
        revision = 2

    try:
        routes = controller.project_routes(
            owner_id="person-1",
            principal_id="principal-1",
            session_id="session-current",
            workspace_id=None,
            qq_targets=(Target(),),
            qq_available=False,
        )
        assert routes[0]["availability"] == "unavailable"
        with pytest.raises(HubRuntimeError) as error:
            controller.request_send(
                owner_id="person-1",
                principal_id="principal-1",
                request=OutboundSendRequest(
                    route_id=routes[0]["route_id"],
                    expected_route_revision=2,
                    text="offline message",
                    idempotency_key="offline-qq",
                    reason="verify offline feedback",
                ),
            )
        assert error.value.code == OUTBOUND_ROUTE_UNAVAILABLE
        assert error.value.retryable is True
    finally:
        service.stop()


def test_desktop_delivery_requires_host_receipt_and_success_is_silent(tmp_path) -> None:
    service = _service(tmp_path)
    events = []
    controller = OutboundMessagingController(
        service.outbound_intents,
        OutboundRouteRegistry(),
        terminal_event_sink=events.append,
        desktop_sender=_desktop_sender,
    )
    routes = controller.project_routes(
        owner_id="person-1",
        principal_id="principal-1",
        session_id="session-current",
        workspace_id="workspace-1",
    )
    try:
        intent = controller.request_send(
            owner_id="person-1",
            principal_id="principal-1",
            request=OutboundSendRequest(
                route_id=routes[0]["route_id"],
                expected_route_revision=1,
                text="desktop message",
                idempotency_key="desktop-success",
                reason="notify user",
            ),
        )
        acked = controller.deliver_desktop(intent, run_id="run_test")
        assert acked.status == OutboundIntentStatus.ACKED
        assert acked.segments[0].platform_receipt_id == f"desktop:{intent.intent_id}"
        assert events == []
        assert controller.deliver_desktop(acked, run_id="run_test") == acked
    finally:
        service.stop()


def test_desktop_delivery_does_not_consult_group_permission(tmp_path) -> None:
    service = _service(tmp_path)
    permissions = []
    controller = OutboundMessagingController(
        service.outbound_intents,
        OutboundRouteRegistry(),
        desktop_sender=_desktop_sender,
    )
    routes = controller.project_routes(
        owner_id="person-1",
        principal_id="principal-1",
        session_id="session-current",
        workspace_id="workspace-1",
    )
    try:
        intent = controller.request_send(
            owner_id="person-1",
            principal_id="principal-1",
            request=OutboundSendRequest(
                route_id=routes[0]["route_id"],
                expected_route_revision=1,
                text="authorized publication",
                idempotency_key="desktop-governance-allow",
                reason="verify allow path",
            ),
        )

        acked = controller.deliver_desktop(intent, run_id="run_allowed")

        assert acked.status == OutboundIntentStatus.ACKED
        assert permissions == []
    finally:
        service.stop()


def test_desktop_unknown_receipt_becomes_uncertain_and_notifies_once(tmp_path) -> None:
    service = _service(tmp_path)
    events = []
    controller = OutboundMessagingController(
        service.outbound_intents,
        OutboundRouteRegistry(),
        terminal_event_sink=events.append,
        desktop_sender=lambda run_id, intent: {"accepted": True},
    )
    routes = controller.project_routes(
        owner_id="person-1",
        principal_id="principal-1",
        session_id="session-current",
        workspace_id="workspace-1",
    )
    try:
        intent = controller.request_send(
            owner_id="person-1",
            principal_id="principal-1",
            request=OutboundSendRequest(
                route_id=routes[0]["route_id"],
                expected_route_revision=1,
                text="desktop message",
                idempotency_key="desktop-uncertain",
                reason="notify user",
            ),
        )
        uncertain = controller.deliver_desktop(intent, run_id="run_test")
        assert uncertain.status == OutboundIntentStatus.PUBLICATION_UNCERTAIN
        assert uncertain.segments[0].crossed_send_boundary is True
        assert len(events) == 1
        assert events[0].payload.data["possibly_delivered"] is True
        failure_prompt = events[0].payload.content[0].text
        assert "不要盲目重发" in failure_prompt
        assert "当前可用路由" in failure_prompt
        assert "不得把旧 route 直接当作当前接口" in failure_prompt
        identity = trusted_outbound_terminal_identity(events[0])
        assert identity is not None
        assert identity.outbound_scope == ("person-1", "principal-1")
        assert identity.origin_session_id == "session-current"

        delegated = []
        expected = RunDirective(kind=RunDirectiveKind.COMPLETE)

        class Delegate:
            def process(self, context):
                delegated.append(context)
                return expected

        processor = CommandRoutingProcessor(
            delegate=Delegate(),
            prompt_manager=object(),
            prompt_inspection=object(),
        )
        context = SimpleNamespace(trigger_event=events[0], model_visible_information=None)
        assert processor.process(context) == expected
        assert delegated == [context]

        policy = BeichenAuthorizationCapabilityPolicy()
        decision = policy.evaluate(
            SimpleNamespace(arguments={}),
            CapabilityDefinition(
                capability_id="beichen.outbound.list_routes",
                llm_name="beichen_outbound_list_routes",
                description="trusted outbound failure route lookup",
            ),
            SimpleNamespace(root_event=events[0], source=events[0].source),
        )
        assert decision.outcome == CapabilityPolicyOutcome.ALLOW

        tampered_marker = dict(events[0].metadata["outbound_terminal"])
        tampered_marker["principal_id"] = "principal-attacker"
        tampered = events[0].model_copy(
            update={
                "metadata": {
                    **events[0].metadata,
                    "outbound_terminal": tampered_marker,
                }
            }
        )
        assert processor.process(SimpleNamespace(trigger_event=tampered, model_visible_information=None)).kind == (
            RunDirectiveKind.COMPLETE
        )
        assert delegated == [context]
    finally:
        service.stop()


def test_capability_reports_desktop_prepublication_failure_instead_of_accepted(
    tmp_path,
) -> None:
    service = _service(tmp_path)
    events = []

    def fail_before_publication(run_id, intent):
        del run_id, intent
        raise DesktopOutboundPrePublicationError("history write failed")

    controller = OutboundMessagingController(
        service.outbound_intents,
        OutboundRouteRegistry(),
        terminal_event_sink=events.append,
        desktop_sender=fail_before_publication,
    )
    routes = controller.project_routes(
        owner_id="person-1",
        principal_id="principal-1",
        session_id="session-current",
        workspace_id="workspace-1",
    )
    handler = OutboundMessagingCapabilityProvider(controller).load()[1].handler
    context = SimpleNamespace(
        run_id="run_test",
        root_event=None,
        source=SimpleNamespace(
            metadata={
                "authorization": {"principal_id": "principal-1"},
                "workspace_id": "workspace-1",
            }
        ),
        actor=SimpleNamespace(external_id="person-1"),
        session=SimpleNamespace(session_id="session-current"),
    )
    try:
        with pytest.raises(HubRuntimeError) as error:
            handler.execute(
                {
                    "route_id": routes[0]["route_id"],
                    "text": "persist me",
                    "idempotency_key": "desktop-prepublication-failure",
                    "reason": "verify truthful result",
                },
                context,
            )
        assert error.value.code == OUTBOUND_DELIVERY_FAILED
        assert error.value.details["state"] == "failed"
        intent = service.outbound_intents.inspect(error.value.details["intent_id"])
        assert intent is not None
        assert intent.status == OutboundIntentStatus.FAILED
        assert len(events) == 1
    finally:
        service.stop()


def test_connector_host_scope_lists_and_sends_exact_desktop_route(tmp_path) -> None:
    service = _service(tmp_path)
    published = []

    def publish(run_id, intent):
        published.append((run_id, intent.physical_target, intent.text))
        return {"accepted": True, "delivery_id": "desktop_connector_delivery"}

    controller = OutboundMessagingController(
        service.outbound_intents,
        OutboundRouteRegistry(),
        desktop_sender=publish,
    )
    provider = OutboundMessagingCapabilityProvider(controller)
    list_handler, send_handler = (item.handler for item in provider.load())
    context = SimpleNamespace(
        run_id="run_connector",
        root_event=None,
        source=SimpleNamespace(
            metadata={
                "authorization": {
                    "role": "core_admin",
                    "principal_id": "2317025915",
                },
                "beichen_trusted_host_scope": {
                    "owner_id": "person-1",
                    "principal_id": "a" * 64,
                    "workspace_id": "workspace-personal",
                    "desktop_session_id": "session-desktop",
                    "desktop_worker_generation": 7,
                },
            }
        ),
        actor=SimpleNamespace(external_id="2317025915"),
        session=SimpleNamespace(session_id="qq-private-2317025915"),
    )
    try:
        routes = list_handler.execute({}, context)["routes"]
        desktop = next(
            route for route in routes if route["channel_kind"] == "desktop_conversation"
        )
        assert "route_revision" not in desktop
        result = send_handler.execute(
            {
                "route_id": desktop["route_id"],
                "text": "从 QQ 任务通知桌面管理员",
                "idempotency_key": "connector-to-desktop",
                "reason": "channel fallback",
            },
            context,
        )

        assert result["state"] == "acked"
        assert published == [
            (
                "run_connector",
                {
                    "session_id": "session-desktop",
                    "workspace_id": "workspace-personal",
                    "origin_session_id": "qq-private-2317025915",
                },
                "从 QQ 任务通知桌面管理员",
            )
        ]
    finally:
        service.stop()


def test_qq_terminal_failure_returns_to_agent_once_while_ack_stays_silent(
    tmp_path,
) -> None:
    service = _service(tmp_path)
    events = []
    controller = OutboundMessagingController(
        service.outbound_intents,
        OutboundRouteRegistry(),
        terminal_event_sink=events.append,
    )

    class Target:
        enabled = True
        target_kind = "private"
        target_id = "123456"
        label = "测试联系人"
        revision = 1

    routes = controller.project_routes(
        owner_id="person-1",
        principal_id="principal-1",
        session_id="session-current",
        workspace_id=None,
        qq_targets=(Target(),),
    )
    try:
        ack_intent = controller.request_send(
            owner_id="person-1",
            principal_id="principal-1",
            request=OutboundSendRequest(
                route_id=routes[0]["route_id"],
                expected_route_revision=1,
                text="qq message",
                idempotency_key="qq-ack-silent",
                reason="verify ack silence",
            ),
        )
        ack_lease = controller.claim(
            connector_id="napcat.qq.main",
            connector_instance="napcat-main",
            consumer_id="onebot-test",
        )[0]
        controller.begin_sending(
            ack_lease.intent_id,
            consumer_id="onebot-test",
            lease_id=ack_lease.lease_id or "",
        )
        acked = controller.settle_sending(
            ack_intent.intent_id,
            status=OutboundIntentStatus.ACKED,
            segments=(
                OutboundSegmentReceipt(
                    ordinal=0,
                    status=OutboundSegmentStatus.ACKED,
                    crossed_send_boundary=True,
                    platform_receipt_id="onebot-message-1",
                ),
            ),
        )
        assert acked.status == OutboundIntentStatus.ACKED
        assert events == []

        intent = controller.request_send(
            owner_id="person-1",
            principal_id="principal-1",
            request=OutboundSendRequest(
                route_id=routes[0]["route_id"],
                expected_route_revision=1,
                text="qq failure",
                idempotency_key="qq-failure-once",
                reason="verify terminal feedback",
            ),
        )
        leased = controller.claim(
            connector_id="napcat.qq.main",
            connector_instance="napcat-main",
            consumer_id="onebot-test",
        )[0]
        controller.begin_sending(
            leased.intent_id,
            consumer_id="onebot-test",
            lease_id=leased.lease_id or "",
        )
        failed = controller.settle_sending(
            intent.intent_id,
            status=OutboundIntentStatus.FAILED,
            error_code="onebot_send_failed",
            segments=(
                OutboundSegmentReceipt(
                    ordinal=0,
                    status=OutboundSegmentStatus.FAILED,
                    crossed_send_boundary=False,
                    error_code="onebot_send_failed",
                ),
            ),
        )
        assert failed.status == OutboundIntentStatus.FAILED
        assert len(events) == 1
        assert trusted_outbound_terminal_identity(events[0]) is not None
        with pytest.raises(HubRuntimeError):
            controller.settle_sending(
                intent.intent_id,
                status=OutboundIntentStatus.FAILED,
                error_code="onebot_send_failed",
            )
        assert len(events) == 1
    finally:
        service.stop()


def test_terminal_failure_event_survives_sink_failure_and_replays_once(
    tmp_path,
) -> None:
    service = _service(tmp_path)

    def fail_sink(event) -> None:
        raise RuntimeError(f"sink unavailable for {event.event_id}")

    controller = OutboundMessagingController(
        service.outbound_intents,
        OutboundRouteRegistry(),
        terminal_event_sink=fail_sink,
    )

    class Target:
        enabled = True
        target_kind = "private"
        target_id = "123456"
        label = "测试联系人"
        revision = 1

    route = controller.project_routes(
        owner_id="person-1",
        principal_id="principal-1",
        session_id="session-current",
        workspace_id=None,
        qq_targets=(Target(),),
    )[0]
    intent = controller.request_send(
        owner_id="person-1",
        principal_id="principal-1",
        request=OutboundSendRequest(
            route_id=route["route_id"],
            expected_route_revision=1,
            text="qq failure",
            idempotency_key="qq-durable-terminal-event",
            reason="verify durable terminal event",
        ),
    )
    leased = controller.claim(
        connector_id="napcat.qq.main",
        connector_instance="napcat-main",
        consumer_id="onebot-test",
    )[0]
    controller.begin_sending(
        leased.intent_id,
        consumer_id="onebot-test",
        lease_id=leased.lease_id or "",
    )
    failed = controller.settle_sending(
        intent.intent_id,
        status=OutboundIntentStatus.FAILED,
        error_code="onebot_send_failed",
    )
    assert failed.status == OutboundIntentStatus.FAILED
    stored = service.outbound_intents.inspect(intent.intent_id)
    assert stored is not None and stored.terminal_event_pending is True
    service.stop()

    restarted = _service(tmp_path)
    events = []
    recovered_controller = OutboundMessagingController(
        restarted.outbound_intents,
        OutboundRouteRegistry(),
    )
    source = OutboundRecoveryEventSource(
        restarted.outbound_intents.list_pending_terminal_events,
        recovered_controller,
    )
    try:
        source.start(submit_event=events.append, get_run=lambda run_id: None)
        assert len(events) == 1
        assert events[0].deduplication_key == (
            f"outbound:{failed.intent_id}:{failed.terminal_revision}"
        )
        submitted = restarted.outbound_intents.inspect(intent.intent_id)
        assert submitted is not None
        assert submitted.terminal_event_pending is False
        assert submitted.terminal_event_submitted_at is not None
        source.start(submit_event=events.append, get_run=lambda run_id: None)
        assert len(events) == 1
    finally:
        restarted.stop()


def test_pre_send_failure_transitions_directly_from_lease(tmp_path) -> None:
    service = _service(tmp_path)
    registry = OutboundRouteRegistry()
    controller = OutboundMessagingController(service.outbound_intents, registry)
    route = _route()
    registry.replace(
        owner_id=route.owner_id,
        principal_id=route.principal_id,
        routes=(route,),
    )
    try:
        intent = controller.request_send(
            owner_id="person-1",
            principal_id="principal-1",
            request=_request(route, key="pre-send-failure"),
        )
        leased = controller.claim(
            connector_id=route.connector_id,
            connector_instance=route.connector_instance,
            consumer_id="onebot-test",
        )[0]
        failed = controller.fail_before_sending(
            intent.intent_id,
            consumer_id="onebot-test",
            lease_id=leased.lease_id or "",
            error_code="onebot_empty_actions",
            segments=(
                OutboundSegmentReceipt(
                    ordinal=0,
                    status=OutboundSegmentStatus.FAILED,
                    crossed_send_boundary=False,
                    error_code="onebot_empty_actions",
                ),
            ),
        )
        assert failed.status == OutboundIntentStatus.FAILED
        assert failed.revision == leased.revision + 1
        assert failed.terminal_revision == failed.revision
        assert failed.segments[0].crossed_send_boundary is False
        assert failed.terminal_event_pending is True
    finally:
        service.stop()


def test_restart_recovers_send_boundary_as_uncertain_for_one_event_source(tmp_path) -> None:
    service = _service(tmp_path)
    registry = OutboundRouteRegistry()
    route = _route()
    registry.replace(
        owner_id=route.owner_id,
        principal_id=route.principal_id,
        routes=(route,),
    )
    controller = OutboundMessagingController(service.outbound_intents, registry)
    intent = controller.request_send(
        owner_id="person-1",
        principal_id="principal-1",
        request=_request(route, key="restart-uncertain"),
    )
    leased = service.outbound_intents.claim_intent(
        intent.intent_id,
        consumer_id="desktop:run_restart",
    )
    controller.begin_sending(
        leased.intent_id,
        consumer_id="desktop:run_restart",
        lease_id=leased.lease_id or "",
    )
    service.stop()

    restarted = _service(tmp_path)
    events = []
    recovered_controller = OutboundMessagingController(
        restarted.outbound_intents,
        OutboundRouteRegistry(),
        terminal_event_sink=events.append,
    )
    try:
        assert len(restarted.recovered_outbound_uncertain) == 1
        recovered = restarted.recovered_outbound_uncertain[0]
        assert recovered.status == OutboundIntentStatus.PUBLICATION_UNCERTAIN
        recovered_controller.notify_recovered_failure(recovered)
        assert len(events) == 1
        assert events[0].deduplication_key == (
            f"outbound:{recovered.intent_id}:{recovered.terminal_revision}"
        )
    finally:
        restarted.stop()


def test_idempotency_returns_same_intent_and_rejects_different_content(tmp_path) -> None:
    service = _service(tmp_path)
    registry = OutboundRouteRegistry()
    controller = OutboundMessagingController(service.outbound_intents, registry)
    route = _route()
    registry.replace(
        owner_id=route.owner_id,
        principal_id=route.principal_id,
        routes=(route,),
    )
    try:
        first = controller.request_send(
            owner_id="person-1",
            principal_id="principal-1",
            request=_request(route),
        )
        again = controller.request_send(
            owner_id="person-1",
            principal_id="principal-1",
            request=_request(route),
        )
        assert again.intent_id == first.intent_id
        assert again.status == OutboundIntentStatus.QUEUED
        with pytest.raises(HubRuntimeError) as error:
            controller.request_send(
                owner_id="person-1",
                principal_id="principal-1",
                request=_request(route, text="different"),
            )
        assert error.value.code == OUTBOUND_IDEMPOTENCY_CONFLICT
    finally:
        service.stop()


def test_claim_receipts_success_is_silent_and_failure_notifies_once(tmp_path) -> None:
    service = _service(tmp_path)
    events = []
    registry = OutboundRouteRegistry()
    controller = OutboundMessagingController(
        service.outbound_intents,
        registry,
        terminal_event_sink=events.append,
    )
    route = _route()
    registry.replace(
        owner_id=route.owner_id,
        principal_id=route.principal_id,
        routes=(route,),
    )
    try:
        accepted = controller.request_send(
            owner_id="person-1",
            principal_id="principal-1",
            request=_request(route),
        )
        claimed = service.outbound_intents.claim(
            connector_id=route.connector_id,
            connector_instance=route.connector_instance,
            consumer_id="desktop-1",
        )[0]
        assert claimed.intent_id == accepted.intent_id
        acked = service.outbound_intents.settle_leased(
            claimed.intent_id,
            consumer_id="desktop-1",
            lease_id=claimed.lease_id or "",
            status=OutboundIntentStatus.ACKED,
            segments=(
                OutboundSegmentReceipt(
                    ordinal=0,
                    status=OutboundSegmentStatus.ACKED,
                    crossed_send_boundary=True,
                    platform_receipt_id="desktop-receipt-1",
                ),
            ),
        )
        assert acked.status == OutboundIntentStatus.ACKED
        assert events == []

        second = controller.request_send(
            owner_id="person-1",
            principal_id="principal-1",
            request=_request(route, key="send-2", text="second"),
        )
        claimed_failure = service.outbound_intents.claim(
            connector_id=route.connector_id,
            connector_instance=route.connector_instance,
            consumer_id="desktop-1",
        )[0]
        failed = controller.mark_terminal(
            claimed_failure,
            expected_status=OutboundIntentStatus.LEASED,
            status=OutboundIntentStatus.PUBLICATION_UNCERTAIN,
            error_code="desktop_publication_uncertain",
            partial_delivery=False,
        )
        assert failed.intent_id == second.intent_id
        assert len(events) == 1
        assert events[0].reply_target is None
        assert events[0].deduplication_key == (
            f"outbound:{failed.intent_id}:{failed.terminal_revision}"
        )
        public_data = events[0].payload.data
        assert public_data["possibly_delivered"] is True
        assert "physical_target" not in public_data
        with pytest.raises(HubRuntimeError) as error:
            controller.mark_terminal(
                claimed_failure,
                expected_status=OutboundIntentStatus.LEASED,
                status=OutboundIntentStatus.PUBLICATION_UNCERTAIN,
                error_code="desktop_publication_uncertain",
            )
        assert error.value.code == OUTBOUND_STATE_CONFLICT
        assert len(events) == 1
    finally:
        service.stop()


def test_schema_migrates_outbound_leases_without_recreating_intents(tmp_path) -> None:
    service = _service(tmp_path)
    service.stop()
    database = tmp_path / "runtime_state.sqlite3"
    with sqlite3.connect(database) as connection:
        assert connection.execute(
            "SELECT value FROM schema_meta WHERE key = 'schema_version'"
        ).fetchone()[0] == str(RUNTIME_STATE_SCHEMA_VERSION)
        columns = {
            row[1] for row in connection.execute("PRAGMA table_info(outbound_intents)")
        }
    assert {
        "lease_id",
        "lease_consumer_id",
        "lease_expires_at",
        "origin_run_id",
    } <= columns
