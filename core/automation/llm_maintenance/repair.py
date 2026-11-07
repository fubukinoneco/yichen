from __future__ import annotations

from core.llm_core.runtime import LLMCoreRuntime

from .contracts import MaintenanceAction, MaintenanceRequest, MaintenanceResult


def run_maintenance(
    runtime: LLMCoreRuntime,
    request: MaintenanceRequest,
) -> MaintenanceResult:
    try:
        if request.action == MaintenanceAction.RELOAD_REPAIR:
            data = runtime.reload_repair()
        elif request.action == MaintenanceAction.FULL_RESTART:
            data = runtime.full_restart()
        else:
            return MaintenanceResult(
                command_id=request.command_id,
                action=request.action,
                success=False,
                error="repair entry accepts reload_repair or full_restart",
            )
        return MaintenanceResult(
            command_id=request.command_id,
            action=request.action,
            success=True,
            data=data,
        )
    except Exception as exc:
        return MaintenanceResult(
            command_id=request.command_id,
            action=request.action,
            success=False,
            error=str(exc),
        )

