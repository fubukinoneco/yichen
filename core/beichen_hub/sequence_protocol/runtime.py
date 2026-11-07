from __future__ import annotations

import json
import threading
from collections.abc import Callable, Mapping
from pathlib import Path
from typing import Any

from jsonschema import Draft202012Validator

from ..contracts import (
    AbilityProtocol,
    AttachmentReference,
    ProtocolBinding,
    ProtocolNode,
    ProtocolNodeType,
    ProtocolRuntimeResult,
    ProtocolRuntimeStatus,
    ProtocolRuntimeStep,
    ProtocolRuntimeStepOutcome,
    new_invocation_id,
    sequence_canonical_hash,
)
from ..errors import (
    HUB_CAPABILITY_EXECUTION_UNCERTAIN,
    HUB_SEQUENCE_PROTOCOL_RUNTIME_INVALID,
    HUB_SEQUENCE_PROTOCOL_RUNTIME_NOT_RUNNING,
    HubRuntimeError,
)
from ..contracts.protocol_continuation import ProtocolToolContinuation
from .guard import ProtocolRuntimeGuard
from .execution_state import ProtocolExecutionBudget
from .protocol_pin import ProtocolVersionPin, pin_protocol
from .dispatcher import (
    DISPATCHED_NODE_TYPES,
    PublishedPolicyCompatibilityPort,
    ProtocolNodeDispatcher,
    ProtocolNodeDispatchRequest,
    ProtocolNodeDispatchStatus,
)
from .registry import AbilityProtocolRegistry
from .invocation_journal import (
    InMemoryProtocolInvocationJournal,
    ProtocolInvocationJournal,
    ProtocolInvocationPin,
)
from .script_manifest import (
    TrustedScriptManifest,
    bundled_trusted_script_manifest,
)
from .script_gateway import TrustedScriptOwnerPort


# Independent host stack bound, not a caller-provided visit or worker allowance.
MAX_ACTIVE_PROTOCOL_DEPTH = 16


class ProtocolRuntime:
    component_name = "sequence_protocol_runtime"

    def __init__(
        self,
        *,
        registry: AbilityProtocolRegistry,
        guard: ProtocolRuntimeGuard | None = None,
        artifact_root: str | Path | None = None,
        node_dispatcher: ProtocolNodeDispatcher | None = None,
        trusted_script_manifest: TrustedScriptManifest | None = None,
        invocation_journal: ProtocolInvocationJournal | None = None,
        require_script_parent_operation: bool = False,
    ) -> None:
        self.registry = registry
        self.guard = guard or ProtocolRuntimeGuard()
        self.artifact_root = (
            Path(artifact_root).resolve() if artifact_root is not None else None
        )
        self.trusted_script_manifest = (
            trusted_script_manifest or bundled_trusted_script_manifest()
        )
        self.invocation_journal = (
            invocation_journal or InMemoryProtocolInvocationJournal()
        )
        script_owner_port = TrustedScriptOwnerPort(
            manifest=self.trusted_script_manifest,
            invocation_journal=self.invocation_journal,
            require_parent_operation=require_script_parent_operation,
        )
        if node_dispatcher is None:
            from .standard_provider import StandardProtocolFileProvider

            bundled_protocols = StandardProtocolFileProvider(
                Path(__file__).resolve().parent
            ).load()
            node_dispatcher = ProtocolNodeDispatcher(
                {
                    ProtocolNodeType.POLICY: (
                        PublishedPolicyCompatibilityPort.from_protocols(
                            bundled_protocols
                        )
                    ),
                    ProtocolNodeType.SCRIPT: script_owner_port,
                }
            )
        else:
            node_dispatcher = node_dispatcher.with_owner_port(
                ProtocolNodeType.SCRIPT,
                script_owner_port,
            )
        self.node_dispatcher = node_dispatcher
        self._lock = threading.RLock()
        self._started = False
        self._run_count = 0
        self._last_error: str | None = None

    def start(self) -> None:
        with self._lock:
            if self._started:
                return
            self.invocation_journal.start()
            self._started = True

    def stop(self) -> None:
        with self._lock:
            self._started = False

    def install_node_dispatcher(self, dispatcher: ProtocolNodeDispatcher) -> None:
        """Install the composition-owned dispatcher before runtime start."""
        with self._lock:
            if self._started:
                raise RuntimeError("cannot replace the protocol dispatcher while running")
            self.node_dispatcher = dispatcher

    def install_node_owner_port(
        self,
        node_type: ProtocolNodeType,
        port: Any,
    ) -> None:
        """Add one owner port while preserving installed compatibility ports."""
        self.install_node_dispatcher(
            self.node_dispatcher.with_owner_port(node_type, port)
        )

    def health(self) -> Mapping[str, Any]:
        with self._lock:
            return {
                "status": (
                    "healthy"
                    if self._started and self._last_error is None
                    else "degraded"
                    if self._started
                    else "stopped"
                ),
                "run_count": self._run_count,
                "last_error": self._last_error,
                "trusted_scripts": self.trusted_script_manifest.summary(),
                "invocation_journal": self.invocation_journal.health(),
            }

    def run(
        self,
        protocol_id: str,
        initial_context: dict[str, Any] | None = None,
        *,
        cancellation_check: Callable[[], bool] | None = None,
        owner_context: Any = None,
        caller_binding: Mapping[str, Any] | None = None,
        protocol_invocation_id: str | None = None,
        exact_pin: ProtocolVersionPin | None = None,
        expected_current_pin: ProtocolVersionPin | None = None,
        execution_budget: ProtocolExecutionBudget | None = None,
    ) -> ProtocolRuntimeResult:
        self._require_started()
        invocation_id = protocol_invocation_id or new_invocation_id()
        if expected_current_pin is not None:
            if exact_pin is not None:
                raise ValueError("current public admission and historical exact execution are distinct")
            protocol = self.registry.get_current_exact(expected_current_pin)
        else:
            protocol = self.registry.get_exact(exact_pin) if exact_pin is not None else self.registry.get(protocol_id)
        if protocol.protocol_id != protocol_id and (exact_pin is not None or expected_current_pin is not None):
            raise ValueError("the exact protocol pin does not match the requested ID")
        return self._execute(
            protocol, initial_context=initial_context, owner_context=owner_context,
            cancellation_check=cancellation_check, caller_binding=caller_binding,
            invocation_id=invocation_id, execution_budget=execution_budget,
        )

    def resume(
        self, invocation_id: str, *, owner_context: Any,
        cancellation_check: Callable[[], bool] | None = None,
        execution_budget: ProtocolExecutionBudget | None = None,
        expected_protocol_id: str | None = None,
    ) -> ProtocolRuntimeResult:
        self._require_started()
        checkpoint = self._resume_checkpoint(invocation_id, owner_context)
        pin = ProtocolVersionPin.model_validate(checkpoint["protocol_pin"])
        if expected_protocol_id is not None and pin.ref_id != expected_protocol_id:
            raise ValueError("the requested continuation belongs to another protocol")
        protocol = self.registry.read_accepted(pin)
        budget = execution_budget or ProtocolExecutionBudget.from_checkpoint(checkpoint["budget"])
        self.invocation_journal.resume(invocation_id, sequence_canonical_hash(checkpoint))
        return self._execute(
            protocol, initial_context=checkpoint["initial_context"],
            owner_context=owner_context, cancellation_check=cancellation_check,
            caller_binding=checkpoint["caller_binding"], invocation_id=invocation_id,
            execution_budget=budget, checkpoint=checkpoint,
        )

    def resume_definition(self, invocation_id: str, *, owner_context: Any,
                          pin: ProtocolVersionPin) -> AbilityProtocol:
        """Only a real pending admission permits reading its withdrawn execution definition."""
        self._require_started()
        checkpoint = self._resume_checkpoint(invocation_id, owner_context)
        if (ProtocolVersionPin.model_validate(checkpoint["protocol_pin"]) != pin
                or checkpoint["continuation_owner"] != "beichen.sequence_protocol"):
            raise ValueError("the pending invocation belongs to another exact installed protocol owner")
        return self.registry.read_accepted(pin)

    def _resume_checkpoint(self, invocation_id: str, owner_context: Any) -> dict[str, Any]:
        checkpoint = self.invocation_journal.checkpoint(invocation_id)
        accepted_proof = self.invocation_journal.continuation_proof(invocation_id)
        if (owner_context is None or getattr(owner_context, "current_execution_id", None) is None
                or checkpoint["owner_identity"] != _owner_identity(owner_context)
                or checkpoint != accepted_proof
                or checkpoint.get("continuation_owner") != "beichen.sequence_protocol"
                or not checkpoint.get("parent_operation_id") or not checkpoint.get("pending_child_receipt")):
            raise ValueError("the protocol checkpoint belongs to a different original caller Run, thread or admission")
        return checkpoint

    def run_owned(
        self, protocol: AbilityProtocol, initial_context: dict[str, Any], *,
        owner_context: Any, owner_binding_hash: str,
        execution_budget: ProtocolExecutionBudget | None = None,
    ) -> ProtocolRuntimeResult:
        """Only an installed managed handler supplies this immutable inline graph."""
        self._require_started()
        if protocol.metadata.get("managed_tool_binding_hash") != owner_binding_hash:
            raise ValueError("the managed tool graph does not match its accepted binding")
        return self._execute(protocol, initial_context=initial_context, owner_context=owner_context,
            cancellation_check=owner_context.is_cancelled, caller_binding=None,
            invocation_id=new_invocation_id(), content_pin=pin_protocol(protocol),
            continuation_owner="beichen.skill.agent_runner", execution_budget=execution_budget)

    def resume_owned(
        self, protocol: AbilityProtocol, invocation_id: str, *, owner_context: Any,
        owner_binding_hash: str,
        execution_budget: ProtocolExecutionBudget | None = None,
    ) -> ProtocolRuntimeResult:
        self._require_started()
        checkpoint = self.invocation_journal.checkpoint(invocation_id)
        pin = pin_protocol(protocol)
        if (protocol.metadata.get("managed_tool_binding_hash") != owner_binding_hash
                or checkpoint["protocol_pin"] != pin.model_dump(mode="json")
                or checkpoint["owner_identity"] != _owner_identity(owner_context)
                or getattr(owner_context, "current_execution_id", None) is None):
            raise ValueError("the managed continuation does not match its original binding and caller")
        budget = execution_budget or ProtocolExecutionBudget.from_checkpoint(checkpoint["budget"])
        self.invocation_journal.resume(invocation_id, sequence_canonical_hash(checkpoint))
        return self._execute(protocol, initial_context=checkpoint["initial_context"],
            owner_context=owner_context, cancellation_check=owner_context.is_cancelled,
            caller_binding=checkpoint["caller_binding"], invocation_id=invocation_id,
            execution_budget=budget, checkpoint=checkpoint, content_pin=pin)

    def issue_continuation(
        self, result: ProtocolRuntimeResult, *, owner_context: Any,
    ) -> ProtocolToolContinuation:
        if result.status != ProtocolRuntimeStatus.AWAITING_CHILD or result.invocation_id is None:
            raise ValueError("only an actually suspended protocol can issue a continuation")
        proof = self.invocation_journal.checkpoint(result.invocation_id)
        pin = ProtocolVersionPin.model_validate(proof["protocol_pin"])
        value = ProtocolToolContinuation(
            owner_id=proof["continuation_owner"], protocol_invocation_id=result.invocation_id,
            protocol_id=pin.ref_id, protocol_version=pin.version, definition_hash=pin.definition_hash,
            run_id=owner_context.run_id, original_execution_id=proof["parent_operation_id"],
            logical_work_thread=owner_context.logical_work_thread,
        )
        return self.validate_continuation(value, owner_context)

    def validate_continuation(
        self, value: ProtocolToolContinuation, owner_context: Any,
    ) -> ProtocolToolContinuation:
        """Restore a host seal only from this journal's actual original admission."""
        if not isinstance(value, ProtocolToolContinuation):
            raise ValueError("the continuation is not an owner-typed reference")
        proof = self.invocation_journal.continuation_proof(value.protocol_invocation_id)
        if (
            proof["owner_identity"] != _owner_identity(owner_context)
            or proof["continuation_owner"] != value.owner_id
            or proof["parent_operation_id"] != value.original_execution_id
            or ProtocolVersionPin.model_validate(proof["protocol_pin"]) != ProtocolVersionPin(
                ref_id=value.protocol_id, version=value.protocol_version,
                definition_hash=value.definition_hash,
            )
            or value.run_id != owner_context.run_id
            or value.logical_work_thread != owner_context.logical_work_thread
            or not proof.get("pending_child_receipt")
        ):
            raise ValueError("the continuation differs from its original owner, caller, pin or child")
        return value.mark_host_issued()

    def _execute(
        self, protocol: AbilityProtocol, *, initial_context: dict[str, Any] | None,
        owner_context: Any, cancellation_check: Callable[[], bool] | None,
        caller_binding: Mapping[str, Any] | None, invocation_id: str,
        execution_budget: ProtocolExecutionBudget | None = None,
        checkpoint: dict[str, Any] | None = None,
        content_pin: ProtocolVersionPin | None = None,
        continuation_owner: str = "beichen.sequence_protocol",
    ) -> ProtocolRuntimeResult:
        if execution_budget is not None and not isinstance(execution_budget, ProtocolExecutionBudget):
            raise ValueError("only the actual host protocol guard object can carry the parent allowance")
        budget = execution_budget or ProtocolExecutionBudget(state=self.guard.initial_state())
        protocol_pin = content_pin or self.registry.pin(protocol)
        pin_key = f"{protocol.protocol_id}:{protocol.version}:{protocol_pin.definition_hash}"
        if pin_key in budget.active_pins:
            raise HubRuntimeError(HUB_SEQUENCE_PROTOCOL_RUNTIME_INVALID, "The pinned protocol child graph is recursive.")
        if len(budget.active_pins) >= MAX_ACTIVE_PROTOCOL_DEPTH:
            raise HubRuntimeError(HUB_SEQUENCE_PROTOCOL_RUNTIME_INVALID,
                "The protocol reached the implementation's active child depth limit.",
                details={"reason_code": "protocol_depth_limit", "max_depth": MAX_ACTIVE_PROTOCOL_DEPTH,
                         "active_depth": len(budget.active_pins), "handler_started": False})
        budget.active_pins.append(pin_key)
        scope_start_step = checkpoint["scope_start_step"] if checkpoint else budget.state.step_count
        scope_steps = protocol.metadata.get("loop_limits", {}).get("max_steps", self.guard.config.max_steps)
        budget.step_limits.append((scope_start_step, scope_steps))
        journaled = checkpoint is not None
        try:
            input_schema = protocol.metadata.get("input_schema")
            if input_schema is not None:
                Draft202012Validator(input_schema).validate(initial_context or {})
            binding = dict(caller_binding or _caller_binding(owner_context))
            manifest_hash = _manifest_hash(self.trusted_script_manifest)
            parent_operation_id = getattr(
                owner_context,
                "current_execution_id",
                None,
            )
            if checkpoint is None:
                admission = ProtocolInvocationPin(
                        invocation_id=invocation_id,
                        protocol_id=protocol.protocol_id,
                        protocol_version=protocol.version,
                        caller_binding=binding,
                        registry_generation=self.registry.generation,
                        input_hash=sequence_canonical_hash(initial_context or {}),
                        script_manifest_hash=manifest_hash,
                        parent_operation_id=(str(parent_operation_id) if parent_operation_id is not None else None),
                )
                begin = lambda: self.invocation_journal.begin(admission)
                if content_pin is None:
                    self.registry.begin_invocation(protocol, begin)
                else:
                    begin()
            journaled = True
            result = self._run_protocol(
                protocol,
                initial_context=initial_context,
                cancellation_check=cancellation_check,
                owner_context=owner_context,
                protocol_invocation_id=invocation_id,
                execution_budget=budget,
                checkpoint=checkpoint,
                caller_binding=binding,
                content_pin=protocol_pin,
                scope_start_step=scope_start_step,
                parent_operation_id=(checkpoint["parent_operation_id"] if checkpoint else str(parent_operation_id) if parent_operation_id else None),
                continuation_owner=(checkpoint["continuation_owner"] if checkpoint else continuation_owner),
            )
        except Exception as exc:
            if journaled:
                self.invocation_journal.finish(
                    invocation_id,
                    status="recovery_blocked",
                )
            with self._lock:
                self._last_error = (
                    exc.code if isinstance(exc, HubRuntimeError) else type(exc).__name__
                )
            raise
        finally:
            budget.active_pins.pop()
            budget.step_limits.pop()
        node_receipts = [
            dict(step.child_receipt)
            for step in result.steps
            if step.child_receipt is not None
        ]
        result_output_hash = sequence_canonical_hash(result.model_dump(mode="json"))
        try:
            self.invocation_journal.finish(
                invocation_id,
                status=result.status.value,
                output_hash=result_output_hash,
            )
        except Exception as exc:
            try:
                self.invocation_journal.finish(
                    invocation_id,
                    status="recovery_blocked",
                )
            except Exception:
                pass
            with self._lock:
                self._last_error = HUB_CAPABILITY_EXECUTION_UNCERTAIN
            raise HubRuntimeError(
                HUB_CAPABILITY_EXECUTION_UNCERTAIN,
                "The protocol completed work but its durable result pin failed.",
                details={
                    "protocol_id": protocol.protocol_id,
                    "protocol_invocation_id": invocation_id,
                },
            ) from exc
        result = result.model_copy(
            update={
                "invocation_id": invocation_id,
                "protocol_version": protocol.version,
                "caller_binding": binding,
                "node_receipts": node_receipts,
                "recovery_status": (
                    "durable_child_checkpoint"
                    if result.status == ProtocolRuntimeStatus.AWAITING_CHILD
                    else "durable_recovery_blocked_on_restart"
                    if self.invocation_journal.health().get("kind") == "sqlite"
                    else "volatile_no_crash_resume"
                ),
            }
        )
        with self._lock:
            self._run_count += 1
            self._last_error = None
        return result

    def run_compatibility_adapter(
        self,
        protocol_id: str,
        initial_context: dict[str, Any] | None = None,
        *,
        cancellation_check: Callable[[], bool] | None = None,
    ) -> ProtocolRuntimeResult:
        """Retired direct-run adapter retained only for explicit failure."""
        del protocol_id, initial_context, cancellation_check
        raise HubRuntimeError(
            HUB_SEQUENCE_PROTOCOL_RUNTIME_INVALID,
            "Direct Sequence execution is retired; use the governed capability path.",
        )

    def _run_protocol(
        self,
        protocol: AbilityProtocol,
        initial_context: dict[str, Any] | None = None,
        cancellation_check: Callable[[], bool] | None = None,
        owner_context: Any = None,
        protocol_invocation_id: str | None = None,
        execution_budget: ProtocolExecutionBudget | None = None,
        checkpoint: dict[str, Any] | None = None,
        caller_binding: Mapping[str, Any] | None = None,
        content_pin: ProtocolVersionPin | None = None,
        scope_start_step: int = 0,
        parent_operation_id: str | None = None,
        continuation_owner: str = "beichen.sequence_protocol",
    ) -> ProtocolRuntimeResult:
        nodes = {node.node_id: node for node in protocol.nodes}
        bindings = _outgoing_bindings(protocol)
        budget = execution_budget or ProtocolExecutionBudget(state=self.guard.initial_state())
        current_id = checkpoint["current_node_id"] if checkpoint else protocol.entry_node
        state = budget.state
        steps = [ProtocolRuntimeStep.model_validate(value) for value in checkpoint["steps"]] if checkpoint else []
        node_attempts: dict[str, int] = dict(checkpoint["node_attempts"]) if checkpoint else {}
        # 累积上下文，把前面步骤的输出都放进去
        context: dict[str, Any] = dict(checkpoint["context"]) if checkpoint else {
            key: value
            for key, value in dict(initial_context or {}).items()
            if not key.startswith("_runtime_")
            and not key.startswith("_protocol_")
            and key != "_response_attachments"
        }
        if self.artifact_root is not None:
            self.artifact_root.mkdir(parents=True, exist_ok=True)
            context["_runtime_artifact_dir"] = str(self.artifact_root)
        response_attachments = [AttachmentReference.model_validate(value) for value in checkpoint["response_attachments"]] if checkpoint else []
        # 单独记一个 previous_output 用于 CONDITION 节点判断
        previous_output: dict[str, Any] | None = checkpoint["previous_output"] if checkpoint else None
        pending_child = checkpoint["pending_child_receipt"] if checkpoint else None

        while True:
            node = nodes.get(current_id)
            if node is None:
                raise HubRuntimeError(
                    HUB_SEQUENCE_PROTOCOL_RUNTIME_INVALID,
                    "The protocol runtime reached an unknown node.",
                )

            if pending_child is not None:
                decision = self.guard.check_before_step(budget.state, already_admitted=True)
            else:
                decision = self.guard.record_node_step(
                    budget.state,
                    node_id=(current_id if len(budget.active_pins) <= 1 else f"{protocol.protocol_id}@{protocol.version}/{current_id}"),
                )
            state = decision.state
            budget.state = state
            declared_visits = protocol.metadata.get("loop_limits", {}).get("max_node_visits", self.guard.config.max_node_visits)
            if pending_child is None and (
                any(state.step_count > start + limit for start, limit in budget.step_limits)
                or node_attempts.get(node.node_id, 0) >= declared_visits
            ):
                decision = decision.model_copy(update={"allowed": False, "reason_code": "declared_loop_limit",
                    "message": "The protocol reached its declared loop allowance within the original shared Run guard."})
            if not decision.allowed:
                self._append_journaled_step(
                    steps,
                    protocol_invocation_id,
                    _step(
                        index=len(steps),
                        node=node,
                        outcome=ProtocolRuntimeStepOutcome.GUARD_REJECTED,
                        reason_code=decision.reason_code,
                        message=decision.message,
                        child_receipt=(dict(pending_child) if pending_child is not None else None),
                    ),
                )
                return ProtocolRuntimeResult(
                    protocol_id=protocol.protocol_id,
                    protocol_name=protocol.protocol_name,
                    status=(ProtocolRuntimeStatus.UNCERTAIN if pending_child is not None else ProtocolRuntimeStatus.FAILED),
                    reason_code=decision.reason_code,
                    message=decision.message,
                    steps=steps,
                    guard_state=state,
                    blocked_node_id=(node.node_id if pending_child is not None else None),
                )

            node_attempt = node_attempts.get(node.node_id, 0) + (0 if pending_child is not None else 1)
            node_attempts[node.node_id] = node_attempt
            if pending_child is None:
                self._record_node_event(
                    protocol_invocation_id,
                    node_id=node.node_id,
                    status="admitted",
                    receipt={"node_attempt": node_attempt},
                )

            if node.node_type in DISPATCHED_NODE_TYPES:
                dispatched = self.node_dispatcher.dispatch(
                    ProtocolNodeDispatchRequest(
                        protocol=protocol,
                        node=node,
                        context=context,
                        protocol_invocation_id=protocol_invocation_id,
                        node_attempt=node_attempt,
                        owner_context=owner_context,
                        cancellation_check=cancellation_check,
                        execution_budget=budget,
                        pending_child_receipt=pending_child,
                    )
                )
                state = budget.state
                pending_child = None
                if dispatched.status != ProtocolNodeDispatchStatus.COMPLETED:
                    step_message = dispatched.message
                    if dispatched.child_receipt is not None:
                        step_message = json.dumps(
                            {
                                "message": dispatched.message,
                                "_node_receipt": dict(dispatched.child_receipt),
                            },
                            ensure_ascii=False,
                            default=str,
                        )
                    self._append_journaled_step(
                        steps,
                        protocol_invocation_id,
                        _step(
                            index=len(steps),
                            node=node,
                            outcome=_dispatch_step_outcome(dispatched.status),
                            reason_code=dispatched.reason_code,
                            message=step_message,
                            child_receipt=(
                                dict(dispatched.child_receipt)
                                if dispatched.child_receipt is not None
                                else None
                            ),
                        ),
                    )
                    if dispatched.status == ProtocolNodeDispatchStatus.AWAITING_CHILD:
                        self.invocation_journal.suspend(str(protocol_invocation_id), {
                            "protocol_pin": (content_pin or self.registry.pin(protocol)).model_dump(mode="json"),
                            "owner_identity": _owner_identity(owner_context),
                            "caller_binding": dict(caller_binding or _caller_binding(owner_context)),
                            "initial_context": dict(initial_context or {}),
                            "current_node_id": node.node_id,
                            "context": context,
                            "steps": [step.model_dump(mode="json") for step in steps],
                            "node_attempts": node_attempts,
                            "previous_output": previous_output,
                            "response_attachments": [value.model_dump(mode="json") for value in response_attachments],
                            "pending_child_receipt": dict(dispatched.child_receipt or {}),
                            "budget": budget.checkpoint(),
                            "scope_start_step": scope_start_step,
                            "parent_operation_id": parent_operation_id,
                            "continuation_owner": continuation_owner,
                        })
                    return ProtocolRuntimeResult(
                        protocol_id=protocol.protocol_id,
                        protocol_name=protocol.protocol_name,
                        status=(
                            ProtocolRuntimeStatus.AWAITING_CHILD
                            if dispatched.status == ProtocolNodeDispatchStatus.AWAITING_CHILD
                            else ProtocolRuntimeStatus.UNCERTAIN
                            if dispatched.status
                            == ProtocolNodeDispatchStatus.UNCERTAIN
                            else (
                                ProtocolRuntimeStatus.BLOCKED
                                if dispatched.status
                                == ProtocolNodeDispatchStatus.BLOCKED
                                else ProtocolRuntimeStatus.FAILED
                            )
                        ),
                        reason_code=dispatched.reason_code,
                        message=dispatched.message,
                        steps=steps,
                        guard_state=state,
                        blocked_node_id=(
                            node.node_id
                            if dispatched.status
                            in {
                                ProtocolNodeDispatchStatus.BLOCKED,
                                ProtocolNodeDispatchStatus.UNCERTAIN,
                                ProtocolNodeDispatchStatus.AWAITING_CHILD,
                            }
                            else None
                        ),
                    )
                full_result_data = dispatched.output
                if not isinstance(full_result_data, dict):
                    full_result_data = {"result": full_result_data}
                safe_result_data = {
                    key: value
                    for key, value in full_result_data.items()
                    if not key.startswith("_")
                }
                safe_result_data["_node_receipt"] = dict(
                    dispatched.child_receipt or {}
                )
                self._append_journaled_step(
                    steps,
                    protocol_invocation_id,
                    _step(
                        index=len(steps),
                        node=node,
                        outcome=ProtocolRuntimeStepOutcome.COMPLETED,
                        reason_code=dispatched.reason_code,
                        message=json.dumps(
                            safe_result_data,
                            ensure_ascii=False,
                            default=str,
                        ),
                        child_receipt=dict(dispatched.child_receipt or {}),
                    ),
                )
                previous_output = safe_result_data
                context.update(
                    {
                        key: value
                        for key, value in full_result_data.items()
                        if not key.startswith("_runtime_")
                        and not key.startswith("_protocol_")
                    }
                )
                context[node.node_id] = {key: value for key, value in full_result_data.items() if not key.startswith("_")}
                context.setdefault("_protocol_node_receipts", []).append(
                    dict(dispatched.child_receipt or {})
                )
                response_attachments = _merge_response_attachments(
                    response_attachments,
                    full_result_data.get("_response_attachments"),
                )

            outgoing = bindings.get(node.node_id, ())
            if node.node_type == ProtocolNodeType.OUTPUT or not outgoing:
                output = {key: value for key, value in (previous_output or initial_context or {}).items() if not key.startswith("_")}
                if node.metadata.get("argument_bindings") is not None:
                    from .node_arguments import resolve_node_arguments
                    output = resolve_node_arguments(node, context)
                output_schema = protocol.metadata.get("output_schema")
                if output_schema is not None:
                    Draft202012Validator(output_schema).validate(output)
                self._append_journaled_step(
                    steps,
                    protocol_invocation_id,
                    _step(
                        index=len(steps),
                        node=node,
                        outcome=ProtocolRuntimeStepOutcome.COMPLETED,
                        reason_code="protocol_completed",
                        message="The protocol runtime reached a terminal node.",
                    ),
                )
                return ProtocolRuntimeResult(
                    protocol_id=protocol.protocol_id,
                    protocol_name=protocol.protocol_name,
                    status=ProtocolRuntimeStatus.COMPLETED,
                    reason_code="protocol_completed",
                    message=(node.instruction[:2048] if node.node_type == ProtocolNodeType.OUTPUT and node.instruction else "The protocol runtime reached a terminal node."),
                    steps=steps,
                    guard_state=state,
                    completed_node_id=node.node_id,
                    response_attachments=response_attachments,
                    output=output,
                )

            selected = _select_next_binding(node, outgoing, previous_output)
            if selected is None:
                message = (
                    "The protocol runtime could not choose a branch without "
                    "a single binding or explicit default binding."
                )
                self._append_journaled_step(
                    steps,
                    protocol_invocation_id,
                    _step(
                        index=len(steps),
                        node=node,
                        outcome=ProtocolRuntimeStepOutcome.BLOCKED,
                        reason_code="branch_unresolved",
                        message=message,
                        next_node_ids=[binding.to_node for binding in outgoing],
                    ),
                )
                return ProtocolRuntimeResult(
                    protocol_id=protocol.protocol_id,
                    protocol_name=protocol.protocol_name,
                    status=ProtocolRuntimeStatus.BLOCKED,
                    reason_code="branch_unresolved",
                    message=message,
                    steps=steps,
                    guard_state=state,
                    blocked_node_id=node.node_id,
                )

            self._append_journaled_step(
                steps,
                protocol_invocation_id,
                _step(
                    index=len(steps),
                    node=node,
                    outcome=ProtocolRuntimeStepOutcome.VISITED,
                    reason_code="node_planned",
                    message="The protocol runtime selected the next node.",
                    next_node_ids=[selected.to_node],
                ),
            )
            current_id = selected.to_node

    def _record_node_event(
        self,
        protocol_invocation_id: str | None,
        *,
        node_id: str,
        status: str,
        receipt: Mapping[str, Any] | None,
    ) -> None:
        if protocol_invocation_id is None:
            raise HubRuntimeError(
                HUB_SEQUENCE_PROTOCOL_RUNTIME_INVALID,
                "The protocol invocation identity is missing.",
            )
        try:
            self.invocation_journal.record_node(
                protocol_invocation_id,
                node_id=node_id,
                status=status,
                receipt=receipt,
            )
        except Exception as exc:
            raise HubRuntimeError(
                HUB_CAPABILITY_EXECUTION_UNCERTAIN,
                "A protocol node state could not be durably recorded.",
                details={
                    "protocol_invocation_id": protocol_invocation_id,
                    "node_id": node_id,
                    "status": status,
                },
            ) from exc

    def _append_journaled_step(
        self,
        steps: list[ProtocolRuntimeStep],
        protocol_invocation_id: str | None,
        step: ProtocolRuntimeStep,
    ) -> None:
        steps.append(step)
        self._record_node_event(
            protocol_invocation_id,
            node_id=step.node_id,
            status=step.outcome.value,
            receipt=step.child_receipt,
        )

    def _require_started(self) -> None:
        with self._lock:
            if not self._started:
                raise HubRuntimeError(
                    HUB_SEQUENCE_PROTOCOL_RUNTIME_NOT_RUNNING,
                    "The sequence protocol runtime is not running.",
                )


def _outgoing_bindings(
    protocol: AbilityProtocol,
) -> dict[str, tuple[ProtocolBinding, ...]]:
    outgoing: dict[str, list[ProtocolBinding]] = {}
    for binding in protocol.bindings:
        outgoing.setdefault(binding.from_node, []).append(binding)
    return {node_id: tuple(items) for node_id, items in outgoing.items()}


def _caller_binding(owner_context: Any) -> dict[str, Any]:
    if owner_context is None:
        return {"kind": "unbound_compatibility"}
    binding: dict[str, Any] = {"kind": "tool_execution_context"}
    for name in ("run_id", "invocation_id", "event_id", "work_mode_scope_key"):
        value = getattr(owner_context, name, None)
        if value is not None:
            binding[name] = str(value)
    return binding


def _owner_identity(owner_context: Any) -> dict[str, Any]:
    if owner_context is None:
        return {"kind": "unbound"}
    result: dict[str, Any] = {}
    for key in ("run_id", "event_id", "work_mode_scope_key", "source", "actor", "session", "logical_work_thread"):
        value = getattr(owner_context, key, None)
        result[key] = value.model_dump(mode="json") if hasattr(value, "model_dump") else value
    governance = getattr(owner_context, "governance_caller_binding", None)
    result["principal_id"] = getattr(governance, "principal_id", None)
    return result


def _select_next_binding(
    node: ProtocolNode,
    bindings: tuple[ProtocolBinding, ...],
    previous_output: dict[str, Any] | None = None,
) -> ProtocolBinding | None:
    if len(bindings) == 1:
        return bindings[0]
    if node.node_type == ProtocolNodeType.CONDITION and previous_output is not None:
        declared_route = next(
            (
                previous_output[field]
                for field in ("route", "backend", "decision", "branch", "mode")
                if isinstance(previous_output.get(field), str)
            ),
            None,
        )
        if declared_route is not None:
            matches = [
                binding
                for binding in bindings
                if not binding.is_default and binding.label == declared_route
            ]
            if len(matches) == 1:
                return matches[0]
    defaults = [binding for binding in bindings if binding.is_default]
    if len(defaults) == 1:
        return defaults[0]
    if node.node_type == ProtocolNodeType.CONDITION:
        return None
    return None


def _dispatch_step_outcome(
    status: ProtocolNodeDispatchStatus,
) -> ProtocolRuntimeStepOutcome:
    if status == ProtocolNodeDispatchStatus.AWAITING_CHILD:
        return ProtocolRuntimeStepOutcome.AWAITING_CHILD
    if status == ProtocolNodeDispatchStatus.UNCERTAIN:
        return ProtocolRuntimeStepOutcome.UNCERTAIN
    if status == ProtocolNodeDispatchStatus.FAILED:
        return ProtocolRuntimeStepOutcome.FAILED
    return ProtocolRuntimeStepOutcome.BLOCKED


def _manifest_hash(manifest: TrustedScriptManifest) -> str:
    summary = manifest.summary()
    value = summary.get("manifest_hash")
    if isinstance(value, str) and len(value) == 64:
        return value
    return sequence_canonical_hash(summary)


def _merge_response_attachments(
    current: list[AttachmentReference],
    value: Any,
) -> list[AttachmentReference]:
    if value is None:
        return current
    if not isinstance(value, list):
        raise ValueError("_response_attachments must be a list")
    by_id = {item.attachment_id: item for item in current}
    for raw in value:
        attachment = AttachmentReference.model_validate(raw)
        by_id[attachment.attachment_id] = attachment
    return list(by_id.values())


def _step(
    *,
    index: int,
    node: ProtocolNode,
    outcome: ProtocolRuntimeStepOutcome,
    reason_code: str,
    message: str,
    next_node_ids: list[str] | None = None,
    child_receipt: dict[str, Any] | None = None,
) -> ProtocolRuntimeStep:
    return ProtocolRuntimeStep(
        step_index=index,
        node_id=node.node_id,
        node_type=node.node_type,
        title=node.title,
        outcome=outcome,
        reason_code=reason_code,
        message=message,
        next_node_ids=next_node_ids or [],
        interface_ref=node.interface_ref,
        child_receipt=child_receipt,
    )


def verify_packaged_script_modules(
    protocols: tuple[AbilityProtocol, ...],
) -> dict[str, int]:
    """Verify every bundled SCRIPT against its published source hash."""
    manifest = TrustedScriptManifest.from_bundled_protocols(
        protocols,
        package_root=Path(__file__).resolve().parent,
    )
    script_nodes = 0
    imported_modules: set[str] = set()
    for protocol in protocols:
        for node in protocol.nodes:
            if node.node_type != ProtocolNodeType.SCRIPT:
                continue
            script_nodes += 1
            handler = manifest.resolve(protocol, node)
            if handler is None:
                raise ImportError(
                    f"Packaged SCRIPT node is absent from the trusted manifest: "
                    f"{protocol.protocol_id}:{node.node_id}"
                )
            handler.load_verified()
            imported_modules.add(handler.module_name)
    return {
        "protocols": len(protocols),
        "script_nodes": script_nodes,
        "script_modules": len(imported_modules),
    }
