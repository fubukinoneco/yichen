"""One-use native handoff for an owner-validated Beichen model tool execution."""

from __future__ import annotations

import hashlib
import re
import secrets
import threading
import time
from collections.abc import Callable
from copy import deepcopy
from dataclasses import dataclass

from core.shared.workbench_control_wire import WORKBENCH_CONTROL_GROUP

from .capabilities.execution_evidence import ToolExecutionCallerBinding, ToolExecutionOriginKind
from .capabilities.provider import ToolExecutionContext
from .contracts import CapabilityInvocationGrant, ToolExecutionRequest, canonical_json_hash
from .sidecar_protocol import SidecarHostGatewayError


AUTONOMOUS_TOOL_EXECUTE_OPERATION = "beichen.connector_ingress_host.autonomous_tool_execute"
AUTONOMOUS_TOOL_CHECK_OPERATION = "host.beichen.autonomous_tool.check"
AUTONOMOUS_TOOL_CALLBACK_PREFIX = "private-workbench-sequence-"
AUTONOMOUS_TOOL_TIMEOUT_SECONDS = 7.0
_MAX_INVOCATIONS = 8
_DENIED = "conversation.framework.beichen_control_denied"
_NONCE = re.compile(r"^[a-f0-9]{32}$")
_OWNER_ACTIONS = frozenset({
    "targets", "projects", "create", "status", "history", "agents", "send", "queue", "steer", "resume_queue", "stop",
    "receipt", "cards", "decide", "answer", "progress", "queue_list", "queue_update", "queue_remove", "queue_reorder",
})


def is_autonomous_tool_callback(request_id: str) -> bool:
    return request_id.startswith(AUTONOMOUS_TOOL_CALLBACK_PREFIX) and _NONCE.fullmatch(
        request_id[len(AUTONOMOUS_TOOL_CALLBACK_PREFIX):],
    ) is not None


@dataclass(slots=True)
class _Invocation:
    context: ToolExecutionContext
    group: str
    command: dict[str, object]
    request: ToolExecutionRequest
    grant: CapabilityInvocationGrant
    binding: ToolExecutionCallerBinding
    registered_owner: dict[str, object] | None
    expires_at: float
    taken: bool = False


class AutonomousToolAdmissions:
    def __init__(
        self,
        resolve_origin: Callable[[ToolExecutionContext], tuple[bool, dict[str, object] | None]],
        owns_execution: Callable[[ToolExecutionRequest, CapabilityInvocationGrant, ToolExecutionCallerBinding], bool],
    ) -> None:
        self._resolve_origin = resolve_origin
        self._owns_execution = owns_execution
        self._active: dict[str, _Invocation] = {}
        self._lock = threading.Lock()

    def can_admit(self, context: ToolExecutionContext, group: str, action: str) -> bool:
        return (
            group == WORKBENCH_CONTROL_GROUP and action in _OWNER_ACTIONS
            and type(context) is ToolExecutionContext and self._resolve_origin(context)[0]
        )

    def admit(self, context: ToolExecutionContext, group: str, command: dict[str, object]) -> str:
        action, arguments = command.get("action"), command.get("arguments")
        if (
            set(command) != {"action", "arguments", "operation_id"}
            or not isinstance(action, str) or group != WORKBENCH_CONTROL_GROUP or action not in _OWNER_ACTIONS
            or not isinstance(arguments, dict)
            or (action == "receipt" and arguments.get("action") == "draft_send")
            or type(context) is not ToolExecutionContext
        ):
            raise SidecarHostGatewayError(_DENIED)
        live, registered_owner = self._resolve_origin(context)
        request = context.current_execution_request
        binding = context.execution_caller_binding()
        if (
            not live or context.is_cancelled() or request is None
            or context.allow_legacy_model_without_invocation_grant or context.provider_invocation_admitted_at is None
            or context.monitoring_parent_invocation_id is not None
            or context.confirmation_grant is not None or context.automatic_confirmation_approved
            or binding.origin_kind != ToolExecutionOriginKind.MODEL
            or binding.origin_operation_id is not None or binding.parent_operation_id is not None
            or request.run_id != context.run_id or request.invocation_id != context.invocation_id
            or request.execution_id != context.current_execution_id or not request.provider_call_id
            or request.runtime_generation != context.runtime_generation
            or request.capability_id != f"beichen.workbench.control.{action}" or request.llm_name != f"workbench_{action}"
            or request.arguments_hash != canonical_json_hash(arguments)
            or command["operation_id"] != canonical_json_hash(["beichen.workbench.control.v1", request.execution_id])[:32]
        ):
            raise SidecarHostGatewayError(_DENIED)
        grant = (context.invocation_grants or {}).get(request.llm_name)
        if grant is None or not self._owns_execution(request, grant, binding):
            raise SidecarHostGatewayError(_DENIED)
        now = time.monotonic()
        invocation = _Invocation(
            context, group, deepcopy(command), request, grant, binding, deepcopy(registered_owner),
            now + AUTONOMOUS_TOOL_TIMEOUT_SECONDS,
        )
        token = secrets.token_hex(16)
        with self._lock:
            self._active = {key: call for key, call in self._active.items() if call.expires_at > now}
            if token in self._active or len(self._active) >= _MAX_INVOCATIONS or any(
                call.request.execution_id == request.execution_id for call in self._active.values()
            ):
                raise SidecarHostGatewayError(_DENIED)
            self._active[token] = invocation
        return token

    def _still_current(self, call: _Invocation) -> bool:
        live, registered_owner = self._resolve_origin(call.context)
        return (
            live and registered_owner == call.registered_owner
            and self._owns_execution(call.request, call.grant, call.binding)
            and not call.context.is_cancelled()
        )

    def check(self, payload: dict[str, object], *, cancelled: Callable[[], bool]) -> dict[str, object]:
        token, phase = payload.get("invocation_ref"), payload.get("phase")
        if (set(payload) != {"invocation_ref", "phase"} or not isinstance(token, str)
                or _NONCE.fullmatch(token) is None or phase not in ("take", "current") or cancelled()):
            raise SidecarHostGatewayError(_DENIED)
        take = phase == "take"
        with self._lock:
            call = self._active.get(token)
            if call is None or call.taken == take or call.expires_at <= time.monotonic():
                raise SidecarHostGatewayError(_DENIED)
        if not self._still_current(call) or cancelled():
            raise SidecarHostGatewayError(_DENIED)
        with self._lock:
            if self._active.get(token) is not call or call.taken == take or call.expires_at <= time.monotonic():
                raise SidecarHostGatewayError(_DENIED)
            if not take:
                return {"current": True}
            call.taken = True
            return {
                "current": True,
                "tool_group": call.group,
                "session_id": hashlib.sha256(
                    ("beichen.autonomous.session\0" + call.context.session.session_id).encode("utf-8")
                ).hexdigest()[:32],
                "command": deepcopy(call.command),
                "registered_owner": deepcopy(call.registered_owner),
            }

    def release(self, token: str) -> None:
        with self._lock:
            self._active.pop(token, None)

    def retire_run(self, run_id: str) -> None:
        with self._lock:
            self._active = {key: call for key, call in self._active.items() if call.request.run_id != run_id}
