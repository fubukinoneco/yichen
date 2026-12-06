from __future__ import annotations

import threading
import time
from typing import Any

import core.yichen_llm_workbench.v2.provider_runtime as provider_runtime_module
from core.yichen_llm_workbench.contracts import JobRequest, RouteRequest
from core.yichen_llm_workbench.assets import WorkbenchAssetManager
from core.yichen_llm_workbench.runtime import WorkbenchRuntime
from core.yichen_llm_workbench.v2.effect_queue import DurableEffectClaimQueue
from core.yichen_llm_workbench.v2.artifacts import OutputProjectorRegistry
from core.yichen_llm_workbench.v2.provider_work_products import (
    register_provider_work_product_projector,
)
from core.yichen_llm_workbench.v2.provider_runtime import (
    ProviderRuntimeBindingError,
    ProviderRuntimePolicy,
    ProviderRuntimeRouteRegistration,
    ProviderRuntimeRouteRegistry,
    WorkbenchRuntimeProviderAtomicExecutor,
)
from core.yichen_llm_workbench.v2.provider_media import (
    ManagedProviderInputMaterializer,
)
from core.yichen_llm_workbench.v2.store.store import (
    TaskExecutionStore,
    _canonical_data_root,
)


class _NonPhysicalProviderExecutor(WorkbenchRuntimeProviderAtomicExecutor):
    """Tests-only state-machine harness with no production issuance authority."""

    def __init__(
        self,
        *,
        task_store: TaskExecutionStore,
        runtime: WorkbenchRuntime,
        route_registrations: tuple[ProviderRuntimeRouteRegistration, ...],
        authority: Any,
        effect_queue: DurableEffectClaimQueue,
        credential_authority: Any,
        policy: ProviderRuntimePolicy | None,
        wall_clock_ms: Any = None,
        monotonic: Any = None,
        sleep: Any = None,
        fault_injector: Any = None,
    ) -> None:
        if type(task_store) is not TaskExecutionStore:
            raise ProviderRuntimeBindingError(
                "provider runtime requires the canonical TaskExecutionStore"
            )
        if type(runtime) is not WorkbenchRuntime:
            raise ProviderRuntimeBindingError(
                "provider runtime requires the retained WorkbenchRuntime"
            )
        root = task_store.data_root
        if (
            _canonical_data_root(authority.data_root) != root
            or effect_queue.data_root != root
        ):
            raise ProviderRuntimeBindingError(
                "provider runtime dependencies do not share the canonical data root"
            )
        route_registry = ProviderRuntimeRouteRegistry(route_registrations)
        self.data_root = root
        self._task_store = task_store
        self._runtime = runtime
        self._routes = route_registry
        self._authority = authority
        self._effect_queue = effect_queue
        self._credentials = credential_authority
        self._policy = policy or ProviderRuntimePolicy()
        self._projector_registry = OutputProjectorRegistry()
        register_provider_work_product_projector(self._projector_registry)
        self._projector_registry.seal()
        self._wall_clock_ms = wall_clock_ms or (lambda: int(time.time() * 1_000))
        self._monotonic = monotonic or time.monotonic
        self._sleep = sleep or time.sleep
        self._fault_injector = fault_injector
        self._production_kernel = None
        self._input_materializer = ManagedProviderInputMaterializer(
            WorkbenchAssetManager(root / "provider-runtime-harness-assets")
        )
        self._WorkbenchRuntimeProviderAtomicExecutor__runtime_operation_active = (
            threading.local()
        )
        if credential_authority is None and any(
            registration.private_route_binding.credential_ref is not None
            for registration in route_registry._by_route_sha256.values()
        ):
            raise ProviderRuntimeBindingError(
                "credential-bound provider registry lacks its generation authority"
            )
        self._attempts = provider_runtime_module._ProviderAttemptStore(task_store)
        self._assert_runtime_atomic()
        for registration in route_registry._by_route_sha256.values():
            self._resolve_runtime_route(registration.route)

    def dispatch_claimed(self, *args: Any, **kwargs: Any):
        raw_dispatch = WorkbenchRuntimeProviderAtomicExecutor.dispatch_claimed.__wrapped__
        return raw_dispatch(self, *args, **kwargs)

    def _runtime_submit(self, request: JobRequest) -> dict[str, Any]:
        self._WorkbenchRuntimeProviderAtomicExecutor__consume_runtime_operation_scope(
            operation="submit",
            job_id=request.job_id,
            step_id=request.step_id,
            request_sha256=provider_runtime_module.canonical_sha256(
                request.model_dump(mode="json")
            ),
        )
        return self._runtime.submit(request)

    def _runtime_compaction_submit(self, request: JobRequest) -> dict[str, Any]:
        self._WorkbenchRuntimeProviderAtomicExecutor__consume_runtime_operation_scope(
            operation="submit",
            job_id=request.job_id,
            step_id=request.step_id,
            request_sha256=provider_runtime_module.canonical_sha256(
                request.model_dump(mode="json")
            ),
        )
        return self._runtime.submit(request)

    def _runtime_poll(self, job_id: str, step_id: str) -> dict[str, Any]:
        self._WorkbenchRuntimeProviderAtomicExecutor__consume_runtime_operation_scope(
            operation="poll",
            job_id=job_id,
            step_id=step_id,
        )
        return self._runtime.poll(job_id, step_id)

    def _runtime_cancel(self, job_id: str, step_id: str) -> dict[str, Any]:
        self._WorkbenchRuntimeProviderAtomicExecutor__consume_runtime_operation_scope(
            operation="cancel",
            job_id=job_id,
            step_id=step_id,
        )
        return self._runtime.cancel(job_id, step_id)

    def _runtime_consume_terminal(
        self,
        job_id: str,
        step_id: str,
    ) -> dict[str, Any]:
        self._WorkbenchRuntimeProviderAtomicExecutor__consume_runtime_operation_scope(
            operation="consume_terminal",
            job_id=job_id,
            step_id=step_id,
        )
        key = f"{job_id}\0{step_id}"
        with self._runtime._lock:
            record = self._runtime._jobs.get(key)
            if record is None:
                return {
                    "job_id": job_id,
                    "step_id": step_id,
                    "consumed": False,
                    "already_consumed": True,
                }
            if record.state not in {"succeeded", "failed", "cancelled"}:
                raise RuntimeError("llm.workbench.v2_terminal_not_consumable")
            self._runtime._jobs.pop(key)
        return {
            "job_id": job_id,
            "step_id": step_id,
            "consumed": True,
            "already_consumed": False,
        }

    def _runtime_release_session(self, job_id: str) -> dict[str, Any]:
        self._WorkbenchRuntimeProviderAtomicExecutor__consume_runtime_operation_scope(
            operation="release_session",
            job_id=job_id,
            step_id=job_id,
        )
        return self._runtime.release_session(job_id)

    def _runtime_route_definitions(self):
        return self._runtime.route_definitions()

    def _runtime_route_fingerprint(self, channel: Any, model: Any) -> str:
        return self._runtime.route_definition_fingerprint(channel, model)

    def _preflight_runtime_request(self, request: JobRequest) -> None:
        self._runtime.resolve_route(RouteRequest(
            channel_id=request.channel_id,
            model_id=request.model_id,
            definition_fingerprint=request.definition_fingerprint,
            operation=request.operation,
            required_capabilities=request.required_capabilities,
        ))

    def _assert_runtime_atomic(self) -> None:
        if (
            type(self._runtime) is not WorkbenchRuntime
            or getattr(self._runtime, "_execution_coordinator", object()) is not None
        ):
            raise ProviderRuntimeBindingError(
                "provider atomic runtime cannot carry the legacy execution coordinator"
            )

    def _assert_dependency_roots(self) -> None:
        if (
            _canonical_data_root(self._authority.data_root) != self.data_root
            or self._effect_queue.data_root != self.data_root
            or self._task_store.data_root != self.data_root
        ):
            raise ProviderRuntimeBindingError(
                "provider runtime dependency root changed"
            )

    def _assert_managed_internal_request_issuer(self) -> None:
        """Tests-only authority; this executor cannot invoke a claimed runtime."""

        return


class _NonPhysicalProviderBinding:
    __slots__ = ("_executor",)

    def __init__(self, executor: _NonPhysicalProviderExecutor) -> None:
        self._executor = executor

    def require_executor(self) -> _NonPhysicalProviderExecutor:
        return self._executor


def build_provider_runtime_test_binding(**kwargs: Any) -> _NonPhysicalProviderBinding:
    """Build a tests-only fake; it cannot claim or invoke a production runtime."""

    return _NonPhysicalProviderBinding(_NonPhysicalProviderExecutor(**kwargs))


__all__ = ["build_provider_runtime_test_binding"]
