from __future__ import annotations

from collections.abc import Callable

from core.beichen_hub.xingshi_graph import XingshiDesignWorkspace
from core.beichen_hub.xingshi_graph.execution import (
    XingshiNodeExecutionRequest,
    XingshiNodeExecutionResult,
    XingshiNodeExecutionService,
)


class _CapabilityPort:
    def __init__(self) -> None:
        self.requests: list[XingshiNodeExecutionRequest] = []

    def execute(
        self,
        request: XingshiNodeExecutionRequest,
        *,
        cancellation_check: Callable[[], bool],
    ) -> XingshiNodeExecutionResult:
        assert not cancellation_check()
        self.requests.append(request)
        return XingshiNodeExecutionResult(
            status="succeeded",
            code="xingshi.node_succeeded",
            graph_id=request.graph_id,
            node_id=request.node_id,
            capability_id=request.capability_id,
            run_id="run-01",
            output={"records": []},
        )


def _request(graph_id: str, capability_id: str = "xsy.table.query"):
    return XingshiNodeExecutionRequest(
        graph_id=graph_id,
        node_id="query_resources",
        capability_id=capability_id,
        task_id="job-01",
        actor_id="person-01",
        workspace_id="workspace-01",
        arguments={"table_name": "resource_index_entries"},
    )


def test_published_node_executes_only_its_declared_capability(tmp_path) -> None:
    workspace = XingshiDesignWorkspace(tmp_path / "xingshi.json")
    workspace.start()
    try:
        draft_id = workspace.snapshot()["selected_draft"]["draft_id"]
        workspace.upsert_node(
            draft_id,
            {
                "node_id": "query_resources",
                "node_type": "tool_call",
                "title": "Query resources",
                "description": "Read one bounded resource index page.",
                "callable_tools": ["xsy.table.query"],
                "code_text": "raise RuntimeError('design text must not execute')",
            },
        )
        graph = workspace.publish_draft(draft_id)
        port = _CapabilityPort()
        service = XingshiNodeExecutionService(workspace, port)

        result = service.execute(
            _request(graph.graph_id),
            cancellation_check=lambda: False,
        )

        assert result.status == "succeeded"
        assert result.output == {"records": []}
        assert len(port.requests) == 1

        denied = service.execute(
            _request(graph.graph_id, "xsy.table.insert"),
            cancellation_check=lambda: False,
        )
        assert denied.status == "blocked"
        assert denied.code == "xingshi.node_capability_not_declared"
        assert len(port.requests) == 1
    finally:
        workspace.stop()


def test_unbound_design_node_is_explicitly_blocked(tmp_path) -> None:
    workspace = XingshiDesignWorkspace(tmp_path / "xingshi.json")
    workspace.start()
    try:
        draft_id = workspace.snapshot()["selected_draft"]["draft_id"]
        workspace.upsert_node(
            draft_id,
            {
                "node_id": "query_resources",
                "node_type": "tool_call",
                "title": "Unbound node",
                "description": "This design intentionally has no runtime capability.",
            },
        )
        graph = workspace.publish_draft(draft_id)
        port = _CapabilityPort()

        result = XingshiNodeExecutionService(workspace, port).execute(
            _request(graph.graph_id),
            cancellation_check=lambda: False,
        )

        assert result.status == "blocked"
        assert result.code == "xingshi.node_capability_unbound"
        assert port.requests == []
    finally:
        workspace.stop()
