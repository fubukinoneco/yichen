from __future__ import annotations

import json
import sqlite3
from types import SimpleNamespace

import pytest

from core.beichen_hub.contracts import (
    AbilityProtocol,
    CapabilityCatalogSnapshot,
    CapabilityDefinition,
    ControlMode,
    ProtocolInterfaceKind,
    ProtocolInterfaceRef,
    ProtocolNode,
    ProtocolNodeType,
    ToolExecutionStatus,
    new_invocation_id,
    new_run_id,
)
from core.beichen_hub.capabilities.provider import ToolExecutionContext
from core.beichen_hub.sequence_protocol import (
    AbilityProtocolRegistry,
    CapabilityExecutorNodePort,
    ProtocolNodeDispatcher,
    ProtocolNodeDispatchRequest,
    ProtocolNodeDispatchResult,
    ProtocolNodeDispatchStatus,
    ProtocolRuntime,
    StaticAbilityProtocolProvider,
    SQLiteProtocolInvocationJournal,
    ProtocolInvocationPin,
    TrustedScriptManifest,
)

from .runtime_factories import message_event


def _trusted_tool_context(catalog) -> ToolExecutionContext:
    event = message_event("sequence:tool-port")
    assert event.execution is not None
    return ToolExecutionContext(
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        event_id=event.event_id,
        source=event.source,
        actor=event.actor,
        session=event.session,
        control_mode=event.execution.control_mode,
        work_mode=SimpleNamespace(mode_id=1),
        work_mode_scope_key="test:sequence",
        catalog_snapshot=catalog,
        reply_target=event.reply_target,
        cancellation_check=lambda: False,
        current_execution_id="exec_" + "9" * 32,
    )


def _tool_catalog(capability_id, llm_name, generation):
    definition = CapabilityDefinition(capability_id=capability_id, llm_name=llm_name,
        description="Dispatcher owner fixture.", input_schema={"type": "object"},
        output_schema={"type": "object"})
    return definition, CapabilityCatalogSnapshot.create(generation=generation,
        work_mode_id=1, control_mode=ControlMode.PROJECT, capabilities=[definition],
        provider_capability_ids=[definition.capability_id])


def _protocol(node: ProtocolNode, *, terminal: bool = True) -> AbilityProtocol:
    nodes = [node]
    bindings = []
    if not terminal:
        nodes.append(
            ProtocolNode(
                node_id="output",
                node_type=ProtocolNodeType.OUTPUT,
                title="Output",
            )
        )
        from core.beichen_hub.contracts import ProtocolBinding

        bindings.append(ProtocolBinding(from_node=node.node_id, to_node="output"))
    return AbilityProtocol(
        protocol_id=f"test.{node.node_type.value}_dispatch",
        protocol_name=f"{node.node_type.value} dispatch",
        description="Protocol dispatcher contract test.",
        entry_node=node.node_id,
        nodes=nodes,
        bindings=bindings,
    )


def _runtime(
    protocol: AbilityProtocol,
    *,
    dispatcher: ProtocolNodeDispatcher | None = None,
    invocation_journal=None,
) -> ProtocolRuntime:
    registry = AbilityProtocolRegistry(
        providers=(StaticAbilityProtocolProvider("test", (protocol,)),)
    )
    registry.start()
    runtime = ProtocolRuntime(
        registry=registry,
        node_dispatcher=dispatcher,
        trusted_script_manifest=TrustedScriptManifest(),
        invocation_journal=invocation_journal,
    )
    runtime.start()
    return runtime


@pytest.mark.parametrize(
    "node_type,interface_kind",
    [
        (ProtocolNodeType.TOOL, ProtocolInterfaceKind.TOOL),
        (ProtocolNodeType.MCP, ProtocolInterfaceKind.MCP),
        (ProtocolNodeType.SKILL, ProtocolInterfaceKind.SKILL),
        (ProtocolNodeType.LLM_STEP, None),
        (ProtocolNodeType.FRONTEND, ProtocolInterfaceKind.FRONTEND),
        (ProtocolNodeType.MEMORY, ProtocolInterfaceKind.MEMORY),
        (ProtocolNodeType.PROTOCOL, None),
        (ProtocolNodeType.POLICY, None),
    ],
)
def test_nodes_without_formal_owner_port_fail_closed(
    node_type: ProtocolNodeType,
    interface_kind: ProtocolInterfaceKind | None,
) -> None:
    node = ProtocolNode(
        node_id="start",
        node_type=node_type,
        title="Start",
        interface_ref=(
            ProtocolInterfaceRef(kind=interface_kind, ref_id="test.owner.ref")
            if interface_kind is not None
            else None
        ),
    )
    result = _runtime(_protocol(node)).run(_protocol(node).protocol_id)

    assert result.status == "blocked"
    assert result.blocked_node_id == "start"
    assert result.reason_code == f"{node_type.value}_owner_port_unavailable"


class _CompletedOwnerPort:
    def dispatch(
        self,
        request: ProtocolNodeDispatchRequest,
    ) -> ProtocolNodeDispatchResult:
        return ProtocolNodeDispatchResult(
            status=ProtocolNodeDispatchStatus.COMPLETED,
            reason_code="owner_completed",
            message="Owner completed.",
            output={"answer": request.context["answer"]},
            child_receipt={"receipt_type": "test_child", "child_id": "child-1"},
        )


def test_completed_owner_node_keeps_child_receipt_in_runtime_step() -> None:
    node = ProtocolNode(
        node_id="tool",
        node_type=ProtocolNodeType.TOOL,
        title="Tool",
        interface_ref=ProtocolInterfaceRef(
            kind=ProtocolInterfaceKind.TOOL,
            ref_id="test.tool",
        ),
    )
    protocol = _protocol(node, terminal=False)
    dispatcher = ProtocolNodeDispatcher(
        {ProtocolNodeType.TOOL: _CompletedOwnerPort()}
    )

    result = _runtime(protocol, dispatcher=dispatcher).run(
        protocol.protocol_id,
        {"answer": 42},
    )

    assert result.status == "completed"
    tool_step = result.steps[0]
    payload = json.loads(tool_step.message)
    assert payload["answer"] == 42
    assert payload["_node_receipt"] == {
        "receipt_type": "test_child",
        "child_id": "child-1",
    }
    assert result.invocation_id is not None
    assert result.protocol_version == protocol.version
    assert result.node_receipts == [payload["_node_receipt"]]
    assert result.recovery_status == "volatile_no_crash_resume"


def test_completed_dispatch_result_requires_child_receipt() -> None:
    with pytest.raises(ValueError, match="child receipt"):
        ProtocolNodeDispatchResult(
            status=ProtocolNodeDispatchStatus.COMPLETED,
            reason_code="invalid",
            message="Missing receipt.",
        )


def test_sqlite_invocation_journal_marks_interrupted_run_recovery_blocked(
    tmp_path,
) -> None:
    journal = SQLiteProtocolInvocationJournal(tmp_path / "protocol.sqlite3")
    assert journal.start() == 0
    journal.begin(
        ProtocolInvocationPin(
            invocation_id="inv_" + "3" * 32,
            protocol_id="test.recovery",
            protocol_version="1.0.0",
            caller_binding={"kind": "test"},
        )
    )

    restarted = SQLiteProtocolInvocationJournal(tmp_path / "protocol.sqlite3")
    assert restarted.start() == 1
    record = restarted.read("inv_" + "3" * 32)
    assert record is not None
    assert record["status"] == "recovery_blocked"


def test_sqlite_invocation_journal_keeps_legacy_hash_column_writable(
    tmp_path,
) -> None:
    path = tmp_path / "legacy-protocol.sqlite3"
    journal = SQLiteProtocolInvocationJournal(path)
    assert journal.start() == 0
    with sqlite3.connect(path) as connection:
        connection.execute(
            "ALTER TABLE protocol_invocations "
            "ADD COLUMN protocol_hash TEXT NOT NULL DEFAULT ''"
        )

    legacy_journal = SQLiteProtocolInvocationJournal(path)
    assert legacy_journal.start() == 0
    legacy_journal.begin(
        ProtocolInvocationPin(
            invocation_id="inv_" + "4" * 32,
            protocol_id="test.legacy_recovery",
            protocol_version="1.0.0",
            caller_binding={"kind": "test"},
        )
    )

    record = legacy_journal.read("inv_" + "4" * 32)
    assert record is not None
    assert record["protocol_hash"] == ""


@pytest.mark.parametrize("duck_typed", [False, True], ids=["sqlite", "sqlite_adapter"])
def test_runtime_persists_manifest_pin_and_node_receipt(tmp_path, monkeypatch, duck_typed) -> None:
    node = ProtocolNode(
        node_id="tool",
        node_type=ProtocolNodeType.TOOL,
        title="Tool",
        interface_ref=ProtocolInterfaceRef(
            kind=ProtocolInterfaceKind.TOOL,
            ref_id="test.tool",
        ),
    )
    protocol = _protocol(node, terminal=False)
    journal = SQLiteProtocolInvocationJournal(tmp_path / "runtime.sqlite3")
    real_health = journal.health
    health_calls = []

    def journal_health():
        health_calls.append(True)
        return real_health()

    class JournalAdapter:
        def __getattr__(self, name):
            return getattr(journal, name)

    monkeypatch.setattr(journal, "health", journal_health)
    runtime = _runtime(
        protocol,
        dispatcher=ProtocolNodeDispatcher(
            {ProtocolNodeType.TOOL: _CompletedOwnerPort()}
        ),
        invocation_journal=JournalAdapter() if duck_typed else journal,
    )

    result = runtime.run(protocol.protocol_id, {"answer": 7})

    assert result.recovery_status == "durable_recovery_blocked_on_restart"
    assert len(health_calls) == int(duck_typed)
    assert runtime.health()["invocation_journal"] == {
        "kind": "sqlite", "records": 1, "recovery_blocked": 0,
    }
    assert len(health_calls) == int(duck_typed) + 1
    record = journal.read(str(result.invocation_id))
    assert record is not None
    assert record["status"] == "completed"
    assert record["protocol_version"] == protocol.version
    assert "protocol_hash" not in record
    assert record["registry_generation"] == 1
    assert len(record["input_hash"]) == 64
    assert len(record["script_manifest_hash"]) == 64
    assert len(record["output_hash"]) == 64
    assert "test_child" in record["node_receipts_json"]


def test_tool_port_calls_existing_executor_and_returns_execution_receipt() -> None:
    definition, catalog = _tool_catalog("beichen.test.echo", "beichen_test_echo", 7)
    context = _trusted_tool_context(catalog)
    child = SimpleNamespace(
        execution_id="exec_" + "1" * 32,
        capability_id=definition.capability_id,
        status=ToolExecutionStatus.SUCCEEDED,
        output={"echo": "ok"},
        catalog_generation=7,
        catalog_hash=catalog.catalog_hash,
        error_code=None,
        error_message=None,
        protocol_continuation=None,
        response_attachments=[],
    )

    class Executor:
        def execute_ordered(self, calls, *, catalog, context, **_):
            assert calls[0].tool_name == definition.llm_name
            assert calls[0].arguments == {"value": "ok"}
            assert context.current_execution_id is None
            assert context.caller_binding.origin_kind == "ability_protocol"
            assert context.caller_binding.parent_operation_id == "exec_" + "9" * 32
            assert context.caller_binding.protocol_invocation_id == "pin-1"
            assert context.caller_binding.protocol_node_id == "tool"
            return SimpleNamespace(results=[child])

    port = CapabilityExecutorNodePort(
        executor=Executor(),
        context_factory=lambda request: request.owner_context,
        argument_resolver=lambda _request: {"value": "ok"},
    )
    node = ProtocolNode(
        node_id="tool",
        node_type=ProtocolNodeType.TOOL,
        title="Tool",
        interface_ref=ProtocolInterfaceRef(
            kind=ProtocolInterfaceKind.TOOL,
            ref_id=definition.capability_id,
        ),
    )
    protocol = _protocol(node)

    result = port.dispatch(
        ProtocolNodeDispatchRequest(
            protocol=protocol,
            node=node,
            context={},
            protocol_invocation_id="pin-1",
            owner_context=context,
        )
    )

    assert result.status == ProtocolNodeDispatchStatus.COMPLETED
    assert result.output == {"echo": "ok"}
    assert result.child_receipt == {
        "receipt_type": "capability_execution",
        "execution_id": child.execution_id,
        "capability_id": definition.capability_id,
        "status": "succeeded",
        "catalog_generation": 7,
        "catalog_hash": catalog.catalog_hash,
        "parent_operation_id": "exec_" + "9" * 32,
        "protocol_invocation_id": "pin-1",
        "protocol_node_id": "tool",
        "node_attempt": 1,
        "target_definition_hash": definition.definition_hash,
    }


@pytest.mark.parametrize(
    "status,expected_dispatch_status",
    [
        (ToolExecutionStatus.CONFIRMATION_REQUIRED, ProtocolNodeDispatchStatus.BLOCKED),
        (ToolExecutionStatus.UNCERTAIN, ProtocolNodeDispatchStatus.UNCERTAIN),
        (ToolExecutionStatus.FAILED, ProtocolNodeDispatchStatus.FAILED),
        (ToolExecutionStatus.CANCELLED, ProtocolNodeDispatchStatus.UNCERTAIN),
    ],
)
def test_tool_port_preserves_child_receipt_for_non_success_results(
    status: ToolExecutionStatus,
    expected_dispatch_status: ProtocolNodeDispatchStatus,
) -> None:
    definition, catalog = _tool_catalog("beichen.test.effect", "beichen_test_effect", 8)
    context = _trusted_tool_context(catalog)
    child = SimpleNamespace(
        execution_id="exec_" + "2" * 32,
        capability_id=definition.capability_id,
        status=status,
        output=None,
        catalog_generation=8,
        catalog_hash=catalog.catalog_hash,
        error_code="child_not_complete",
        error_message="Child execution did not complete.",
    )

    class Executor:
        def execute_ordered(self, *_args, **_kwargs):
            return SimpleNamespace(results=[child])

    port = CapabilityExecutorNodePort(
        executor=Executor(),
        context_factory=lambda request: request.owner_context,
    )
    node = ProtocolNode(
        node_id="tool",
        node_type=ProtocolNodeType.TOOL,
        title="Tool",
        interface_ref=ProtocolInterfaceRef(
            kind=ProtocolInterfaceKind.TOOL,
            ref_id=definition.capability_id,
        ),
    )
    protocol = _protocol(node)

    result = port.dispatch(
        ProtocolNodeDispatchRequest(
            protocol=protocol,
            node=node,
            context={},
            protocol_invocation_id="pin-2",
            owner_context=context,
        )
    )

    assert result.status == expected_dispatch_status
    assert result.child_receipt is not None
    assert result.child_receipt["execution_id"] == child.execution_id
    assert result.child_receipt["status"] == status.value
