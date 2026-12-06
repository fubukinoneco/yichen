from __future__ import annotations

from dataclasses import replace
import threading
from concurrent.futures import ThreadPoolExecutor

import pytest

from core.beichen_hub.contracts import (
    AbilityProtocol, CapabilitySideEffect, ProtocolBinding, ProtocolNode, ProtocolNodeType,
    ProtocolRuntimeStatus, new_execution_id,
)
from core.beichen_hub.sequence_protocol.composition_profile import validate_structure, validate_data_bindings
from core.beichen_hub.sequence_protocol.dispatcher import (
    CapabilityExecutorNodePort, ProtocolNodeDispatcher, ProtocolNodeDispatchResult, ProtocolNodeDispatchStatus,
)
from core.beichen_hub.sequence_protocol.invocation_journal import SQLiteProtocolInvocationJournal
from core.beichen_hub.sequence_protocol.node_arguments import PROTOCOL_INPUTS, resolve_node_arguments
from core.beichen_hub.sequence_protocol.runtime import ProtocolRuntime

from .test_sequence_protocol_dispatcher import _runtime, _tool_catalog, _trusted_tool_context
from .test_capability_executor import FunctionHandler, RecordingRecorder, definition, setup_executor
from core.beichen_hub.capabilities.provider import CapabilityRegistration


def _node(identifier, bindings=None, *, kind="tool"):
    return ProtocolNode.model_validate({
        "node_id": identifier, "node_type": kind, "title": identifier,
        **({"interface_ref": {"kind": "tool", "ref_id": "synthetic.effect"}} if kind == "tool" else {}),
        "metadata": {"argument_bindings": bindings} if bindings is not None else {},
    })


def _graph():
    protocol = AbilityProtocol(protocol_id="synthetic.binding_domains", protocol_name="Binding domains",
        description="Colliding inputs and outputs remain independently bound.", entry_node="first",
        nodes=[
            _node("first", {"input": {"context_key": "target"}}),
            _node("second", {"input": {"context_key": "target"},
                             "first": {"node_output": {"node_id": "first", "path": ["value"]}}}),
            _node("done", {"input": {"context_key": "target"},
                           "first": {"node_output": {"node_id": "first", "path": ["value"]}},
                           "second": {"node_output": {"node_id": "second", "path": ["value"]}}}, kind="output"),
        ], bindings=[ProtocolBinding(from_node="first", to_node="second"),
                     ProtocolBinding(from_node="second", to_node="done")])
    validate_structure(protocol)
    validate_data_bindings(protocol, {})
    return protocol


def _completed(output, identifier):
    return ProtocolNodeDispatchResult(ProtocolNodeDispatchStatus.COMPLETED,
        "owner_completed", "Owner completed.", output=output,
        child_receipt={"receipt_type": "synthetic_owner", "id": identifier})


class _CollisionOwner:
    def __init__(self, *, awaiting=False):
        self.awaiting = awaiting
        self.calls = []

    def dispatch(self, request):
        arguments = resolve_node_arguments(request.node, request.context)
        self.calls.append((request.node.node_id, arguments))
        assert arguments["input"] == {"value": "original"}
        if request.node.node_id == "first":
            # Neither a mutable argument nor a hostile returned field can
            # replace the runtime-owned binding namespaces.
            arguments["input"]["value"] = "changed argument"
            request.context[PROTOCOL_INPUTS]["target"]["value"] = "changed request"
            return _completed({"target": "legacy output", "value": {"nested": "first"},
                               "_protocol_inputs": {"target": "forged"}}, "first")
        assert request.context["target"] == "legacy output"
        assert arguments["first"] == {"nested": "first"}
        if self.awaiting and request.pending_child_receipt is None:
            return ProtocolNodeDispatchResult(ProtocolNodeDispatchStatus.AWAITING_CHILD,
                "owner_admitted", "Owner admitted.", child_receipt={"receipt_type": "synthetic_pending", "id": "second"})
        return _completed({"first": {"value": "forged node"}, "value": "second"}, "second")


def test_explicit_domains_survive_collisions_and_preserve_implicit_context():
    protocol, owner = _graph(), _CollisionOwner()
    runtime = _runtime(protocol, dispatcher=ProtocolNodeDispatcher({ProtocolNodeType.TOOL: owner}))
    initial = {"target": {"value": "original"}, "first": {"value": "input collision"}}
    result = runtime.run(protocol.protocol_id, initial)
    assert result.status == ProtocolRuntimeStatus.COMPLETED
    assert result.output == {"input": {"value": "original"}, "first": {"nested": "first"}, "second": "second"}
    assert initial["target"] == {"value": "original"}


@pytest.mark.parametrize("legacy", [False, True])
def test_binding_domains_resume_from_durable_new_and_legacy_checkpoints(tmp_path, legacy):
    class Journal(SQLiteProtocolInvocationJournal):
        def suspend(self, invocation_id, checkpoint):
            if legacy:
                checkpoint = {key: value for key, value in checkpoint.items()
                              if key not in {"binding_context_version", "node_outputs"}}
            return super().suspend(invocation_id, checkpoint)

    protocol, owner = _graph(), _CollisionOwner(awaiting=True)
    dispatcher = ProtocolNodeDispatcher({ProtocolNodeType.TOOL: owner})
    path = tmp_path / "protocol.sqlite3"
    runtime = _runtime(protocol, dispatcher=dispatcher, invocation_journal=Journal(path))
    _, catalog = _tool_catalog("synthetic.effect", "synthetic_effect", 1)
    context = _trusted_tool_context(catalog)
    admitted = runtime.run(protocol.protocol_id, {"target": {"value": "original"}}, owner_context=context)
    assert admitted.status == ProtocolRuntimeStatus.AWAITING_CHILD
    runtime.stop()
    restarted = ProtocolRuntime(registry=runtime.registry, node_dispatcher=dispatcher,
        invocation_journal=SQLiteProtocolInvocationJournal(path))
    restarted.start()
    result = restarted.resume(admitted.invocation_id,
        owner_context=replace(context, current_execution_id=new_execution_id()))
    assert result.status == ProtocolRuntimeStatus.COMPLETED
    assert result.output == {"input": {"value": "original"}, "first": {"nested": "first"}, "second": "second"}
    assert [identifier for identifier, _ in owner.calls] == ["first", "second", "second"]


def test_loop_binds_frozen_input_and_latest_completed_node_attempt():
    protocol = AbilityProtocol(protocol_id="synthetic.loop_bindings", protocol_name="Loop bindings",
        description="A branch returns to one node without changing input provenance.", entry_node="step",
        metadata={"loop_limits": {"max_steps": 12, "max_node_visits": 3}},
        nodes=[_node("step", {"value": {"context_key": "value"}}), _node("branch", kind="condition"),
               _node("done", {"input": {"context_key": "value"},
                              "attempt": {"node_output": {"node_id": "step", "path": ["value"]}}}, kind="output")],
        bindings=[ProtocolBinding(from_node="step", to_node="branch"),
                  ProtocolBinding(from_node="branch", to_node="step", label="again"),
                  ProtocolBinding(from_node="branch", to_node="done", is_default=True)])
    validate_structure(protocol)
    validate_data_bindings(protocol, {})

    class Owner:
        def dispatch(self, request):
            assert resolve_node_arguments(request.node, request.context) == {"value": 91}
            return _completed({"value": request.node_attempt, "route": "again" if request.node_attempt == 1 else "done"}, str(request.node_attempt))

    result = _runtime(protocol, dispatcher=ProtocolNodeDispatcher({ProtocolNodeType.TOOL: Owner()})).run(
        protocol.protocol_id, {"value": 91})
    assert result.status == ProtocolRuntimeStatus.COMPLETED
    assert result.output == {"input": 91, "attempt": 2}


def test_cancelled_resume_keeps_admitted_child_unknown_and_never_reissues():
    protocol, owner = _graph(), _CollisionOwner(awaiting=True)
    runtime = _runtime(protocol, dispatcher=ProtocolNodeDispatcher({ProtocolNodeType.TOOL: owner}))
    _, catalog = _tool_catalog("synthetic.effect", "synthetic_effect", 1)
    context = _trusted_tool_context(catalog)
    admitted = runtime.run(protocol.protocol_id, {"target": {"value": "original"}}, owner_context=context)
    result = runtime.resume(admitted.invocation_id,
        owner_context=replace(context, current_execution_id=new_execution_id()), cancellation_check=lambda: True)
    assert result.status == ProtocolRuntimeStatus.UNCERTAIN
    assert result.reason_code == "protocol_cancelled_effect_unknown"
    assert result.node_receipts[-1] == {"receipt_type": "synthetic_pending", "id": "second"}
    assert [identifier for identifier, _ in owner.calls] == ["first", "second"]
    with pytest.raises(ValueError, match="no resumable child checkpoint"):
        runtime.resume(admitted.invocation_id, owner_context=context)


@pytest.mark.parametrize("kind", ["output", "tool"])
def test_cancel_before_first_node_never_invokes_owner(kind):
    node = _node("first", kind=kind)
    protocol = AbilityProtocol(protocol_id="synthetic.cancel_before", protocol_name="Cancel before",
        description="No owner starts after prior cancellation.", entry_node="first", nodes=[node])

    class Owner:
        def dispatch(self, request):
            raise AssertionError("cancelled node was dispatched")

    result = _runtime(protocol, dispatcher=ProtocolNodeDispatcher({ProtocolNodeType.TOOL: Owner()})).run(
        protocol.protocol_id, cancellation_check=lambda: True)
    assert result.status == ProtocolRuntimeStatus.BLOCKED
    assert result.reason_code == "protocol_cancelled_before_execution"
    assert result.guard_state.step_count == 0
    assert result.node_receipts == []


@pytest.mark.parametrize("owner_status,expected", [
    (ProtocolNodeDispatchStatus.COMPLETED, ProtocolRuntimeStatus.CANCELLED_PARTIAL),
    (ProtocolNodeDispatchStatus.UNCERTAIN, ProtocolRuntimeStatus.UNCERTAIN),
    (ProtocolNodeDispatchStatus.AWAITING_CHILD, ProtocolRuntimeStatus.UNCERTAIN),
    (ProtocolNodeDispatchStatus.CANCELLED_PARTIAL, ProtocolRuntimeStatus.CANCELLED_PARTIAL),
])
def test_cancel_during_owner_preserves_actual_completion_or_unknown_receipt(owner_status, expected):
    cancelled = False

    class Owner:
        def dispatch(self, request):
            nonlocal cancelled
            cancelled = True
            return ProtocolNodeDispatchResult(owner_status, "owner_status", "Actual owner receipt.",
                output={"saved": True}, child_receipt={"receipt_type": "test_effect", "id": "real-child"})

    protocol = _graph()
    result = _runtime(protocol, dispatcher=ProtocolNodeDispatcher({ProtocolNodeType.TOOL: Owner()})).run(
        protocol.protocol_id, cancellation_check=lambda: cancelled)
    assert result.status == expected
    assert result.node_receipts == [{"receipt_type": "test_effect", "id": "real-child"}]
    if owner_status in {ProtocolNodeDispatchStatus.COMPLETED, ProtocolNodeDispatchStatus.CANCELLED_PARTIAL}:
        assert result.output == {"saved": True}
    assert all(step.node_id == "first" for step in result.steps)


def test_cancellation_after_terminal_linearization_does_not_rewrite_completion():
    cancelled = False

    # The volatile journal has the same finish contract; no background task is
    # needed to place this cancellation after the final observation precisely.
    from core.beichen_hub.sequence_protocol.invocation_journal import InMemoryProtocolInvocationJournal
    journal = InMemoryProtocolInvocationJournal()
    finish = journal.finish

    def terminal(invocation_id, *, status, output_hash=None):
        nonlocal cancelled
        cancelled = True
        finish(invocation_id, status=status, output_hash=output_hash)

    journal.finish = terminal
    node = _node("done", kind="output")
    protocol = AbilityProtocol(protocol_id="synthetic.completed_race", protocol_name="Completed race",
        description="The durable completion wins a later cancellation.", entry_node="done", nodes=[node])
    result = _runtime(protocol, invocation_journal=journal).run(protocol.protocol_id, {"answer": 42},
        cancellation_check=lambda: cancelled)
    assert cancelled and result.status == ProtocolRuntimeStatus.COMPLETED
    assert result.output == {"answer": 42}


def test_cancelled_tool_wait_preserves_unknown_then_late_owner_effect(tmp_path):
    started, release, cancelled, reconciled = (threading.Event() for _ in range(4))
    effects = []

    class Recorder(RecordingRecorder):
        def record_tool_late_result(self, *args, **kwargs):
            super().record_tool_late_result(*args, **kwargs)
            reconciled.set()

    def effect(arguments, context):
        assert context.current_execution_request.execution_id == context.current_execution_id
        started.set()
        assert release.wait(10)
        effects.append("committed")
        return {"value": 1}

    handler = FunctionHandler(effect)
    registration = CapabilityRegistration(definition=definition("synthetic.effect", "synthetic_effect").model_copy(
        update={"side_effect": CapabilitySideEffect.WRITE}), handler=handler)
    registry, executor, recorder, _, context = setup_executor(tmp_path, [registration], recorder=Recorder())
    context = replace(context, current_execution_id=new_execution_id(), cancellation_check=cancelled.is_set)
    protocol = AbilityProtocol(protocol_id="synthetic.late_effect", protocol_name="Late effect",
        description="Cancellation stops waiting, not an already running effect.", entry_node="effect",
        nodes=[_node("effect", {"value": {"literal": 1}}), _node("done", kind="output")],
        bindings=[ProtocolBinding(from_node="effect", to_node="done")])
    port = CapabilityExecutorNodePort(executor=executor, context_factory=lambda request: request.owner_context,
        argument_resolver=lambda request: resolve_node_arguments(request.node, request.context))
    runtime = _runtime(protocol, dispatcher=ProtocolNodeDispatcher({ProtocolNodeType.TOOL: port}))
    try:
        with ThreadPoolExecutor(max_workers=1) as pool:
            future = pool.submit(runtime.run, protocol.protocol_id, owner_context=context,
                                 cancellation_check=cancelled.is_set)
            try:
                assert started.wait(10)
                cancelled.set()
                result = future.result(timeout=10)
                assert result.status == ProtocolRuntimeStatus.UNCERTAIN
                assert result.node_receipts[0]["status"] == "cancelled"
                assert effects == []
            finally:
                release.set()
            assert reconciled.wait(10)
        assert effects == ["committed"] and handler.calls == 1
        assert len(recorder.late) == 1
        assert result.node_receipts[0]["status"] == "cancelled"
        with pytest.raises(ValueError, match="no resumable child checkpoint"):
            runtime.resume(result.invocation_id, owner_context=context)
    finally:
        release.set()
        executor.stop()
        registry.stop()


def test_executor_safe_boundary_cancellation_is_known_no_effect(tmp_path):
    handler = FunctionHandler(lambda arguments, context: {"value": 1})
    registration = CapabilityRegistration(definition=definition("synthetic.effect", "synthetic_effect"), handler=handler)
    registry, executor, _, _, context = setup_executor(tmp_path, [registration])
    context = replace(context, current_execution_id=new_execution_id(), effect_gate=lambda: "paused_before_effect")
    node = _node("effect", {"value": {"literal": 1}})
    protocol = AbilityProtocol(protocol_id="synthetic.before_effect", protocol_name="Before effect",
        description="The executor proves a handler was not started.", entry_node="effect", nodes=[node])
    port = CapabilityExecutorNodePort(executor=executor, context_factory=lambda request: request.owner_context,
        argument_resolver=lambda request: resolve_node_arguments(request.node, request.context))
    try:
        result = _runtime(protocol, dispatcher=ProtocolNodeDispatcher({ProtocolNodeType.TOOL: port})).run(
            protocol.protocol_id, owner_context=context)
        assert result.status == ProtocolRuntimeStatus.BLOCKED
        assert result.reason_code == "protocol_cancelled_before_execution"
        assert result.node_receipts[0]["status"] == "cancelled"
        assert handler.calls == 0
    finally:
        executor.stop()
        registry.stop()
