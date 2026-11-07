from __future__ import annotations

import time
from types import SimpleNamespace
import pytest

from core.beichen_hub import LogicalWorkThreadRef
from core.beichen_hub.capabilities.yichen_gateway import (
    CURRENT_CAPABILITIES_SHORTCUT,
    CURRENT_CAPABILITIES_TOOL_ID,
    DESCRIBE_OPERATION,
    INVOKE_OPERATION,
    MODULE_COMMANDS_TOOL_ID,
    PREPARE_OPERATION,
    SEARCH_OPERATION,
    WORKBENCH_TASK_BIND_OPERATION,
    WORKBENCH_TASK_SUBMIT_TOOL_ID,
    YichenGatewayCapabilityProvider,
    _resolve_registry_prompt_output,
)
from core.beichen_hub.contracts import (
    CapabilityInvocationTarget,
    CapabilityPolicyOutcome,
    ToolExecutionRequest,
    canonical_json_hash,
)
from core.beichen_hub.prompting.ai_avatar import (
    AI_AVATAR_CONTROL_PROMPT_TOKEN,
    resolve_ai_avatar_prompt_reference,
)


RUN_ID = "run_" + "1" * 32
CALL_ID = "call_" + "2" * 32
LOCAL_TASK_ID = "batk_" + "3" * 32
LOGICAL_THREAD = LogicalWorkThreadRef(thread_id="lwt_" + "4" * 32, generation=2)
GENERIC_INVOKE = "yichen_invoke_tool"


class _AgentTasks:
    def __init__(self) -> None:
        self.created: dict[str, object] | None = None
        self.failures: list[tuple[str, str]] = []

    def create_waiting_task(self, **arguments):
        self.created = arguments
        return SimpleNamespace(task_id=arguments["task_id"])

    def mark_submission_failed(self, task_id: str, *, failure_summary: str):
        self.failures.append((task_id, failure_summary))
        return SimpleNamespace(task_id=task_id)


class _Bridge:
    def __init__(self, invoke_result: dict[str, object]) -> None:
        self.invoke_result = invoke_result
        self.calls: list[tuple[str, str, dict[str, object]]] = []

    def request(self, run_id: str, operation: str, payload: dict[str, object]):
        self.calls.append((run_id, operation, payload))
        tool_id = str(
            payload.get("query")
            or payload.get("tool_id")
            or WORKBENCH_TASK_SUBMIT_TOOL_ID
        )
        catalog = {"generation": 7, "catalog_hash": "a" * 64}
        if operation == SEARCH_OPERATION:
            return {
                "catalog": catalog,
                "packages": [
                    {
                        "package_id": "yichen.workbench",
                        "version": "2.0.0",
                        "display_name": "LLM Workbench",
                        "summary": "V2 task facade.",
                        "tool_ids": [tool_id],
                    }
                ],
                "tools": [
                    {
                        "tool_id": tool_id,
                        "package_id": "yichen.workbench",
                        "version": "2.0.0",
                        "display_name": "Submit task",
                        "summary": "Submit one complete task.",
                        "execution_mode": "immediate",
                        "side_effect": "write",
                        "risk": "routine",
                        "confirmation_policy": "not_required",
                    }
                ],
                "total": 1,
                "truncated": False,
                "next_cursor": None,
            }
        if operation == DESCRIBE_OPERATION:
            return {
                "receipt": {
                    "disclosure_id": "disc-01",
                    "tool_id": tool_id,
                    "definition_hash": "b" * 64,
                    "catalog": catalog,
                    "issued_at_unix_ms": 1,
                    "expires_at_unix_ms": int(time.time() * 1000) + 60_000,
                },
                "definition": {"tool_id": tool_id, "input_schema": {"type": "object"}},
            }
        if operation == PREPARE_OPERATION:
            return {
                "preparation_id": "prep-01",
                "status": "ready",
                "confirmation": None,
                "expires_at_unix_ms": int(time.time() * 1000) + 60_000,
            }
        if operation == WORKBENCH_TASK_BIND_OPERATION:
            return {
                "local_task_id": LOCAL_TASK_ID,
                "caller_idempotency_key": "beichen-submit-" + CALL_ID,
                "external_task_ref": "beichen-task:" + CALL_ID,
            }
        if operation == INVOKE_OPERATION:
            return self.invoke_result
        raise AssertionError(operation)


def _submit_arguments() -> dict[str, object]:
    return {
        "goal": "Inspect the target and produce the complete result.",
        "acceptance_contract": {
            "summary": "The target is updated and verified.",
            "criteria": ["The result satisfies the requested contract."],
        },
        "context": {"source": "beichen"},
        "task_file_refs": ["managed:file/input-1"],
        "asset_refs": ["asset:image-1"],
        "business_input": {"target_ref": "target:table-1"},
        "short_name": "检查任务",
    }


def _invoke_arguments() -> dict[str, object]:
    return {
        "call": {
            "tool_id": WORKBENCH_TASK_SUBMIT_TOOL_ID,
            "arguments": _submit_arguments(),
        },
    }


def _context() -> SimpleNamespace:
    target = CapabilityInvocationTarget(
        tool_id=WORKBENCH_TASK_SUBMIT_TOOL_ID,
        definition_hash="b" * 64,
        catalog_generation=7,
        catalog_hash="a" * 64,
        input_schema={"type": "object"},
    )
    return SimpleNamespace(
        run_id=RUN_ID,
        source=SimpleNamespace(metadata={}),
        confirmation_grant=None,
        logical_work_thread=LOGICAL_THREAD,
        invocation_grants={
            GENERIC_INVOKE: SimpleNamespace(
                invocation_projection=SimpleNamespace(targets=(target,))
            )
        },
    )


def _request(arguments: dict[str, object]) -> ToolExecutionRequest:
    return ToolExecutionRequest(
        execution_id="exec_" + "5" * 32,
        run_id=RUN_ID,
        invocation_id="inv_" + "6" * 32,
        tool_call_id=CALL_ID,
        item_index=0,
        capability_id="beichen.yichen.invoke_tool",
        llm_name=GENERIC_INVOKE,
        arguments=arguments,
        arguments_hash=canonical_json_hash(arguments),
        catalog_generation=1,
        catalog_hash="c" * 64,
    )


def _registration(bridge: _Bridge, tasks: _AgentTasks, name: str):
    return next(
        registration
        for registration in YichenGatewayCapabilityProvider(
            bridge,
            agent_task_registry_provider=lambda: tasks,
        ).load()
        if registration.definition.llm_name == name
    )


def test_v2_submit_is_not_registered_as_a_local_beichen_shortcut() -> None:
    tasks = _AgentTasks()
    names = {
        item.definition.llm_name
        for item in YichenGatewayCapabilityProvider(
            _Bridge({}),
            agent_task_registry_provider=lambda: tasks,
        ).load()
    }
    assert "yichen_workbench_task_submit" not in names
    assert GENERIC_INVOKE in names


def test_v2_submit_binds_before_invoke_and_projects_internal_ids() -> None:
    tasks = _AgentTasks()
    bridge = _Bridge(
        {
            "status": "succeeded",
            "output": {
                "operation": "llm.task.submit.result",
                "local_task_id": LOCAL_TASK_ID,
                "admitted": True,
                "disposition": "admitted",
                "lifecycle_state": "queued",
                "retryable": False,
                "retry_after_unix_ms": None,
                "display": "Task admitted.",
                "error": None,
            },
        }
    )
    registration = _registration(bridge, tasks, GENERIC_INVOKE)
    arguments = _invoke_arguments()
    decision = registration.guard.evaluate(
        _request(arguments), registration.definition, _context()
    )
    assert decision.outcome == CapabilityPolicyOutcome.ALLOW
    result = registration.handler.execute(arguments, _context())
    assert isinstance(result, dict)
    assert result["output"] == {
        "local_task_id": LOCAL_TASK_ID,
        "admitted": True,
        "disposition": "admitted",
        "lifecycle_state": "queued",
        "retryable": False,
        "retry_after_unix_ms": None,
        "display": "Task admitted.",
        "error": None,
    }
    assert "execution_ref" not in repr(result)
    assert "terminal_response_text" not in result
    operations = [operation for _, operation, _ in bridge.calls]
    assert operations == [
        SEARCH_OPERATION,
        DESCRIBE_OPERATION,
        PREPARE_OPERATION,
        WORKBENCH_TASK_BIND_OPERATION,
        INVOKE_OPERATION,
    ]
    bind_payload = bridge.calls[3][2]
    assert bind_payload == {
        "call_id": CALL_ID,
        "owner_run_id": RUN_ID,
        "logical_work_thread_ref": LOGICAL_THREAD.model_dump(mode="json"),
        "task_summary": arguments["call"]["arguments"]["goal"],
        "display_name": "检查任务",
        "business_target_ref": "target:table-1",
    }
    assert tasks.created is not None
    assert tasks.created["wait_seconds"] is None
    assert tasks.created["task_kind"] == "workbench_task"
    assert tasks.created["task_id"] == LOCAL_TASK_ID


def test_v2_transport_uncertainty_keeps_the_local_wait_unsettled() -> None:
    tasks = _AgentTasks()
    bridge = _Bridge({"status": "uncertain", "error": {"code": "transport_unknown"}})
    registration = _registration(bridge, tasks, GENERIC_INVOKE)
    arguments = _invoke_arguments()
    registration.guard.evaluate(
        _request(arguments), registration.definition, _context()
    )
    result = registration.handler.execute(arguments, _context())
    assert result["status"] == "uncertain"
    assert result["local_task_id"] == LOCAL_TASK_ID
    assert tasks.failures == []


def test_v2_explicit_rejection_settles_the_local_wait_as_failed() -> None:
    tasks = _AgentTasks()
    bridge = _Bridge(
        {
            "status": "succeeded",
            "output": {
                "operation": "llm.task.submit.result",
                "local_task_id": LOCAL_TASK_ID,
                "admitted": False,
                "disposition": "rejected",
                "lifecycle_state": None,
                "retryable": False,
                "retry_after_unix_ms": None,
                "display": "Task rejected.",
                "error": {"code": "llm.workbench.task_request_invalid"},
            },
        }
    )
    registration = _registration(bridge, tasks, GENERIC_INVOKE)
    arguments = _invoke_arguments()
    registration.guard.evaluate(
        _request(arguments), registration.definition, _context()
    )
    result = registration.handler.execute(arguments, _context())
    assert result["output"]["admitted"] is False
    assert tasks.failures and tasks.failures[0][0] == LOCAL_TASK_ID


def test_v2_retryable_rejection_keeps_the_local_wait_unsettled() -> None:
    tasks = _AgentTasks()
    bridge = _Bridge(
        {
            "status": "succeeded",
            "output": {
                "operation": "llm.task.submit.result",
                "local_task_id": LOCAL_TASK_ID,
                "admitted": False,
                "disposition": "agent_name_pool_exhausted",
                "lifecycle_state": None,
                "retryable": True,
                "retry_after_unix_ms": 1_800_000_000_000,
                "display": "Waiting for a MainAgent name.",
                "error": {"code": "agent_name_pool_exhausted"},
            },
        }
    )
    registration = _registration(bridge, tasks, GENERIC_INVOKE)
    arguments = _invoke_arguments()
    registration.guard.evaluate(
        _request(arguments), registration.definition, _context()
    )
    result = registration.handler.execute(arguments, _context())

    assert result["output"]["admitted"] is False
    assert result["output"]["retryable"] is True
    assert tasks.failures == []


def test_v2_pending_submission_receipt_keeps_the_local_wait_unsettled() -> None:
    tasks = _AgentTasks()
    bridge = _Bridge(
        {
            "status": "succeeded",
            "output": {
                "operation": "llm.task.submit.result",
                "local_task_id": LOCAL_TASK_ID,
                "admitted": None,
                "disposition": "submission_pending",
                "lifecycle_state": None,
                "retryable": True,
                "retry_after_unix_ms": None,
                "display": "Submission recovery is pending.",
                "error": {
                    "code": "llm.workbench.request_timed_out",
                    "message": "提交结果未知，宿主正在使用原任务键恢复，请勿重复提交。",
                },
            },
        }
    )
    registration = _registration(bridge, tasks, GENERIC_INVOKE)
    arguments = _invoke_arguments()
    registration.guard.evaluate(
        _request(arguments), registration.definition, _context()
    )
    result = registration.handler.execute(arguments, _context())

    assert result["output"]["admitted"] is None
    assert result["output"]["disposition"] == "submission_pending"
    assert tasks.failures == []


def test_v2_binding_keeps_full_legal_goal_while_local_summary_is_bounded() -> None:
    tasks = _AgentTasks()
    bridge = _Bridge(
        {
            "status": "succeeded",
            "output": {
                "operation": "llm.task.submit.result",
                "local_task_id": LOCAL_TASK_ID,
                "admitted": True,
                "disposition": "admitted",
                "lifecycle_state": "queued",
                "retryable": False,
                "retry_after_unix_ms": None,
                "display": None,
                "error": None,
            },
        }
    )
    registration = _registration(bridge, tasks, GENERIC_INVOKE)
    arguments = _invoke_arguments()
    arguments["call"]["arguments"]["goal"] = "长" * 5000
    registration.guard.evaluate(
        _request(arguments), registration.definition, _context()
    )
    registration.handler.execute(arguments, _context())
    assert bridge.calls[3][2]["task_summary"] == arguments["call"]["arguments"]["goal"]
    assert tasks.created is not None
    assert len(str(tasks.created["task_summary"])) == 4096


def test_current_capabilities_is_a_zero_argument_projected_registry_entry() -> None:
    tasks = _AgentTasks()
    bridge = _Bridge({"status": "succeeded", "output": {"content": "summary"}})
    registration = _registration(bridge, tasks, CURRENT_CAPABILITIES_SHORTCUT)
    arguments: dict[str, object] = {}
    request = _request(arguments).model_copy(
        update={
            "capability_id": "beichen.yichen.current_capabilities",
            "llm_name": CURRENT_CAPABILITIES_SHORTCUT,
        }
    )
    decision = registration.guard.evaluate(request, registration.definition, _context())
    assert decision.outcome == CapabilityPolicyOutcome.ALLOW
    result = registration.handler.execute(arguments, _context())
    assert result["output"]["content"] == "summary"
    assert bridge.calls[0][2]["query"] == CURRENT_CAPABILITIES_TOOL_ID
    assert bridge.calls[2][2]["arguments"] == {}


@pytest.mark.parametrize("entrypoint", ["shortcut", "direct", "module_commands"])
@pytest.mark.parametrize("mode,profile", [
    ("live2d", "live2d.hiyori"),
    ("vrm3d", "vrm3d.standard"),
    ("desktop_pet", "desktop_pet.codex_v2"),
    ("off", "off"),
    ("live2d", "vrm3d.standard"),
    (None, None),
])
def test_registry_tools_resolve_dynamic_avatar_with_each_call_context(
    entrypoint: str, mode: str | None, profile: str | None,
) -> None:
    template = f"AI 形象动作控制：{AI_AVATAR_CONTROL_PROMPT_TOKEN}"
    commands = entrypoint == "module_commands"
    tool_id = MODULE_COMMANDS_TOOL_ID if commands else CURRENT_CAPABILITIES_TOOL_ID
    output = (
        {"module_id": "system.ai_avatar", "commands": [template]}
        if commands else {
            "person_id": "person-01", "workspace_id": "workspace-01",
            "generation": 7, "catalog_hash": "a" * 64,
            "availability": "available", "content": template,
        }
    )
    bridge = _Bridge({"status": "succeeded", "output": output})
    shortcut = entrypoint == "shortcut"
    name = CURRENT_CAPABILITIES_SHORTCUT if shortcut else GENERIC_INVOKE
    registration = _registration(bridge, _AgentTasks(), name)
    arguments = {} if shortcut else {"call": {
        "tool_id": tool_id,
        "arguments": {"module_id": "system.ai_avatar"} if commands else {},
    }}
    context = _context()
    context.source.metadata = {} if mode is None else {"page_context": {
        "ai_avatar_mode": mode, "ai_avatar_control_profile": profile,
    }}
    projection = context.invocation_grants[GENERIC_INVOKE].invocation_projection
    projection.targets = (projection.targets[0].model_copy(update={"tool_id": tool_id}),)
    request = _request(arguments)
    if shortcut:
        request = request.model_copy(update={
            "capability_id": "beichen.yichen.current_capabilities", "llm_name": name,
        })
    registration.guard.evaluate(request, registration.definition, context)
    result = registration.handler.execute(arguments, context)
    rendered = result["output"]["commands"][0] if commands else result["output"]["content"]
    assert rendered == resolve_ai_avatar_prompt_reference(template, context.source.metadata)
    assert AI_AVATAR_CONTROL_PROMPT_TOKEN not in rendered
    assert output == bridge.invoke_result["output"]
    assert (output["commands"][0] if commands else output["content"]) == template
    if mode is None or mode == "off":
        assert "关闭时不输出动作" in rendered
    elif mode == "live2d" and profile != "live2d.hiyori":
        assert "allowed_actions=[]" in rendered
    if not commands:
        assert {k: v for k, v in result["output"].items() if k != "content"} == {
            k: v for k, v in output.items() if k != "content"
        }


@pytest.mark.parametrize("commands", [False, True])
def test_current_host_avatar_overrides_stale_request_metadata(commands) -> None:
    context = _context()
    context.source.metadata = {"page_context": {"ai_avatar_mode": "live2d", "ai_avatar_control_profile": "live2d.hiyori"}}
    output = {"module_id": "system.ai_avatar", "commands": [AI_AVATAR_CONTROL_PROMPT_TOKEN]} if commands else {"content": AI_AVATAR_CONTROL_PROMPT_TOKEN}
    call = {"tool_id": MODULE_COMMANDS_TOOL_ID if commands else CURRENT_CAPABILITIES_TOOL_ID}
    for snapshot, expected in ((None, "状态未确认"), ({"enabled": False, "effective_mode": "off", "runtime_phase": "inactive", "control_profile": "off"}, "目前关闭")):
        result = _resolve_registry_prompt_output({"status": "succeeded", "output": {**output, "ai_avatar_control": snapshot}}, call, context)
        rendered = result["output"]["commands"][0] if commands else result["output"]["content"]
        assert expected in rendered
        assert "live2d.hiyori_m01" not in rendered
