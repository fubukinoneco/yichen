from __future__ import annotations

import json
from typing import TYPE_CHECKING, Any, Protocol, cast

from ..connectors.native import native_expression_reply_supported
from ..conversation_expression import shared_expression_reply_supported
from ..contracts import (
    CapabilityDefinition,
    CapabilityExposureMode,
    CapabilityFailurePolicy,
    CapabilityPolicyDecision,
    CapabilityPolicyOutcome,
    CapabilitySideEffect,
    CapabilityTargetKind,
    CapabilityProtocolInvocationProjection,
    ProtocolNodeType,
    ProtocolRuntimeStatus,
    ScheduleId,
    ToolExecutionRequest,
    WorkModeSelectionSource,
    canonical_json_hash,
    utc_now,
)
from ..errors import (
    HUB_CAPABILITY_CATALOG_MISMATCH,
    HUB_CAPABILITY_EXECUTION_UNCERTAIN,
    HUB_CAPABILITY_RESULT_TOO_LARGE,
    HUB_CAPABILITY_UNKNOWN,
    HUB_SEQUENCE_PROTOCOL_RUNTIME_INVALID,
    HubRuntimeError,
)
from ..prompting.persona_store import PersonaStateStore
from .provider import (
    CapabilityHandlerResult,
    CapabilityRegistration,
    ToolExecutionContext,
)
from .execution_evidence import ToolEffectReceipt
from .execution_evidence import ToolExecutionOriginKind
from .disclosure_repository import CapabilityDisclosureRepository
from .scoped_disclosure import ScopedDefinitionDisclosure, contextual_definition_allowed
from .packages import capability_operation_guide, package_operation_guide
from .labels import capability_display_name
from ..sequence_protocol.management import ProtocolAuthorHandler, ProtocolCompositionAuthor
from ..sequence_protocol.guidance import SEQUENCE_AUTHORING_GUIDE_ID, XINGSHI_OPERATING_GUIDE_ID, STANDARD_GUIDE_IDS
from ..sequence_protocol.guidance_reader import (
    GuidanceReadError,
    StandardGuidanceReader,
    guidance_output_size_bytes,
    require_guidance_output_budget,
    standard_guidance_read_input_schema,
    standard_guidance_read_output_schema,
)
from ..contracts import AbilityProtocol
from ..contracts.capability import COMPLETE_CAPABILITY_DEFINITION_MAX_BYTES, ProtocolVersionPin

if TYPE_CHECKING:
    from ..contracts import ScheduleOccurrence, ScheduledTask


class ScheduleCapabilityService(Protocol):
    def creation_policy_prompt(self) -> str:
        ...

    def evaluate_creation(self, request: ToolExecutionRequest, context: ToolExecutionContext) -> CapabilityPolicyDecision:
        ...

    def create(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> "ScheduledTask":
        ...

    def list(self, *, limit: int = 100) -> list["ScheduledTask"]:
        ...

    def latest_occurrences(self, schedule_ids: list[ScheduleId]) -> dict[ScheduleId, "ScheduleOccurrence"]:
        ...

    def cancel(self, schedule_id: ScheduleId) -> "ScheduledTask":
        ...

    def update(
        self,
        schedule_id: ScheduleId,
        arguments: dict[str, Any],
    ) -> "ScheduledTask":
        ...

    def delete(self, schedule_id: ScheduleId) -> "ScheduledTask":
        ...


class AgentTaskCapabilityService(Protocol):
    """The small local M06 wait-control surface, never a Workbench client."""

    def list_waiting_tasks(self, *, limit: int = 128) -> tuple[Any, ...]:
        ...

    def get_task(self, task_id_or_correlation: str) -> Any | None:
        ...

    def set_wait(
        self,
        task_id_or_correlation: str,
        *,
        seconds: int,
    ) -> Any:
        ...

    def extend_wait(
        self,
        task_id_or_correlation: str,
        *,
        seconds: int,
    ) -> Any:
        ...

    def cancel_task(
        self,
        task_id_or_correlation: str,
    ) -> Any:
        ...


class AbilityProtocolService(Protocol):
    def snapshot(
        self,
        *,
        include_on_request: bool = False,
    ) -> Any:
        ...

    def get(self, protocol_id: str) -> Any:
        ...


class AbilityProtocolRuntimeService(Protocol):
    invocation_journal: Any

    def run(
        self,
        protocol_id: str,
        initial_context: dict[str, Any] | None = None,
        *,
        cancellation_check: Any = None,
        owner_context: Any = None,
        caller_binding: dict[str, Any] | None = None,
        expected_current_pin: ProtocolVersionPin | None = None,
    ) -> Any:
        ...

    def resume(self, invocation_id: str, *, owner_context: Any,
               cancellation_check: Any = None,
               expected_protocol_id: str | None = None) -> Any:
        ...

    def issue_continuation(self, result: Any, *, owner_context: Any) -> Any:
        ...


def _protocol_model_dump(protocol: Any) -> dict[str, Any]:
    """Return only the protocol instructions needed to choose and run it."""

    metadata = {
        key: value for key, value in protocol.metadata.items()
        if key in {"standard_registration_revision", "protocol_markdown", "input_schema", "output_schema", "loop_limits"}
    }
    markdown = metadata.get("protocol_markdown")
    if (
        protocol.protocol_id in {SEQUENCE_AUTHORING_GUIDE_ID, XINGSHI_OPERATING_GUIDE_ID}
        and len(protocol.nodes) == 1
        and not protocol.bindings
        and protocol.nodes[0].node_type == ProtocolNodeType.OUTPUT
        and protocol.entry_node == protocol.nodes[0].node_id
        and protocol.nodes[0].interface_ref is None
        and isinstance(markdown, str)
        and markdown
        and protocol.nodes[0].instruction == markdown
    ):
        # Keep executable instructions intact; compact only this LLM projection.
        metadata.pop("protocol_markdown")
    return {
        "protocol_id": protocol.protocol_id,
        "protocol_name": protocol.protocol_name,
        "version": protocol.version,
        "description": protocol.description,
        "when_to_use": protocol.when_to_use,
        "when_not_to_use": protocol.when_not_to_use,
        "output_contract": protocol.output_contract,
        "repair_notes": protocol.repair_notes,
        "tags": list(protocol.tags),
        "entry_node": protocol.entry_node,
        "metadata": metadata,
        "nodes": [
            {
                "node_id": node.node_id,
                "kind": node.node_type.value,
                "title": node.title,
                "description": node.description,
                "instruction": node.instruction,
                "metadata": {key: value for key, value in node.metadata.items()
                             if key in {"tool_argument_bindings", "argument_bindings", "owner_binding", "owner_binding_hash"}},
                **(
                    {
                        "interface": {
                            "kind": node.interface_ref.kind.value,
                            "ref_id": node.interface_ref.ref_id,
                            "display_name": node.interface_ref.display_name,
                        }
                    }
                    if node.interface_ref is not None
                    else {}
                ),
            }
            for node in protocol.nodes
        ],
        "flow": [
            {
                "from": binding.from_node,
                "to": binding.to_node,
                "label": binding.label,
                "condition": binding.condition,
                "default": binding.is_default,
            }
            for binding in protocol.bindings
        ],
    }


def _protocol_snapshot_model_dump(snapshot: Any) -> dict[str, Any]:
    return {
        "protocols": [
            {
                "protocol_id": protocol.protocol_id,
                "protocol_name": protocol.protocol_name,
                "description": protocol.description,
                "group_id": protocol.group_id,
                "tags": list(protocol.tags),
            }
            for protocol in snapshot.protocols
        ],
        "groups": [
            {
                "group_id": group.group_id,
                "group_name": group.group_name,
                "description": group.description,
                "protocol_ids": list(group.protocol_ids),
            }
            for group in snapshot.groups
        ],
    }


_PROTOCOL_RUNTIME_PRIVATE_KEYS = {
    "_node_receipt",
    "caller_binding",
    "catalog_generation",
    "catalog_hash",
    "child_receipt",
    "execution_id",
    "invocation_id",
    "node_receipts",
    "protocol_invocation_id",
    "receipt",
    "receipt_id",
    "run_id",
    "tool_call_id",
}


def _protocol_business_value(value: Any) -> Any:
    if isinstance(value, dict):
        return {
            key: _protocol_business_value(item)
            for key, item in value.items()
            if key not in _PROTOCOL_RUNTIME_PRIVATE_KEYS
            and not key.endswith(("_sha256", "_hash", "_generation", "_receipt"))
        }
    if isinstance(value, list):
        return [_protocol_business_value(item) for item in value]
    return value


def _protocol_step_model_dump(step: Any) -> dict[str, Any]:
    projected: dict[str, Any] = {
        "title": step.title,
        "status": step.outcome.value,
    }
    try:
        decoded = json.loads(step.message)
    except (TypeError, ValueError):
        decoded = None
    if decoded is not None:
        business_output = _protocol_business_value(decoded)
        if business_output not in ({}, [], None, ""):
            projected["output"] = business_output
    elif step.message.strip():
        projected["message"] = step.message
    return projected


def _protocol_runtime_model_dump(result: Any) -> dict[str, Any]:
    return {
        "protocol_id": result.protocol_id,
        "protocol_name": result.protocol_name,
        "status": result.status.value,
        "message": result.message,
        "steps": [_protocol_step_model_dump(step) for step in result.steps],
    }


class _SwitchWorkModeHandler:
    def __init__(self, persona_store: PersonaStateStore) -> None:
        self._persona_store = persona_store

    def execute(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        previous = context.work_mode.definition
        selected = self._persona_store.switch_work_mode(
            context.work_mode_scope_key,
            int(arguments["mode_id"]),
            source=WorkModeSelectionSource.LLM_ACTION,
        )
        return {
            "previous_mode": {
                "mode_id": previous.mode_id,
                "title": previous.title,
            },
            "current_mode": {
                "mode_id": selected.definition.mode_id,
                "title": selected.definition.title,
            },
            "effective_next_invocation": True,
        }


_DISCOVERY_CARD_LIMIT = 8


def _short_discovery_description(description: str) -> str:
    return " ".join(description.split())[:512]


class _ListCapabilitiesHandler:
    def __init__(self, protocol_service: AbilityProtocolService | None = None) -> None:
        self._protocol_service = protocol_service

    def execute(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        query = str(arguments.get("query", "")).strip().casefold()
        limit = min(_DISCOVERY_CARD_LIMIT, max(1, int(arguments.get("limit", _DISCOVERY_CARD_LIMIT))))
        if not query:
            roots = [item for item in context.catalog_snapshot.disclosure_packages if item.parent_package_id is None]
            return {
                "cards": [
                    {
                        "target_kind": "behavior_node",
                        "target_id": item.package_id,
                        "display_name": item.display_name,
                        "description": _short_discovery_description(item.description),
                        "guide": package_operation_guide(item.package_id),
                    }
                    for item in roots[:limit]
                ],
                "truncated": len(roots) > limit,
            }
        cards: list[tuple[int, str, dict[str, Any]]] = []
        for item in context.catalog_snapshot.disclosure_capabilities:
            if item.exposure_mode != CapabilityExposureMode.DISCOVERABLE:
                continue
            if item.foundational:
                continue
            haystack = " ".join(
                (
                    item.capability_id,
                    item.llm_name,
                    item.description,
                    *context.catalog_snapshot.disclosure_behavior_path(item),
                )
            ).casefold()
            score = 3 if query in haystack else sum(
                1 for token in query.split() if token in haystack
            )
            if score:
                cards.append(
                    (
                        -score,
                        item.capability_id,
                        {
                            "target_kind": CapabilityTargetKind.TOOL.value,
                            "target_id": item.capability_id,
                            "display_name": capability_display_name(item),
                            "description": _short_discovery_description(item.description),
                            "behavior_path": list(context.catalog_snapshot.disclosure_behavior_path(item)),
                            "side_effect": item.side_effect.value,
                            "guide": capability_operation_guide(item.capability_id),
                        },
                    )
                )
        service = self._protocol_service
        if service is not None:
            snapshot = service.snapshot(include_on_request=True)
            for item in snapshot.protocols:
                haystack = " ".join(
                    (
                        item.protocol_id,
                        item.protocol_name,
                        item.description,
                        "ability protocol sequence protocol 能力协议 序轨协议",
                    )
                ).casefold()
                score = 3 if query in haystack else sum(
                    1 for token in query.split() if token in haystack
                )
                if score:
                    cards.append(
                        (
                            -score,
                            item.protocol_id,
                            {
                                "target_kind": CapabilityTargetKind.ABILITY_PROTOCOL.value,
                                "target_id": item.protocol_id,
                                "display_name": item.protocol_name,
                                "description": _short_discovery_description(item.description),
                                "guide": (
                                    "这是北辰序轨协议注册表中的能力协议，不是易辰框架工具；"
                                    "需要完整定义时，用 beichen_describe_capability 并指定 "
                                    "target_kind=ability_protocol。"
                                ),
                                "side_effect": "external",
                            },
                        )
                    )
        cards.sort(key=lambda item: (item[0], item[1]))
        selected = [item[2] for item in cards[:limit]]
        return {
            "cards": selected,
            "truncated": len(cards) > len(selected),
        }


class _DescribeCapabilityHandler:
    def __init__(
        self,
        protocol_service: AbilityProtocolService | None = None,
        disclosure_repository: CapabilityDisclosureRepository | None = None,
        scoped_disclosure: ScopedDefinitionDisclosure | None = None,
    ) -> None:
        self._protocol_service = protocol_service
        self._disclosure_repository = disclosure_repository
        self._scoped_disclosure = scoped_disclosure

    def execute(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        name = str(arguments["name"])
        target_kind = CapabilityTargetKind(
            arguments.get("target_kind", CapabilityTargetKind.TOOL.value)
        )
        if target_kind == CapabilityTargetKind.ABILITY_PROTOCOL:
            service = self._protocol_service
            if service is None:
                raise HubRuntimeError(
                    HUB_CAPABILITY_UNKNOWN,
                    "The ability protocol registry is not available.",
                )
            protocol = service.get(name)
            protocol_definition = _protocol_model_dump(protocol)
            exact_pin = getattr(service, "pin", None)
            protocol_pin = exact_pin(protocol) if callable(exact_pin) else None
            if protocol_pin is not None:
                protocol_definition["content_pin"] = protocol_pin.model_dump(mode="json")
            payload = {
                "target_kind": target_kind.value,
                "target_id": protocol.protocol_id,
                "definition": protocol_definition,
                "operation_guide": (
                    "这是北辰序轨能力协议；先阅读当前定义与精确内容版本，再按正常协议入口调用。"
                    "awaiting_child 仅表示实际子任务受理，必须用原 invocation 续办，不能当业务完成。"
                ),
                "effect_summary": "unknown_or_effectful",
                "authorization": "required_fail_closed",
            }
            _require_complete_definition_budget(payload, protocol_id=protocol.protocol_id)
            repository = self._disclosure_repository
            if repository is not None:
                repository.issue_protocol_receipt(
                    protocol_id=protocol.protocol_id,
                    protocol_pin=protocol_pin,
                    catalog_generation=context.catalog_snapshot.generation,
                    catalog_hash=context.catalog_snapshot.catalog_hash,
                    work_mode=context.work_mode,
                    control_mode=context.control_mode,
                    run_id=context.run_id,
                    invocation_id=context.invocation_id,
                    logical_work_thread=context.logical_work_thread,
                )
            return payload
        definition = next(
            (
                item
                for item in context.catalog_snapshot.capabilities
                if item.capability_id == name or item.llm_name == name
            ),
            None,
        )
        if definition is None:
            raise HubRuntimeError(
                HUB_CAPABILITY_UNKNOWN,
                "The capability is not visible in the current work mode.",
            )
        contextual_allowed = False
        root_event = context.root_event
        if (
            definition.exposure_mode == CapabilityExposureMode.CONTEXTUAL
            and root_event is not None
            and root_event.event_id == context.event_id
            and root_event.source == context.source
            and root_event.actor == context.actor
            and root_event.session == context.session
            and not context.is_cancelled()
        ):
            contextual_allowed = contextual_definition_allowed(
                self._scoped_disclosure, definition=definition,
                run_id=context.run_id, root_event=root_event,
            )
        if definition.exposure_mode != CapabilityExposureMode.DISCOVERABLE and not contextual_allowed:
            raise HubRuntimeError(
                HUB_CAPABILITY_UNKNOWN,
                "The capability is not discoverable in the current context.",
            )
        payload = {
            "target_kind": target_kind.value,
            "target_id": definition.capability_id,
            "definition": definition.model_dump(mode="json"),
            "content_pin": {"ref_id": definition.capability_id, "definition_hash": definition.definition_hash},
            "operation_guide": capability_operation_guide(definition.capability_id),
        }
        _require_complete_definition_budget(payload)
        repository = self._disclosure_repository
        if repository is not None:
            repository.issue_definition_receipt(
                definition=definition,
                catalog_generation=context.catalog_snapshot.generation,
                catalog_hash=context.catalog_snapshot.catalog_hash,
                work_mode=context.work_mode,
                control_mode=context.control_mode,
                run_id=context.run_id,
                invocation_id=context.invocation_id,
                logical_work_thread=context.logical_work_thread,
            )
        return payload


class _RequestInputHandler:
    def execute(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        del context
        return {
            "outcome": "input_requested",
            "prompt": str(arguments["prompt"]),
            "expected_format": arguments.get("expected_format"),
            **({"options": [option.strip() for option in arguments["options"]]} if arguments.get("options") else {}),
        }


class _ListAbilityProtocolsHandler:
    def __init__(self, service: AbilityProtocolService) -> None:
        self._service = service

    def execute(self, arguments, context) -> Any:
        del context
        include_on_request = bool(
            arguments.get("include_on_request", False)
        )
        snapshot = self._service.snapshot(
            include_on_request=include_on_request
        )
        return _protocol_snapshot_model_dump(snapshot)


def _require_complete_definition_budget(
    output: dict[str, Any], *, protocol_id: str | None = None,
) -> None:
    if protocol_id in STANDARD_GUIDE_IDS:
        try:
            require_guidance_output_budget(output)
        except GuidanceReadError as exc:
            raise HubRuntimeError(
                exc.code,
                "The full standard guide exceeds the output budget; use beichen_sequence_read_guide with a specific purpose.",
                details=exc.details,
            ) from exc
        return
    actual = guidance_output_size_bytes(output)
    limit = COMPLETE_CAPABILITY_DEFINITION_MAX_BYTES
    if actual > limit:
        raise HubRuntimeError(
            HUB_CAPABILITY_RESULT_TOO_LARGE,
            "The complete definition exceeds the model output budget. No partial definition or D2 receipt was returned.",
            details={"output_bytes": actual, "limit_bytes": limit},
        )


class _ReadStandardGuidanceHandler:
    def __init__(self) -> None:
        self._reader = StandardGuidanceReader()

    def execute(self, arguments, context) -> Any:
        surface = None
        if context is not None and context.monitoring_parent_invocation_id is None:
            trigger = context.trigger_event
            if native_expression_reply_supported(
                context.root_event, target=trigger.reply_target if trigger is not None else None,
            ):
                surface = "local"
            elif shared_expression_reply_supported(context.root_event, trigger, run_id=context.run_id):
                surface = "shared"
        return self._reader.read(
            arguments["guide_id"], arguments.get("purpose"),
            expression_surface=surface,
        )


class _DescribeAbilityProtocolHandler:
    def __init__(self, service: AbilityProtocolService) -> None:
        self._service = service

    def execute(self, arguments, context) -> Any:
        del context
        protocol = self._service.get(str(arguments["protocol_id"]))
        output = _protocol_model_dump(protocol)
        _require_complete_definition_budget(output, protocol_id=protocol.protocol_id)
        return output


class _RunAbilityProtocolHandler:
    def __init__(
        self,
        service: AbilityProtocolRuntimeService,
    ) -> None:
        self._service = service

    def execute(self, arguments, context) -> Any:
        protocol_id = str(arguments["protocol_id"])
        initial_context = arguments.get("input")
        caller_binding: dict[str, Any] = {
            "kind": "capability_execution",
            "run_id": str(context.run_id),
            "invocation_id": str(context.invocation_id),
            "event_id": str(context.event_id),
            "runtime_generation": context.runtime_generation,
        }
        if context.logical_work_thread is not None:
            caller_binding.update(
                {
                    "logical_work_thread_id": str(
                        context.logical_work_thread.thread_id
                    ),
                    "logical_work_thread_generation": (
                        context.logical_work_thread.generation
                    ),
                }
            )
        if "resume_invocation_id" in arguments:
            result = self._service.resume(arguments["resume_invocation_id"], owner_context=context,
                                          cancellation_check=context.is_cancelled,
                                          expected_protocol_id=protocol_id)
        else:
            run_options: dict[str, Any] = {}
            if context.execution_caller_binding().origin_kind == ToolExecutionOriginKind.MODEL:
                grant = (context.invocation_grants or {}).get("beichen_sequence_run_protocol")
                projection = grant.invocation_projection if grant is not None else None
                target = next(
                    (item for item in projection.protocol_targets if item.protocol_id == protocol_id),
                    None,
                ) if isinstance(projection, CapabilityProtocolInvocationProjection) else None
                if target is None or target.protocol_pin is None:
                    raise HubRuntimeError(
                        HUB_CAPABILITY_CATALOG_MISMATCH,
                        "A new public protocol call requires its exact disclosed content pin; disclose the protocol again.",
                    )
                run_options["expected_current_pin"] = target.protocol_pin
            result = self._service.run(
                protocol_id,
                initial_context=(dict(initial_context) if isinstance(initial_context, dict) else None),
                cancellation_check=context.is_cancelled,
                owner_context=context,
                caller_binding=caller_binding,
                **run_options,
            )
        full_payload = result.model_dump(mode="json")
        payload = _protocol_runtime_model_dump(result)
        payload.update(protocol_invocation_id=str(result.invocation_id), protocol_version=result.protocol_version,
                       reason_code=result.reason_code)
        if result.status == ProtocolRuntimeStatus.COMPLETED:
            payload["output"] = result.output
        if result.status in {
            ProtocolRuntimeStatus.UNCERTAIN,
            ProtocolRuntimeStatus.CANCELLED_PARTIAL,
        }:
            raise HubRuntimeError(
                HUB_CAPABILITY_EXECUTION_UNCERTAIN,
                result.message,
                details={"protocol_result": payload},
            )
        if result.status not in {ProtocolRuntimeStatus.COMPLETED, ProtocolRuntimeStatus.AWAITING_CHILD}:
            raise HubRuntimeError(
                HUB_SEQUENCE_PROTOCOL_RUNTIME_INVALID,
                result.message,
                details={"protocol_result": payload},
            )
        if result.invocation_id is None:
            raise HubRuntimeError(
                HUB_SEQUENCE_PROTOCOL_RUNTIME_INVALID,
                "The completed ability protocol lacks its invocation identity.",
                details={"protocol_result": payload},
            )
        effect_receipt = ToolEffectReceipt(
            receipt_id=f"sequence_protocol:{result.invocation_id}",
            owner_id="beichen.sequence_protocol",
            effect_identity=(
                f"protocol:{result.protocol_id}:invocation:{result.invocation_id}"
            ),
            committed_at=utc_now(),
            result_ref=f"sequence_journal.invocation:{result.invocation_id}",
            result_hash=canonical_json_hash(full_payload),
        )
        response_attachments = full_payload.get("response_attachments", [])
        if response_attachments:
            payload["_response_attachments"] = response_attachments
        return CapabilityHandlerResult(
            output=payload,
            effect_receipt=effect_receipt,
            protocol_continuation=(self._service.issue_continuation(result, owner_context=context)
                                   if result.status == ProtocolRuntimeStatus.AWAITING_CHILD else None),
        )


class _CreateScheduleHandler:
    def __init__(self, service: ScheduleCapabilityService) -> None:
        self._service = service

    def execute(self, arguments, context) -> Any:
        return _schedule_summary(self._service.create(arguments, context))

    def evaluate(self, request, definition, context):
        if "registered_permissions" not in request.arguments:
            return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.ALLOW)
        return self._service.evaluate_creation(request, context)


class _ListSchedulesHandler:
    def __init__(self, service: ScheduleCapabilityService) -> None:
        self._service = service

    def execute(self, arguments, context) -> Any:
        del context
        tasks = self._service.list(limit=int(arguments.get("limit", 100)))
        latest = self._service.latest_occurrences([task.schedule_id for task in tasks])
        return {
            "schedules": [
                {
                    **_schedule_summary(task),
                    "last_result": _schedule_result(latest.get(task.schedule_id)),
                }
                for task in tasks
            ]
        }


class _CancelScheduleHandler:
    def __init__(self, service: ScheduleCapabilityService) -> None:
        self._service = service

    def execute(self, arguments, context) -> Any:
        del context
        return _schedule_summary(
            self._service.cancel(
                cast(ScheduleId, str(arguments["schedule_id"]))
            )
        )


class _UpdateScheduleHandler:
    def __init__(self, service: ScheduleCapabilityService) -> None:
        self._service = service

    def execute(self, arguments, context) -> Any:
        del context
        schedule_id = cast(ScheduleId, str(arguments["schedule_id"]))
        updates = dict(arguments)
        updates.pop("schedule_id", None)
        return _schedule_summary(self._service.update(schedule_id, updates))


class _DeleteScheduleHandler:
    def __init__(self, service: ScheduleCapabilityService) -> None:
        self._service = service

    def execute(self, arguments, context) -> Any:
        del context
        return _schedule_summary(
            self._service.delete(
                cast(ScheduleId, str(arguments["schedule_id"]))
            )
        )


class _ListWaitingAgentTasksHandler:
    def __init__(self, service: AgentTaskCapabilityService) -> None:
        self._service = service

    def execute(self, arguments, context) -> Any:
        del context
        return {
            "tasks": [
                _agent_task_summary(task)
                for task in self._service.list_waiting_tasks(
                    limit=int(arguments.get("limit", 64))
                )
            ]
        }


class _AdjustAgentTaskWaitHandler:
    def __init__(self, service: AgentTaskCapabilityService) -> None:
        self._service = service

    def execute(self, arguments, context) -> Any:
        del context
        task_id = str(arguments["task_id"])
        seconds = int(arguments["seconds"])
        if arguments["mode"] == "set":
            change = self._service.set_wait(task_id, seconds=seconds)
        else:
            change = self._service.extend_wait(task_id, seconds=seconds)
        return {
            "task": _agent_task_summary(change.task),
            "previous_deadline_at": change.previous_deadline_at.isoformat(),
            "deadline_at": change.deadline_at.isoformat(),
        }


class _CancelAgentTaskWaitHandler:
    def __init__(self, service: AgentTaskCapabilityService) -> None:
        self._service = service

    def execute(self, arguments, context) -> Any:
        del context
        task_id = str(arguments["task_id"])
        task = self._service.get_task(task_id)
        if task is not None and getattr(task, "task_kind", None) == "workbench_task":
            raise HubRuntimeError(
                "beichen.workbench_task_cancel_requires_gateway",
                "Cancel this task through the disclosed YiChen Workbench task-cancel tool.",
            )
        return _agent_task_summary(
            self._service.cancel_task(task_id)
        )


def _agent_task_summary(task: Any) -> dict[str, Any]:
    status = getattr(task, "status", None)
    return {
        "task_id": str(task.task_id),
        "task_name": str(task.task_name),
        "status": str(getattr(status, "value", status)),
        "created_at": task.created_at.isoformat(),
        "deadline_at": task.deadline_at.isoformat(),
        "deadline_updated_at": task.deadline_updated_at.isoformat(),
        "finished_at": (
            task.finished_at.isoformat()
            if getattr(task, "finished_at", None) is not None
            else None
        ),
    }


def _schedule_result(occurrence: "ScheduleOccurrence | None") -> dict[str, Any] | None:
    if occurrence is None:
        return None
    # A one-shot plan can be exhausted before a Run is admitted. Only expose
    # the outcome, never a tool's raw receipt, arguments or free-form summary.
    result = {
        "scheduled_for": occurrence.scheduled_for.isoformat(),
        "status": occurrence.status.value,
        "run_id": occurrence.run_id,
        "run_status": occurrence.run_status.value if occurrence.run_status else None,
    }
    receipt_status = (occurrence.receipt or {}).get("status")
    if receipt_status in ("effect_unknown", "blocked"):
        result["receipt_status"] = receipt_status
    return result


def _schedule_summary(task: "ScheduledTask") -> dict[str, Any]:
    calendar_rule = task.calendar_rule
    if hasattr(calendar_rule, "model_dump"):
        calendar_rule = calendar_rule.model_dump(mode="json")
    return {
        "schedule_id": task.schedule_id,
        "title": task.title,
        "name_zh": task.name_zh or task.title,
        "name_en": task.name_en,
        "kind": task.kind.value,
        "status": task.status.value,
        "next_fire_at": task.next_fire_at.isoformat(),
        "run_at": task.run_at.isoformat() if task.run_at is not None else None,
        "interval_seconds": task.interval_seconds,
        "calendar_rule": calendar_rule,
        "execution_mode": task.execution_mode.value,
        "make_up": task.make_up,
        "make_up_instructions": task.make_up_instructions,
        "planner": {
            "id": task.planner,
            "display_name": task.planner_display_name,
        },
        "goal": task.goal,
        "notify_beichen": task.notify_beichen,
        "notification_prompt": task.notification_prompt,
        "last_run_id": task.last_run_id,
        "pending_coalesced": task.pending_coalesced,
        **({"registered_permissions": list(task.registered_authority.permissions)}
           if task.registered_authority is not None else {}),
    }


class _ExplorePackageHandler:
    def execute(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        snapshot = context.catalog_snapshot
        requested = arguments.get("package_id")
        children = [item for item in snapshot.disclosure_packages if item.parent_package_id == requested]
        tools = [item for item in snapshot.disclosure_capabilities
                 if item.exposure_mode == CapabilityExposureMode.DISCOVERABLE
                 and snapshot.disclosure_package_id(item) == requested]
        if requested is None:
            return {
                "direct_tools": [
                    {
                        "llm_name": item.llm_name,
                        "capability_id": item.capability_id,
                        "description": _short_discovery_description(item.description),
                        "guide": capability_operation_guide(item.capability_id),
                    }
                    for item in tools[:_DISCOVERY_CARD_LIMIT]
                ],
                "packages": [
                    {
                        "package_id": package.package_id,
                        "display_name": package.display_name,
                        "description": _short_discovery_description(package.description),
                        "guide": package_operation_guide(package.package_id),
                    }
                    for package in children[:_DISCOVERY_CARD_LIMIT]
                ],
                "truncated": max(len(children), len(tools)) > _DISCOVERY_CARD_LIMIT,
            }
        package = next(
            (
                item
                for item in snapshot.disclosure_packages
                if item.package_id == requested
            ),
            None,
        )
        if package is None:
            raise HubRuntimeError(
                HUB_CAPABILITY_UNKNOWN,
                f"Unknown capability package: {requested}",
            )
        # Reserve a card for direct tools when a node also has many children.
        shown_children = children[:_DISCOVERY_CARD_LIMIT - bool(tools)]
        shown_tools = tools[:_DISCOVERY_CARD_LIMIT - len(shown_children)]
        return {
            "package_id": package.package_id,
            "display_name": package.display_name,
            "description": _short_discovery_description(package.description),
            "guide": package_operation_guide(package.package_id),
            "parent_package_id": package.parent_package_id,
            "packages": [
                {
                    "package_id": child.package_id,
                    "display_name": child.display_name,
                    "description": _short_discovery_description(child.description),
                    "guide": package_operation_guide(child.package_id),
                }
                for child in shown_children
            ],
            "tools": [
                {
                    "llm_name": item.llm_name,
                    "capability_id": item.capability_id,
                    "display_name": capability_display_name(item),
                    "description": _short_discovery_description(item.description),
                    "behavior_path": list(snapshot.disclosure_behavior_path(item)),
                    "side_effect": item.side_effect.value,
                    "guide": capability_operation_guide(item.capability_id),
                }
                for item in shown_tools
            ],
            "truncated": len(children) + len(tools) > _DISCOVERY_CARD_LIMIT,
        }


class FoundationCapabilityProvider:
    provider_id = "beichen.foundation"

    def __init__(
        self,
        persona_store: PersonaStateStore,
        schedule_service: ScheduleCapabilityService | None = None,
        ability_protocol_service: AbilityProtocolService | None = None,
        ability_protocol_runtime: AbilityProtocolRuntimeService | None = None,
        disclosure_repository: CapabilityDisclosureRepository | None = None,
        agent_task_service: AgentTaskCapabilityService | None = None,
        ability_protocol_author: ProtocolCompositionAuthor | None = None,
        scoped_disclosure: ScopedDefinitionDisclosure | None = None,
        tool_package_author: Any = None,
    ) -> None:
        self._persona_store = persona_store
        self._schedule_service = schedule_service
        self._ability_protocol_service = ability_protocol_service
        self._ability_protocol_runtime = ability_protocol_runtime
        self._disclosure_repository = disclosure_repository
        self._agent_task_service = agent_task_service
        self._ability_protocol_author = ability_protocol_author
        self._scoped_disclosure = scoped_disclosure
        self._tool_package_author = tool_package_author

    def load(self) -> tuple[CapabilityRegistration, ...]:
        registrations = [
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.explore.package",
                    llm_name="beichen_explore_package",
                    description=(
                        "展开我的能力树中的一个精确节点。只返回最多八张 D1 短卡，"
                        "不返回成员 JSON Schema；不传 package_id 返回八个行为域。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "package_id": {
                                "type": ["string", "null"],
                            },
                        },
                        "required": [],
                        "additionalProperties": False,
                    },
                    side_effect=CapabilitySideEffect.READ,
                    foundational=True,
                ),
                handler=_ExplorePackageHandler(),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.request_input",
                    llm_name="beichen_request_input",
                    description=(
                        "可交互任务只核对有望补足当前缺口的可信来源，已有合用证据直接复用；"
                        "仍缺只有用户能提供的必要信息时才调用。已有记账且有需保留的新进展才先更新；"
                        "不要为了等待而查写记账。本工具必须是该次模型输出唯一的工具调用；"
                        "它暂停当前 Run，补充后沿同一 Run 和逻辑线程恢复，不以最终回复代替。"
                        "不得索取密码、token 或其他认证秘密。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "prompt": {
                                "type": "string",
                                "minLength": 1,
                                "maxLength": 8192,
                            },
                            "expected_format": {
                                "type": ["object", "null"],
                            },
                            "options": {
                                "type": "array", "maxItems": 3,
                                "items": {"type": "string", "minLength": 1, "maxLength": 240, "pattern": "\\S"},
                                "description": "Distinct concrete choices when useful; people may also write their own answer.",
                            },
                        },
                        "required": ["prompt"],
                        "additionalProperties": False,
                    },
                    output_schema={
                        "type": "object",
                        "properties": {
                            "outcome": {
                                "type": "string",
                                "const": "input_requested",
                            },
                            "prompt": {"type": "string"},
                            "expected_format": {
                                "type": ["object", "null"],
                            },
                            "options": {"type": "array", "items": {"type": "string"}},
                        },
                        "required": [
                            "outcome",
                            "prompt",
                            "expected_format",
                        ],
                        "additionalProperties": False,
                    },
                    foundational=True,
                    failure_policy=CapabilityFailurePolicy.STOP,
                ),
                handler=_RequestInputHandler(),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.switch_work_mode",
                    llm_name="beichen_switch_work_mode",
                    description=(
                        "切换同一主人格下的工作模式。切换在下一次模型调用"
                        "重新装配提示词和能力目录时完全生效。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "mode_id": {
                                "type": "integer",
                                "minimum": 1,
                            }
                        },
                        "required": ["mode_id"],
                        "additionalProperties": False,
                    },
                    output_schema={
                        "type": "object",
                        "properties": {
                            "previous_mode": {"type": "object"},
                            "current_mode": {"type": "object"},
                            "effective_next_invocation": {
                                "type": "boolean"
                            },
                        },
                        "required": [
                            "previous_mode",
                            "current_mode",
                            "effective_next_invocation",
                        ],
                        "additionalProperties": False,
                    },
                    foundational=True,
                    side_effect=CapabilitySideEffect.WRITE,
                    failure_policy=CapabilityFailurePolicy.STOP,
                ),
                handler=_SwitchWorkModeHandler(self._persona_store),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.list_capabilities",
                    llm_name="beichen_list_capabilities",
                    description=(
                        "按行为意图搜索我的工具与能力协议，最多返回八张 D1 短卡；"
                        "用于记忆、当前工作、工具证据、治理、系统状态及其对账。"
                        "不传 query 时返回八个行为域，不返回全量 ID 或 Schema。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "query": {
                                "type": "string",
                                "maxLength": 256,
                            },
                            "limit": {
                                "type": "integer",
                                "minimum": 1,
                                "maximum": 8,
                            },
                        },
                        "additionalProperties": False,
                    },
                    output_schema={
                        "type": "object",
                        "properties": {
                            "cards": {
                                "type": "array",
                                "items": {"type": "object"},
                                "maxItems": 8,
                            },
                            "truncated": {"type": "boolean"},
                        },
                        "required": [
                            "cards",
                            "truncated",
                        ],
                        "additionalProperties": False,
                    },
                    foundational=True,
                ),
                handler=_ListCapabilitiesHandler(self._ability_protocol_service),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.describe_capability",
                    llm_name="beichen_describe_capability",
                    description=(
                        "精确读取我的一个工具或能力协议的当前完整定义；"
                        "不展开相邻条目。宿主会自行绑定该定义。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "name": {
                                "type": "string",
                                "minLength": 1,
                            },
                            "target_kind": {
                                "type": "string",
                                "enum": ["tool", "ability_protocol"],
                            },
                        },
                        "required": ["name"],
                        "additionalProperties": False,
                    },
                    output_schema={
                        "type": "object",
                        "properties": {
                            "content_pin": {
                                "type": "object",
                                "properties": {
                                    "ref_id": {"type": "string"},
                                    "definition_hash": {"type": "string", "pattern": "^[0-9a-f]{64}$"},
                                },
                                "required": ["ref_id", "definition_hash"],
                                "additionalProperties": False,
                            },
                        },
                    },
                    foundational=True,
                ),
                handler=_DescribeCapabilityHandler(
                    self._ability_protocol_service,
                    self._disclosure_repository,
                    self._scoped_disclosure,
                ),
            ),
        ]
        if self._ability_protocol_service is not None:
            registrations.extend(self._sequence_registrations())
        if self._ability_protocol_author is not None:
            registrations.extend(self._sequence_author_registrations())
        if self._tool_package_author is not None:
            from .tool_package_provider import tool_package_registrations
            registrations.extend(tool_package_registrations(self._tool_package_author))
        if self._schedule_service is not None:
            registrations.extend(self._schedule_registrations())
        if self._agent_task_service is not None:
            registrations.extend(self._agent_task_registrations())
        return tuple(registrations)

    def _sequence_registrations(
        self,
    ) -> list[CapabilityRegistration]:
        service = self._ability_protocol_service
        if service is None:
            return []
        object_output = {"type": "object"}
        return [
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.sequence.list_protocols",
                    llm_name="beichen_sequence_list_protocols",
                    description=(
                        "列出已注册的序轨能力协议；默认仅核心协议，"
                        "include_on_request=true 时包含按需协议。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "include_on_request": {"type": "boolean"}
                        },
                        "additionalProperties": False,
                    },
                    output_schema=object_output,
                    strict=False,
                    foundational=True,
                    side_effect=CapabilitySideEffect.READ,
                ),
                handler=_ListAbilityProtocolsHandler(service),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.sequence.describe_protocol",
                    llm_name="beichen_sequence_describe_protocol",
                    description=(
                        "读取一个已注册序轨能力协议的完整静态定义。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "protocol_id": {
                                "type": "string",
                                "minLength": 1,
                                "maxLength": 256,
                            }
                        },
                        "required": ["protocol_id"],
                        "additionalProperties": False,
                    },
                    output_schema=object_output,
                    strict=False,
                    foundational=True,
                    side_effect=CapabilitySideEffect.READ,
                ),
                handler=_DescribeAbilityProtocolHandler(service),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.sequence.read_guide",
                    llm_name="beichen_sequence_read_guide",
                    description=(
                        "只读三标准指南的短目录或指定完整目的块；"
                        "已知目的可直达，未知目的返回短目录。"
                        "不执行协议、不安装登记、不签发完整协议披露回执。"
                    ),
                    input_schema=standard_guidance_read_input_schema(),
                    output_schema=standard_guidance_read_output_schema(),
                    strict=False,
                    foundational=True,
                    side_effect=CapabilitySideEffect.READ,
                ),
                handler=_ReadStandardGuidanceHandler(),
            ),
            *(
                [
                    CapabilityRegistration(
                        definition=CapabilityDefinition(
                            capability_id="beichen.sequence.run_protocol",
                            llm_name="beichen_sequence_run_protocol",
                            description=(
                                "通过当前协议运行时执行已注册的序轨能力协议，返回"
                                " completed 或实际 awaiting_child；后者用原 resume_invocation_id 续办，"
                                "不是业务完成。不绕过工具披露、当前权限或精确版本。"
                            ),
                            input_schema={
                                "type": "object",
                                "properties": {
                                    "protocol_id": {
                                        "type": "string",
                                        "minLength": 1,
                                        "maxLength": 256,
                                    },
                                    "input": {
                                        "type": "object",
                                        "description": (
                                            "协议输入，如提示词、后端 URL 和生成参数。"
                                        ),
                                    },
                                    "resume_invocation_id": {"type": "string", "minLength": 1, "maxLength": 256},
                                },
                                "required": ["protocol_id"],
                                "additionalProperties": False,
                                "not": {"required": ["input", "resume_invocation_id"]},
                            },
                            output_schema=object_output,
                            strict=False,
                            foundational=True,
                            side_effect=CapabilitySideEffect.READ,
                            # SCRIPT nodes may use the published 180s ceiling;
                            # keep the parent effect journal alive through the
                            # child deadline and protocol finalization.
                            timeout_seconds=195.0,
                        ),
                        handler=_RunAbilityProtocolHandler(
                            self._ability_protocol_runtime,
                        ),
                    )
                ]
                if self._ability_protocol_runtime is not None
                else []
            ),
        ]

    def _sequence_author_registrations(self) -> list[CapabilityRegistration]:
        author = self._ability_protocol_author
        candidate_schema = {"type": "string", "minLength": 1, "maxLength": 256}
        registrations = []
        for action, description in (
            ("create", "建立标准序轨不可执行候选。提交结构化 definition；TOOL/SCRIPT/MCP/SKILL/PROTOCOL 需真实已装 owner、精确引用与声明的参数/连边，CONDITION/OUTPUT 走原图校验。创建不授予运行权限。"),
            ("validate", "按当前注册表与披露校验宿主候选的结构、图和工具引用。candidate_id 必须使用创建工具的返回值；不产生执行权限。"),
            ("register", "登记已校验标准工具组合到持久序轨注册表。首次 expected_revision=null；更新先读当前修订并使用新版本，不覆盖已登记版本。节点执行仍由原工具owner检查当前硬权限。"),
            ("inspect", "读取本作者已接纳协议的真实当前修订、活动状态、原候选和内容 pin。可明确指定历史 version；只读记录不是运行授权或完整执行披露。"),
            ("unregister", "按 inspect 返回的当前修订撤回本作者协议，停止新 invocation。原已接纳等待中的同一 invocation 可凭原 journal/caller/pin 继续，尚未接纳子调用仍拒绝；历史和候选保留。"),
        ):
            protocol_schema = AbilityProtocol.model_json_schema()
            definitions = protocol_schema.pop("$defs", {})
            properties = ({"definition": protocol_schema}
                          if action == "create" else {"protocol_id": candidate_schema}
                          if action in {"inspect", "unregister"} else {"candidate_id": candidate_schema})
            if action == "register":
                properties["expected_revision"] = {"type": ["integer", "null"], "minimum": 1}
            elif action == "unregister":
                properties["expected_revision"] = {"type": "integer", "minimum": 1}
            elif action == "inspect":
                properties["version"] = {"type": "string", "minLength": 1, "maxLength": 64}
            required = (["definition"] if action == "create" else ["protocol_id", "expected_revision"]
                        if action == "unregister" else ["protocol_id"] if action == "inspect" else ["candidate_id"])
            registrations.append(CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id=f"beichen.sequence.{action}_protocol",
                    llm_name=f"beichen_sequence_{action}_protocol", description=description,
                    input_schema={"type": "object", "properties": properties,
                                  "required": required, "additionalProperties": False,
                                  **({"$defs": definitions} if action == "create" else {})},
                    output_schema={"type": "object"}, strict=False,
                    side_effect=(CapabilitySideEffect.READ if action in {"validate", "inspect"} else CapabilitySideEffect.WRITE),
                    canonical_action_ref=(None if action in {"validate", "inspect"} else "workspace.write"),
                ), handler=ProtocolAuthorHandler(author, action),
            ))
        return registrations

    def _agent_task_registrations(
        self,
    ) -> list[CapabilityRegistration]:
        service = self._agent_task_service
        if service is None:
            return []
        task_schema = {
            "type": "object",
            "properties": {
                "task_id": {"type": "string", "minLength": 1, "maxLength": 128},
                "task_name": {"type": "string", "minLength": 1, "maxLength": 10},
                "status": {"type": "string"},
                "created_at": {"type": "string"},
                "deadline_at": {"type": "string"},
                "deadline_updated_at": {"type": "string"},
                "finished_at": {"type": ["string", "null"]},
            },
            "required": [
                "task_id",
                "task_name",
                "status",
                "created_at",
                "deadline_at",
                "deadline_updated_at",
                "finished_at",
            ],
            "additionalProperties": False,
        }
        deadline_change_schema = {
            "type": "object",
            "properties": {
                "task": task_schema,
                "previous_deadline_at": {"type": "string"},
                "deadline_at": {"type": "string"},
            },
            "required": ["task", "previous_deadline_at", "deadline_at"],
            "additionalProperties": False,
        }
        task_id_schema = {
            "type": "string",
            "minLength": 1,
            "maxLength": 128,
        }
        return [
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.agent_tasks.list_waiting",
                    llm_name="beichen_agent_tasks_list_waiting",
                    description=(
                        "列出北辰本地仍在等待回复的智能体任务，只返回任务 ID、"
                        "短名称和等待期限。它不是 Workbench、模型或真实智能体"
                        "状态查询。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "limit": {
                                "type": "integer",
                                "minimum": 1,
                                "maximum": 128,
                            }
                        },
                        "additionalProperties": False,
                    },
                    output_schema={
                        "type": "object",
                        "properties": {
                            "tasks": {"type": "array", "items": task_schema}
                        },
                        "required": ["tasks"],
                        "additionalProperties": False,
                    },
                    side_effect=CapabilitySideEffect.READ,
                ),
                handler=_ListWaitingAgentTasksHandler(service),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.agent_tasks.adjust_wait",
                    llm_name="beichen_agent_tasks_adjust_wait",
                    description=(
                        "调整一项北辰本地等待任务的期限。mode=set 从现在重新设置"
                        "等待秒数；mode=extend 在当前截止时间上追加秒数。只能操作"
                        "waiting 任务，不会取消、查询或修改 Workbench 的真实任务。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "task_id": task_id_schema,
                            "mode": {"type": "string", "enum": ["set", "extend"]},
                            "seconds": {"type": "integer", "minimum": 1},
                        },
                        "required": ["task_id", "mode", "seconds"],
                        "additionalProperties": False,
                    },
                    output_schema=deadline_change_schema,
                    side_effect=CapabilitySideEffect.ADMINISTRATIVE,
                    failure_policy=CapabilityFailurePolicy.STOP,
                ),
                handler=_AdjustAgentTaskWaitHandler(service),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.agent_tasks.cancel_wait",
                    llm_name="beichen_agent_tasks_cancel_wait",
                    description=(
                        "停止北辰继续等待一项本地智能体任务的反馈，并解除本地等待"
                        "状态。Workbench V2 任务不能在此提前终止，必须使用易辰注册表"
                        "披露的 task_cancel 工具请求取消并等待真实 cancelled 终态。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {"task_id": task_id_schema},
                        "required": ["task_id"],
                        "additionalProperties": False,
                    },
                    output_schema=task_schema,
                    side_effect=CapabilitySideEffect.ADMINISTRATIVE,
                    failure_policy=CapabilityFailurePolicy.STOP,
                ),
                handler=_CancelAgentTaskWaitHandler(service),
            ),
        ]

    def _schedule_registrations(
        self,
    ) -> list[CapabilityRegistration]:
        service = self._schedule_service
        if service is None:
            return []
        calendar_rule_schema = {
            "type": ["object", "null"],
            "properties": {
                "frequency": {
                    "type": "string",
                    "enum": ["daily", "weekly", "monthly", "yearly"],
                },
                "timezone": {"type": "string"},
                "local_time": {"type": "string"},
                "weekdays": {
                    "type": "array",
                    "items": {"type": "integer", "minimum": 0, "maximum": 6},
                    "maxItems": 7,
                },
                "weekday": {"type": ["integer", "null"], "minimum": 0, "maximum": 6},
                "day": {"type": ["integer", "null"], "minimum": 1, "maximum": 31},
                "month": {"type": ["integer", "null"], "minimum": 1, "maximum": 12},
            },
            "required": ["frequency"],
            "additionalProperties": False,
        }
        planner_schema = {
            "oneOf": [
                {"type": "string", "minLength": 1, "maxLength": 256},
                {
                    "type": "object",
                    "properties": {
                        "id": {"type": "string", "minLength": 1, "maxLength": 256},
                        "display_name": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": 256,
                        },
                    },
                    "required": ["id", "display_name"],
                    "additionalProperties": False,
                },
            ]
        }
        frozen_capability_call_schema = {
            "oneOf": [
                {"type": "null"},
                {
                    "type": "object",
                    "properties": {
                        "capability_id": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": 256,
                        },
                        "arguments": {"type": "object"},
                    },
                    "required": ["capability_id", "arguments"],
                    "additionalProperties": False,
                },
            ]
        }
        mutation_properties = {
            "name_zh": {"type": "string", "minLength": 1, "maxLength": 256},
            "name_en": {"type": "string", "minLength": 1, "maxLength": 256},
            # Compatibility for persisted callers; new calls use name_zh/name_en.
            "title": {"type": ["string", "null"], "minLength": 1, "maxLength": 256},
            "content": {"type": "string", "minLength": 1},
            "goal": {"type": "string", "maxLength": 8192},
            "kind": {
                "type": "string",
                "enum": ["once", "interval", "calendar"],
            },
            "execution_mode": {
                "type": "string",
                "enum": ["automation_script", "non_automation_script"],
            },
            "run_at": {"type": ["string", "null"]},
            "interval_seconds": {"type": ["integer", "null"], "minimum": 1},
            "first_run_at": {"type": ["string", "null"]},
            "calendar_rule": calendar_rule_schema,
            "make_up": {"type": "boolean"},
            "make_up_instructions": {"type": ["string", "null"], "maxLength": 8192},
            "planner": planner_schema,
            "notify_beichen": {"type": "boolean"},
            "notification_prompt": {"type": ["string", "null"], "maxLength": 8192},
            "script": frozen_capability_call_schema,
        }
        registered_permissions = {
            "type": "array", "items": {"enum": ["workspace.write"]},
            "minItems": 1, "maxItems": 1,
            "description": "仅在本机用户明确提出登记时请求；此字段本身不是批准。",
        }
        summary_schema = {
            "type": "object",
            "properties": {
                "schedule_id": {"type": "string"},
                "title": {"type": "string"},
                "name_zh": {"type": "string"},
                "name_en": {"type": "string"},
                "kind": {"type": "string"},
                "status": {"type": "string"},
                "next_fire_at": {"type": "string"},
                "run_at": {"type": ["string", "null"]},
                "interval_seconds": {"type": ["integer", "null"]},
                "calendar_rule": {"type": ["object", "null"]},
                "execution_mode": {"type": "string"},
                "make_up": {"type": "boolean"},
                "make_up_instructions": {"type": ["string", "null"]},
                "planner": {
                    "type": "object",
                    "properties": {
                        "id": {"type": "string"},
                        "display_name": {"type": "string"},
                    },
                    "required": ["id", "display_name"],
                    "additionalProperties": False,
                },
                "goal": {"type": "string"},
                "notify_beichen": {"type": "boolean"},
                "notification_prompt": {"type": ["string", "null"]},
                "last_run_id": {"type": ["string", "null"]},
                "pending_coalesced": {"type": "boolean"},
                "registered_permissions": registered_permissions,
            },
            "required": [
                "schedule_id",
                "title",
                "name_zh",
                "name_en",
                "kind",
                "status",
                "next_fire_at",
                "run_at",
                "interval_seconds",
                "calendar_rule",
                "execution_mode",
                "make_up",
                "make_up_instructions",
                "planner",
                "goal",
                "notify_beichen",
                "notification_prompt",
                "last_run_id",
                "pending_coalesced",
            ],
            "additionalProperties": False,
        }
        list_item_schema = {
            **summary_schema,
            "properties": {
                **summary_schema["properties"],
                "last_result": {
                    "type": ["object", "null"],
                    "properties": {
                        "scheduled_for": {"type": "string"},
                        "status": {"type": "string"},
                        "run_id": {"type": ["string", "null"]},
                        "run_status": {"type": ["string", "null"]},
                        "receipt_status": {"enum": ["effect_unknown", "blocked"]},
                    },
                    "required": ["scheduled_for", "status", "run_id", "run_status"],
                    "additionalProperties": False,
                },
            },
            "required": [*summary_schema["required"], "last_result"],
        }
        create_handler = _CreateScheduleHandler(service)
        return [
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.schedule.create",
                    llm_name="beichen_schedule_create",
                    canonical_action_ref="automation.manage",
                    description=(
                        "创建一个脱离当前工作的未来独立自由计划。当前工作内部的临时计时、"
                        "等待或临时脚本不要登记。自动化脚本会冻结一个已注册能力及其精确"
                        "参数，并在到期时不经过模型直接执行；非自动化"
                        "脚本会在到期时向北辰提交普通系统内部任务。显式日期必须真实存在并"
                        "带时区；循环规则也必须能产生真实日期。选择补做或通知时必须分别"
                        "填写本计划自己的补做说明或通知提示词。通知会形成第二次普通内部"
                        "复核，避免与任务正文设计成重复审核。申请规则："
                        + service.creation_policy_prompt()
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {**mutation_properties, "registered_permissions": registered_permissions},
                        "required": [
                            "name_zh",
                            "name_en",
                            "content",
                            "goal",
                            "kind",
                            "execution_mode",
                            "make_up",
                            "planner",
                            "notify_beichen",
                        ],
                        "additionalProperties": False,
                    },
                    output_schema=summary_schema,
                    foundational=True,
                    side_effect=CapabilitySideEffect.WRITE,
                    failure_policy=CapabilityFailurePolicy.STOP,
                ),
                handler=create_handler,
                guard=create_handler,
                manual_confirmation_only=True,
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.schedule.list",
                    llm_name="beichen_schedule_list",
                    description=(
                        "列出自由计划。status 只表示调度周期，仅 active 有下次触发。"
                        "最近执行看 last_result，空值表示无记录；北辰本轮完成不代表业务已交付。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "limit": {
                                "type": "integer",
                                "minimum": 1,
                                "maximum": 500,
                            }
                        },
                        "additionalProperties": False,
                    },
                    output_schema={
                        "type": "object",
                        "properties": {
                            "schedules": {
                                "type": "array",
                                "items": list_item_schema,
                            }
                        },
                        "required": ["schedules"],
                        "additionalProperties": False,
                    },
                    foundational=True,
                ),
                handler=_ListSchedulesHandler(service),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.schedule.cancel",
                    llm_name="beichen_schedule_cancel",
                    canonical_action_ref="automation.manage",
                    description="取消一个已保存的自由计划。",
                    input_schema={
                        "type": "object",
                        "properties": {
                            "schedule_id": {
                                "type": "string",
                                "pattern": "^sched_[0-9a-f]{32}$",
                            }
                        },
                        "required": ["schedule_id"],
                        "additionalProperties": False,
                    },
                    output_schema=summary_schema,
                    foundational=True,
                    side_effect=CapabilitySideEffect.WRITE,
                    failure_policy=CapabilityFailurePolicy.STOP,
                ),
                handler=_CancelScheduleHandler(service),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.schedule.update",
                    llm_name="beichen_schedule_update",
                    canonical_action_ref="automation.manage",
                    description=(
                        "修改一个既有自由计划。已经产生的到期记录"
                        "仍保留创建时冻结的执行内容。已登记权限的计划不能修改；"
                        "须停用并为新计划重新取得本机确认。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "schedule_id": {
                                "type": "string",
                                "pattern": "^sched_[0-9a-f]{32}$",
                            },
                            **mutation_properties,
                        },
                        "required": ["schedule_id"],
                        "additionalProperties": False,
                    },
                    output_schema=summary_schema,
                    foundational=True,
                    side_effect=CapabilitySideEffect.WRITE,
                    failure_policy=CapabilityFailurePolicy.STOP,
                ),
                handler=_UpdateScheduleHandler(service),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.schedule.delete",
                    llm_name="beichen_schedule_delete",
                    canonical_action_ref="automation.manage",
                    description=(
                        "删除一个自由计划，使其不再出现在普通列表且不再产生新到期项。"
                        "已经发生的执行记录作为审计事实保留。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "schedule_id": {
                                "type": "string",
                                "pattern": "^sched_[0-9a-f]{32}$",
                            }
                        },
                        "required": ["schedule_id"],
                        "additionalProperties": False,
                    },
                    output_schema=summary_schema,
                    foundational=True,
                    side_effect=CapabilitySideEffect.WRITE,
                    failure_policy=CapabilityFailurePolicy.STOP,
                ),
                handler=_DeleteScheduleHandler(service),
            ),
        ]
