from __future__ import annotations

from dataclasses import dataclass

import core.yichen_llm_workbench.v2.kernel as kernel_module


@dataclass
class KernelChildSchedulerHarness:
    """Tests-only capture of the private B05-to-B08 scheduler callback."""

    _holder: dict[str, object]

    @classmethod
    def install(cls, monkeypatch) -> "KernelChildSchedulerHarness":
        holder: dict[str, object] = {}
        original = kernel_module.WorkbenchV2ProductionKernel._activate

        def capture(kernel) -> None:
            original(kernel)
            port = kernel._child_scheduler_port
            if port is None:
                raise AssertionError("kernel did not compose its Child scheduler port")
            holder["port"] = port

        monkeypatch.setattr(
            kernel_module.WorkbenchV2ProductionKernel,
            "_activate",
            capture,
        )
        return cls(holder)

    @property
    def _port(self):
        try:
            return self._holder["port"]
        except KeyError as exc:
            raise AssertionError("kernel Child scheduler port was not captured") from exc

    def spawn_child(self, request):
        return self._port._spawn_from_approved_b05(request)

    def reconcile_child(self, *, execution_id: str, assignment_id: str):
        return self._port._reconcile_owned_child(
            execution_id=execution_id,
            assignment_id=assignment_id,
        )

    def cancel_parent(self, *, execution_id: str):
        self._port._assert_current()
        binding = self._port._kernel._child_runtime_binding
        if binding is None:
            raise AssertionError("kernel Child runtime binding is unavailable")
        return binding._controller.cancel_parent(execution_id=execution_id)
