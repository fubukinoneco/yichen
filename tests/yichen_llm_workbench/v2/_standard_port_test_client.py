from __future__ import annotations

import json
from collections.abc import Mapping
from typing import Any

from core.yichen_llm_workbench.v2.kernel import (
    WorkbenchV2ControlPort,
    WorkbenchV2TaskPort,
)


class TemporaryStandardPortClient:
    """Test-only JSON caller; it owns no kernel, runtime, route, or writer."""

    __slots__ = ("_control_port", "_task_port")

    def __init__(
        self,
        task_port: WorkbenchV2TaskPort,
        *,
        control_port: WorkbenchV2ControlPort | None = None,
    ) -> None:
        if type(task_port) is not WorkbenchV2TaskPort:
            raise TypeError("temporary standard client requires the narrow Task port")
        if control_port is not None and type(control_port) is not WorkbenchV2ControlPort:
            raise TypeError("temporary standard client requires the narrow Control port")
        self._task_port = task_port
        self._control_port = control_port

    @staticmethod
    def _wire_copy(payload: Mapping[str, Any]) -> dict[str, Any]:
        decoded = json.loads(
            json.dumps(dict(payload), ensure_ascii=False, allow_nan=False)
        )
        if not isinstance(decoded, dict):
            raise TypeError("standard test request must be a JSON object")
        return decoded

    def task(self, payload: Mapping[str, Any]) -> dict[str, Any]:
        response = self._task_port.call(self._wire_copy(payload))
        return json.loads(response.model_dump_json())

    def control(self, payload: Mapping[str, Any]) -> dict[str, Any]:
        port = self._control_port
        if port is None:
            raise RuntimeError("temporary standard client has no control caller")
        response = port.call(self._wire_copy(payload))
        return json.loads(response.model_dump_json())


__all__ = ["TemporaryStandardPortClient"]
