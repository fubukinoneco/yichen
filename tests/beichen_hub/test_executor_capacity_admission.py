"""Original synthetic executor fixtures; no native identity or M4 evidence."""
from __future__ import annotations

import threading
import time
from dataclasses import replace

from core.beichen_hub import (
    CapabilitiesConfig, CapabilityRegistration, InMemoryToolExecutionRepository,
    ToolCallItem, ToolExecutionStatus,
)
from core.beichen_hub.capabilities.execution_evidence import ToolEffectReceipt, ToolEffectStage
from core.beichen_hub.capabilities.provider import CapabilityHandlerResult
from core.beichen_hub.contracts import CapabilitySideEffect, canonical_json_hash, new_invocation_id, new_run_id, utc_now
from core.beichen_hub.errors import (
    HUB_CAPABILITY_EXECUTION_TIMEOUT, HUB_CAPABILITY_EXECUTOR_DEGRADED, HubRuntimeError,
)

from .test_capability_executor import FunctionHandler, definition, setup_executor


class _StageRepository(InMemoryToolExecutionRepository):
    def __init__(self):
        super().__init__()
        self.stages = []

    def record_effect_stage(self, request, stage, *, receipt=None):
        super().record_effect_stage(request, stage, receipt=receipt)
        self.stages.append((request.execution_id, stage))


def _leaf(values):
    def execute(arguments, context):
        values.append(arguments["value"])
        output = {"value": arguments["value"]}
        return CapabilityHandlerResult(output=output, effect_receipt=ToolEffectReceipt(
            receipt_id=f"synthetic-capacity:{context.current_execution_id}", owner_id="synthetic.capacity",
            effect_identity=f"synthetic-value:{context.current_execution_id}", committed_at=utc_now(),
            result_ref=f"synthetic-values:{context.current_execution_id}", result_hash=canonical_json_hash(output)))
    return CapabilityRegistration(definition=definition("test.capacity_leaf", "test_capacity_leaf").model_copy(
        update={"side_effect": CapabilitySideEffect.WRITE}), handler=FunctionHandler(execute))


def _nested(executor, tool_name, arguments, context):
    return executor.execute_ordered([ToolCallItem(tool_name=tool_name, arguments=arguments)],
        catalog=context.catalog_snapshot, context=replace(context, current_execution_id=None)).results[0]


def _forward(result):
    if result.status != ToolExecutionStatus.SUCCEEDED:
        raise HubRuntimeError(result.error_code, result.error_message)
    return result.output


def _unstarted(repository, results):
    assert results and all(item.error_code == HUB_CAPABILITY_EXECUTOR_DEGRADED for item in results)
    for result in results:
        stages = [stage for execution_id, stage in repository.stages if execution_id == result.execution_id]
        assert stages == [ToolEffectStage.PREPARED]
        assert "No handler was dispatched" in result.error_message


def test_default_pool_two_nested_parents_reject_before_leaf_start_and_recover(tmp_path):
    repository, values, box, leaf_results = _StageRepository(), [], {}, []
    both_middle = threading.Barrier(2)
    both_attempted, results_lock = threading.Event(), threading.Lock()

    def middle(arguments, context):
        both_middle.wait(timeout=1.5)
        result = _nested(box["executor"], "test_capacity_leaf", arguments, context)
        with results_lock:
            leaf_results.append(result)
            if len(leaf_results) == 2:
                both_attempted.set()
        assert both_attempted.wait(timeout=1.5)
        return _forward(result)

    def parent(arguments, context):
        return _forward(_nested(box["executor"], "test_capacity_middle", arguments, context))

    config = CapabilitiesConfig(default_timeout_seconds=2, cancellation_poll_seconds=0.005)
    assert config.worker_threads == 4
    registrations = (_leaf(values), CapabilityRegistration(
        definition=definition("test.capacity_middle", "test_capacity_middle"), handler=FunctionHandler(middle)),
        *(CapabilityRegistration(definition=definition(f"test.capacity_parent_{index}", f"test_capacity_parent_{index}"),
            handler=FunctionHandler(parent)) for index in range(2)))
    registry, executor, _, catalog, context = setup_executor(tmp_path, registrations, config=config, repository=repository)
    box["executor"] = executor
    results, errors = [], []

    def invoke(index):
        try:
            results.append(executor.execute_ordered([ToolCallItem(tool_name=f"test_capacity_parent_{index}",
                arguments={"value": index})], catalog=catalog,
                context=replace(context, run_id=new_run_id(), invocation_id=new_invocation_id())).results[0])
        except Exception as exc:
            errors.append(exc)

    callers = [threading.Thread(target=invoke, args=(index,), daemon=True) for index in range(2)]
    try:
        for caller in callers:
            caller.start()
        for caller in callers:
            caller.join(timeout=3)
        assert not errors and not any(caller.is_alive() for caller in callers)
        assert len(results) == 2 and all(result.error_code == HUB_CAPABILITY_EXECUTOR_DEGRADED for result in results)
        _unstarted(repository, leaf_results)
        assert not values
        assert executor.health()["active_executions"] == executor.health()["abandoned_running_executions"] == 0
        recovered = _nested(executor, "test_capacity_leaf", {"value": 3}, context)
        assert recovered.status == ToolExecutionStatus.SUCCEEDED and values == [3]
    finally:
        both_middle.abort()
        both_attempted.set()
        for caller in callers:
            caller.join(timeout=3)
        executor.stop()
        registry.stop()


def test_one_worker_nested_call_is_not_queued_and_capacity_is_reusable(tmp_path):
    repository, values, box, leaf_results = _StageRepository(), [], {}, []

    def parent(arguments, context):
        result = _nested(box["executor"], "test_capacity_leaf", arguments, context)
        leaf_results.append(result)
        return _forward(result)

    registry, executor, _, _, context = setup_executor(tmp_path, (_leaf(values), CapabilityRegistration(
        definition=definition("test.capacity_parent", "test_capacity_parent"), handler=FunctionHandler(parent))),
        config=CapabilitiesConfig(worker_threads=1, default_timeout_seconds=1, cancellation_poll_seconds=0.005),
        repository=repository)
    box["executor"] = executor
    try:
        rejected = _nested(executor, "test_capacity_parent", {"value": 1}, context)
        assert rejected.error_code == HUB_CAPABILITY_EXECUTOR_DEGRADED
        _unstarted(repository, leaf_results)
        assert not values
        assert executor.health()["active_executions"] == executor.health()["abandoned_running_executions"] == 0
        recovered = _nested(executor, "test_capacity_leaf", {"value": 2}, context)
        assert recovered.status == ToolExecutionStatus.SUCCEEDED and values == [2]
    finally:
        executor.stop()
        registry.stop()


def test_abandoned_worker_and_active_waiter_share_exact_original_capacity(tmp_path):
    repository, values = _StageRepository(), []
    release_slow, release_hold, entered_hold = threading.Event(), threading.Event(), threading.Event()
    slow = FunctionHandler(lambda arguments, context: (release_slow.wait(timeout=2), {"value": arguments["value"]})[1])

    def hold(arguments, context):
        entered_hold.set()
        assert release_hold.wait(timeout=2)
        return {"value": arguments["value"]}

    registry, executor, recorder, _, context = setup_executor(tmp_path, (_leaf(values),
        CapabilityRegistration(definition=definition("test.capacity_slow", "test_capacity_slow", timeout_seconds=0.02), handler=slow),
        CapabilityRegistration(definition=definition("test.capacity_hold", "test_capacity_hold"), handler=FunctionHandler(hold))),
        config=CapabilitiesConfig(worker_threads=2, default_timeout_seconds=2, cancellation_poll_seconds=0.005), repository=repository)
    hold_results = []
    caller = threading.Thread(target=lambda: hold_results.append(_nested(executor, "test_capacity_hold", {"value": 1}, context)), daemon=True)
    try:
        timed_out = _nested(executor, "test_capacity_slow", {"value": 0}, context)
        assert timed_out.error_code == HUB_CAPABILITY_EXECUTION_TIMEOUT
        health = executor.health()
        assert (health["active_executions"], health["abandoned_running_executions"]) == (0, 1)
        caller.start()
        assert entered_hold.wait(timeout=1)
        busy = _nested(executor, "test_capacity_leaf", {"value": 2}, context)
        _unstarted(repository, [busy])
        assert not values
        release_slow.set()
        deadline = time.monotonic() + 1
        while (not recorder.late or executor.health()["abandoned_running_executions"]) and time.monotonic() < deadline:
            time.sleep(0.005)
        assert recorder.late[0][1]["output"] == {"value": 0}
        health = executor.health()
        assert (health["active_executions"], health["abandoned_running_executions"]) == (1, 0)
        recovered = _nested(executor, "test_capacity_leaf", {"value": 3}, context)
        assert recovered.status == ToolExecutionStatus.SUCCEEDED and values == [3]
        release_hold.set()
        caller.join(timeout=3)
        assert not caller.is_alive() and hold_results[0].status == ToolExecutionStatus.SUCCEEDED
        health = executor.health()
        assert (health["active_executions"], health["abandoned_running_executions"]) == (0, 0)
    finally:
        release_slow.set()
        release_hold.set()
        if caller.ident is not None:
            caller.join(timeout=3)
        executor.stop()
        registry.stop()
