from __future__ import annotations

from core.llm_core.runtime import LLMCoreRuntime

from .contracts import MaintenanceAction, MaintenanceRequest, MaintenanceResult


def heartbeat(
    runtime: LLMCoreRuntime,
    request: MaintenanceRequest | None = None,
) -> MaintenanceResult:
    request = request or MaintenanceRequest(action=MaintenanceAction.HEARTBEAT)
    if request.action != MaintenanceAction.HEARTBEAT:
        return MaintenanceResult(
            command_id=request.command_id,
            action=request.action,
            success=False,
            error="heartbeat only accepts the heartbeat action",
        )
    return MaintenanceResult(
        command_id=request.command_id,
        action=request.action,
        success=True,
        data=runtime.health_snapshot(),
    )

