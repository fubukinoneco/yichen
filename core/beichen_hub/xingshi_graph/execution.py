from __future__ import annotations

import json
from typing import Any, Callable, Protocol

from pydantic import Field, field_validator, model_validator

from ..capabilities.provider import ToolExecutionContext
from ..contracts import (
    ActorKind,
    ActorReference,
    ControlMode,
    SessionContext,
    SessionScope,
    SourceContext,
    ToolCallItem,
    ToolExecutionStatus,
    new_event_id,
    new_invocation_id,
    new_run_id,
)
from ..contracts.common import ContractModel
from .design_store import XingshiDesignWorkspace
from .design_models import YanxianNodeType


class XingshiNodeExecutionRequest(ContractModel):
    graph_id: str = Field(min_length=1, max_length=128)
    node_id: str = Field(min_length=1, max_length=128)
    capability_id: str = Field(min_length=1, max_length=128)
    task_id: str = Field(min_length=1, max_length=128)
    actor_id: str = Field(min_length=1, max_length=256)
    workspace_id: str = Field(min_length=1, max_length=256)
    arguments: dict[str, Any] = Field(default_factory=dict)

    @field_validator(
        "graph_id",
        "node_id",
        "capability_id",
        "task_id",
        "actor_id",
        "workspace_id",
    )
    @classmethod
    def validate_identifiers(cls, value: str) -> str:
        if not value.isascii() or any(
            not (character.isalnum() or character in "._-:") for character in value
        ):
            raise ValueError("execution identifiers must use the stable ASCII set")
        return value

    @field_validator("arguments")
    @classmethod
    def validate_arguments(cls, value: dict[str, Any]) -> dict[str, Any]:
        encoded = json.dumps(
            value,
            ensure_ascii=False,
            separators=(",", ":"),
        ).encode("utf-8")
        if len(encoded) > 262_144:
            raise ValueError("node arguments exceed the execution boundary")
        return value


class XingshiNodeExecutionResult(ContractModel):
    status: str = Field(pattern=r"^(succeeded|blocked|confirmation_required|failed)$")
    code: str = Field(min_length=1, max_length=128)
    graph_id: str = Field(min_length=1, max_length=128)
    node_id: str = Field(min_length=1, max_length=128)
    capability_id: str = Field(min_length=1, max_length=128)
    run_id: str | None = Field(default=None, max_length=128)
    output: dict[str, Any] | None = None

    @model_validator(mode="after")
    def validate_result_shape(self) -> "XingshiNodeExecutionResult":
        if self.status == "succeeded":
            if (
                self.code != "xingshi.node_succeeded"
                or self.run_id is None
                or self.output is None
            ):
                raise ValueError("successful node result is incomplete")
        elif self.output is not None:
            raise ValueError("non-successful node result cannot carry output")
        return self


class NodeCapabilityExecutionPort(Protocol):
    def execute(
        self,
        request: XingshiNodeExecutionRequest,
        *,
        cancellation_check: Callable[[], bool],
    ) -> XingshiNodeExecutionResult: ...


class XingshiNodeExecutionService:
    def __init__(
        self,
        workspace: XingshiDesignWorkspace,
        capability_port: NodeCapabilityExecutionPort,
    ) -> None:
        self._workspace = workspace
        self._capability_port = capability_port

    def execute(
        self,
        request: XingshiNodeExecutionRequest,
        *,
        cancellation_check: Callable[[], bool],
    ) -> XingshiNodeExecutionResult:
        try:
            graph = self._workspace.get_published_graph(request.graph_id)
        except Exception:
            return _blocked(request, "xingshi.graph_unavailable")
        if not graph.enabled:
            return _blocked(request, "xingshi.graph_disabled")
        node = next(
            (
                item
                for item in graph.draft_snapshot.nodes
                if item.node_id == request.node_id
            ),
            None,
        )
        if node is None or node.node_type == YanxianNodeType.CHAT_BOX:
            return _blocked(request, "xingshi.node_unavailable")
        if not node.callable_tools:
            return _blocked(request, "xingshi.node_capability_unbound")
        if request.capability_id not in node.callable_tools:
            return _blocked(request, "xingshi.node_capability_not_declared")
        if cancellation_check():
            return _blocked(request, "xingshi.node_cancelled")
        return self._capability_port.execute(
            request,
            cancellation_check=cancellation_check,
        )


class BeichenNodeCapabilityExecutionAdapter:
    def __init__(self, *, registry: Any, executor: Any, persona_store: Any) -> None:
        self._registry = registry
        self._executor = executor
        self._persona_store = persona_store

    def execute(
        self,
        request: XingshiNodeExecutionRequest,
        *,
        cancellation_check: Callable[[], bool],
    ) -> XingshiNodeExecutionResult:
        scope_key = f"xingshi-task:{request.workspace_id}:{request.task_id}"
        work_mode = self._persona_store.resolve_work_mode(scope_key)
        catalog = self._registry.snapshot(work_mode, ControlMode.PROJECT)
        definition = next(
            (
                item
                for item in catalog.capabilities
                if item.capability_id == request.capability_id
            ),
            None,
        )
        if definition is None:
            return _blocked(request, "xingshi.node_capability_unavailable")
        run_id = new_run_id()
        invocation_id = new_invocation_id()
        batch = self._executor.execute_ordered(
            [
                ToolCallItem(
                    tool_name=definition.llm_name,
                    arguments=request.arguments,
                )
            ],
            catalog=catalog,
            context=ToolExecutionContext(
                run_id=run_id,
                invocation_id=invocation_id,
                event_id=new_event_id(),
                source=SourceContext(
                    adapter="yichen_xingshi_bridge",
                    instance_id=request.workspace_id,
                    module_id="xingshi.node_execution",
                    metadata={},
                ),
                actor=ActorReference(
                    kind=ActorKind.USER,
                    external_id=request.actor_id,
                ),
                session=SessionContext(
                    session_id=request.task_id,
                    scope=SessionScope.TASK,
                ),
                control_mode=ControlMode.PROJECT,
                work_mode=work_mode,
                work_mode_scope_key=scope_key,
                catalog_snapshot=catalog,
                reply_target=None,
                cancellation_check=cancellation_check,
            ),
        )
        result = batch.results[0]
        if result.status == ToolExecutionStatus.SUCCEEDED:
            output = result.output
            return XingshiNodeExecutionResult(
                status="succeeded",
                code="xingshi.node_succeeded",
                graph_id=request.graph_id,
                node_id=request.node_id,
                capability_id=request.capability_id,
                run_id=str(run_id),
                output=output if isinstance(output, dict) else {"value": output},
            )
        if result.status == ToolExecutionStatus.CONFIRMATION_REQUIRED:
            status = "confirmation_required"
        elif result.status in {
            ToolExecutionStatus.DENIED,
            ToolExecutionStatus.CANCELLED,
            ToolExecutionStatus.SKIPPED,
        }:
            status = "blocked"
        else:
            status = "failed"
        return XingshiNodeExecutionResult(
            status=status,
            code=result.error_code or "xingshi.node_execution_failed",
            graph_id=request.graph_id,
            node_id=request.node_id,
            capability_id=request.capability_id,
            run_id=str(run_id),
        )


def _blocked(
    request: XingshiNodeExecutionRequest,
    code: str,
) -> XingshiNodeExecutionResult:
    return XingshiNodeExecutionResult(
        status="blocked",
        code=code,
        graph_id=request.graph_id,
        node_id=request.node_id,
        capability_id=request.capability_id,
    )
