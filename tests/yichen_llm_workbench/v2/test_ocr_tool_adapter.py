from __future__ import annotations

import hashlib
import inspect
import time
from contextlib import contextmanager
from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.yichen_llm_workbench.ocr import (
    DEFAULT_MAX_INPUT_BYTES,
    DEFAULT_MAX_OUTPUT_BYTES,
    DEFAULT_MAX_RSS_BYTES,
    PP_OCR_MODEL_ID,
    OcrExecuteRequest,
    OcrExecutionPolicy,
    OcrModelConfig,
    OcrModelDescriptor,
    OcrWorkerMaterializationLease,
    OcrWorkerDispatchState,
    WorkbenchOcrError,
    WorkbenchOcrRegistry,
)
from core.yichen_llm_workbench.bootstrap_roots import WorkbenchRoots
from core.yichen_llm_workbench.v2.contracts import (
    ArtifactRef,
    TaskLifecycleState,
    canonical_json_bytes,
)
from core.yichen_llm_workbench.v2.leases import MainSessionLeaseManager
from core.yichen_llm_workbench.v2.store import TaskExecutionStore
from core.yichen_llm_workbench.v2.production_config import (
    ProductionConfigError,
    _normalize_task_port_tool_refs,
)
from core.yichen_llm_workbench.v2.tools.descriptors import (
    ToolAvailabilityState,
    ToolEffectClass,
)
from core.yichen_llm_workbench.v2.tools.execution_context import (
    DetachedToolWallClockHighWater,
    TASK_ARTIFACT_ARGUMENT,
    TASK_ARTIFACT_SOURCE_CAPABILITY_REF,
    ToolBackendExecutionContext,
    ToolExecutionContextError,
    TaskToolExecutionContextFactory,
    bind_disclosed_source_artifacts,
    source_artifact_fence_sha256,
)
from core.yichen_llm_workbench.v2.tools.ocr_adapter import (
    DEEPSEEK_OCR_DESCRIPTOR_REF,
    ManagedOcrProductionOwner,
    OCR_EXECUTION_AUTHORITY_REF,
    OcrToolAdapterError,
    PP_OCR_DESCRIPTOR_REF,
    PpOcrToolExecutionBackend,
    build_managed_ocr_tool_components,
)
from core.yichen_llm_workbench.v2.tools.mcp_adapter import (
    ManagedMCPExecutionBackend,
)
from core.yichen_llm_workbench.v2.tools.package_adapter import (
    ToolPackageExecutionBackend,
)
from core.yichen_llm_workbench.v2.tools.registry import UnifiedToolRegistry
from core.yichen_llm_workbench.v2.tools.result_projection import (
    CanonicalToolOutcome,
    ToolResultProjector,
)
from core.yichen_llm_workbench.v2.tools.tool_attempt_records import (
    ToolBackendRequest,
)
from core.yichen_llm_workbench.v2.tools.web import WebToolExecutionBackend
from tests.yichen_llm_workbench.v2.test_admission import (
    _complete_store_startup_handoff,
)
from tests.yichen_llm_workbench.v2.test_unified_tools import (
    _artifact_service_for_store,
    _initialize_execution,
    _owner,
)


def _policy() -> OcrExecutionPolicy:
    return OcrExecutionPolicy(
        policy_revision=3,
        timeout_ms=30_000,
        max_input_bytes=DEFAULT_MAX_INPUT_BYTES,
        max_output_bytes=DEFAULT_MAX_OUTPUT_BYTES,
        max_rss_bytes=DEFAULT_MAX_RSS_BYTES,
    )


def _probe(
    *,
    availability: str = "available",
    reason_code: str | None = None,
) -> OcrModelDescriptor:
    available = availability == "available"
    return OcrModelDescriptor(
        model_id=PP_OCR_MODEL_ID,
        display_name="PP-OCR fixture",
        model_kind="lightweight_cpu",
        availability=availability,
        device="cpu",
        engine_version="fixture-engine-1" if available else None,
        model_revision="fixture-model-1" if available else None,
        model_digest_sha256="a" * 64 if available else None,
        dependency_digest_sha256="b" * 64 if available else None,
        license_spdx="Apache-2.0",
        supports_pdf=False,
        reason_code=reason_code,
        detail="fixture probe",
        config=OcrModelConfig(
            default_timeout_ms=30_000,
            max_timeout_ms=120_000,
            max_input_bytes=DEFAULT_MAX_INPUT_BYTES,
            max_output_bytes=DEFAULT_MAX_OUTPUT_BYTES,
            default_max_rss_bytes=DEFAULT_MAX_RSS_BYTES,
        ),
        policy=_policy(),
        checked_at_unix_ms=10,
    )


class _Registry:
    def __init__(self, probe: OcrModelDescriptor) -> None:
        self.probe_result = probe
        self.prepared: list[str] = []
        self.executions: list[dict[str, object]] = []
        self.execute_calls = 0
        self.failure: WorkbenchOcrError | None = None
        self.reconcile_calls = 0
        self.retain_unknown_lease = False
        self.unknown_lease = None

    def prepare_model_now(self, model_id: str) -> None:
        self.prepared.append(model_id)

    def probe(self, model_id: str, **_kwargs) -> OcrModelDescriptor:
        assert model_id == PP_OCR_MODEL_ID
        return self.probe_result

    def execute(
        self,
        payload,
        *,
        cancelled,
        frozen_only,
        attempt_fence_sha256=None,
        materialization_lease=None,
    ):
        assert frozen_only is True
        assert attempt_fence_sha256 is not None
        self.execute_calls += 1
        if cancelled.is_set():
            raise WorkbenchOcrError("llm.workbench.ocr.cancelled")
        input_path = Path(payload["input_path"])
        assert input_path.is_absolute()
        assert input_path.read_bytes() == b"fixture-image"
        self.executions.append(payload)
        if self.failure is not None:
            if (
                self.retain_unknown_lease
                and self.failure.worker_dispatch_state
                is OcrWorkerDispatchState.UNKNOWN
                and materialization_lease is not None
            ):
                materialization_lease.transfer_to_registry()
                self.unknown_lease = materialization_lease
            raise self.failure
        source_sha256 = hashlib.sha256(b"fixture-image").hexdigest()
        return {
            "request_id": payload["request_id"],
            "source_sha256": source_sha256,
            "model_id": PP_OCR_MODEL_ID,
            "execution_kind": "local_ocr",
            "engine_version": payload["expected_engine_version"],
            "model_revision": payload["expected_model_revision"],
            "model_digest_sha256": payload["model_digest_sha256"],
            "dependency_digest_sha256": payload["dependency_digest_sha256"],
            "pages": [
                {
                    "page_index": 0,
                    "width": 2,
                    "height": 2,
                    "source_sha256": source_sha256,
                    "text": "fixture",
                    "regions": [],
                    "warnings": [],
                }
            ],
            "wall_time_ms": 7,
            "peak_rss_bytes": 1024,
            "resource_limit_enforced": True,
        }

    def reconcile_execution(self, *, request_id, attempt_fence_sha256):
        assert request_id.startswith("ocr-")
        assert len(attempt_fence_sha256) == 64
        self.reconcile_calls += 1
        return None


class _Cancellation:
    def __init__(self, *, cancelled: bool = False) -> None:
        self._cancelled = cancelled
        self.reason_code = "task_cancelled" if cancelled else None

    def is_set(self) -> bool:
        return self._cancelled

    def checkpoint_deadline(self) -> None:
        return None


class _Materializer:
    def __init__(self, root: Path) -> None:
        self.root = root
        self.exited = False

    @contextmanager
    def materialize_tool_source(self, _execution_id: str, **kwargs):
        source = kwargs["source"]
        path = self.root / f"{source.sha256}.png"
        path.write_bytes(b"fixture-image")
        try:
            yield str(path.resolve())
        finally:
            path.unlink(missing_ok=True)
            self.exited = True


def _request_and_context(tmp_path: Path, *, attempt_ref: str = "attempt-ocr"):
    content = b"fixture-image"
    source = ArtifactRef(
        artifact_ref="artifact:" + hashlib.sha256(content).hexdigest(),
        sha256=hashlib.sha256(content).hexdigest(),
        media_type="image/png",
        size_bytes=len(content),
    )
    request = ToolBackendRequest.create(
        execution_id="task-ocr",
        generation=1,
        step_id="step-ocr",
        attempt_ref=attempt_ref,
        call_ref="call-ocr",
        descriptor_ref=PP_OCR_DESCRIPTOR_REF,
        descriptor_sha256="d" * 64,
        arguments={TASK_ARTIFACT_ARGUMENT: source.model_dump(mode="json")},
        source_artifacts=(source,),
        idempotency_key=attempt_ref,
        effect_receipt_ref="effect-ocr",
        effect_receipt_sha256="e" * 64,
        timeout_ms=30_000,
        deadline_unix_ms=time.time_ns() // 1_000_000 + 30_000,
    )
    materializer = _Materializer(tmp_path)
    context = ToolBackendExecutionContext(
        execution_id=request.execution_id,
        generation=request.generation,
        step_id=request.step_id,
        attempt_ref=request.attempt_ref,
        request_sha256=request.request_sha256,
        source_artifacts=request.source_artifacts,
        source_fence_sha256=source_artifact_fence_sha256(
            execution_id=request.execution_id,
            generation=request.generation,
            step_id=request.step_id,
            attempt_ref=request.attempt_ref,
            source_artifacts=request.source_artifacts,
        ),
        deadline_monotonic_ns=40_000_000_000,
        cancellation=_Cancellation(),
        _materializer=materializer,
        _monotonic_ns=lambda: 10_000_000_000,
    )
    return request, context, materializer


def test_management_freezes_available_pp_and_keeps_deepseek_dormant() -> None:
    registry = _Registry(_probe())
    components = build_managed_ocr_tool_components(
        registry=registry,
        pp_policy=_policy(),
        checked_at_unix_ms=10,
    )

    descriptors = {item.descriptor_ref: item for item in components.descriptors}
    pp = descriptors[PP_OCR_DESCRIPTOR_REF]
    deepseek = descriptors[DEEPSEEK_OCR_DESCRIPTOR_REF]
    assert pp.display_name == "图像文字识别（PP-OCR）"
    assert deepseek.display_name == "图像文字识别（DeepSeek OCR）"
    assert "识别" in pp.description
    assert "CUDA" in deepseek.description
    assert registry.prepared == [PP_OCR_MODEL_ID]
    assert pp.health.state is ToolAvailabilityState.AVAILABLE
    assert pp.effect_class is ToolEffectClass.READ_ONLY
    assert pp.required_capability_refs == (TASK_ARTIFACT_SOURCE_CAPABILITY_REF,)
    assert set(components.backends) == {PP_OCR_DESCRIPTOR_REF}
    assert deepseek.health.state is ToolAvailabilityState.DORMANT
    assert DEEPSEEK_OCR_DESCRIPTOR_REF not in components.backends
    assert tuple(
        item.descriptor_ref for item in components.attempt_reservation_profiles
    ) == tuple(item.descriptor_ref for item in components.descriptors)
    profiles = {
        item.descriptor_ref: item
        for item in components.attempt_reservation_profiles
    }
    assert (
        profiles[PP_OCR_DESCRIPTOR_REF].descriptor_sha256
        == pp.descriptor_sha256
    )
    assert (
        profiles[DEEPSEEK_OCR_DESCRIPTOR_REF].descriptor_sha256
        == deepseek.descriptor_sha256
    )
    assert (
        profiles[PP_OCR_DESCRIPTOR_REF].profile_sha256
        != profiles[DEEPSEEK_OCR_DESCRIPTOR_REF].profile_sha256
    )
    with pytest.raises(ProductionConfigError, match="backend differs"):
        components.to_managed_non_web_tool_bundle()

    tool_registry = UnifiedToolRegistry()
    for descriptor in components.descriptors:
        tool_registry.register_management_descriptor(descriptor)
    snapshot = tool_registry.seal_management_registry()
    assert _normalize_task_port_tool_refs(
        task_port_refs=("task-port:test",),
        tool_snapshot=snapshot,
        requested={"task-port:test": (PP_OCR_DESCRIPTOR_REF,)},
    ) == {"task-port:test": (PP_OCR_DESCRIPTOR_REF,)}
    with pytest.raises(ProductionConfigError):
        _normalize_task_port_tool_refs(
            task_port_refs=("task-port:test",),
            tool_snapshot=snapshot,
            requested={"task-port:test": (DEEPSEEK_OCR_DESCRIPTOR_REF,)},
        )


def test_all_b09_backends_require_one_explicit_execution_context() -> None:
    for backend_type in (
        PpOcrToolExecutionBackend,
        ToolPackageExecutionBackend,
        ManagedMCPExecutionBackend,
        WebToolExecutionBackend,
    ):
        for operation in ("query", "execute", "reconcile"):
            parameter = inspect.signature(
                getattr(backend_type, operation)
            ).parameters["context"]
            assert parameter.kind is inspect.Parameter.KEYWORD_ONLY
            assert parameter.default is inspect.Parameter.empty


def test_task_context_observes_durable_lifecycle_cancellation(
    tmp_path: Path,
) -> None:
    request, _detached_context, materializer = _request_and_context(tmp_path)
    lifecycle_state = [TaskLifecycleState.ACTIVE]
    now_ns = [10_000_000_000]

    class _Lifecycle:
        def read_lifecycle_view(self, execution_id: str):
            return SimpleNamespace(
                execution_id=execution_id,
                generation=request.generation,
                task_execution=SimpleNamespace(
                    lifecycle_state=lifecycle_state[0],
                ),
            )

    context = TaskToolExecutionContextFactory(
        lifecycle_reader=_Lifecycle(),
        materializer=materializer,
        wall_clock_high_water=DetachedToolWallClockHighWater(
            lambda: request.deadline_unix_ms - request.timeout_ms
        ),
        monotonic_ns=lambda: now_ns[0],
    ).create(request)

    assert context.is_cancelled() is False
    lifecycle_state[0] = TaskLifecycleState.CANCELLING
    now_ns[0] += 50_000_000
    assert context.is_cancelled() is True
    assert context.cancellation_reason_code == (
        "tool_task_generation_or_lifecycle_changed"
    )


def test_task_context_restart_preserves_deadline_and_caps_clock_rollback(
    tmp_path: Path,
) -> None:
    original, _detached_context, materializer = _request_and_context(tmp_path)
    values = original.model_dump(
        mode="python",
        exclude={"schema_version", "request_sha256", "deadline_unix_ms"},
    )
    values["timeout_ms"] = 1_000
    request = ToolBackendRequest.create(
        **values,
        deadline_unix_ms=10_500,
    )

    class _ActiveLifecycle:
        def read_lifecycle_view(self, execution_id: str):
            return SimpleNamespace(
                execution_id=execution_id,
                generation=request.generation,
                task_execution=SimpleNamespace(
                    lifecycle_state=TaskLifecycleState.ACTIVE,
                ),
            )

    wall_ms = [10_000]
    first_store = TaskExecutionStore(tmp_path / "deadline-store")
    _complete_store_startup_handoff(first_store)
    first_authority = MainSessionLeaseManager(
        first_store,
        wall_clock=lambda: wall_ms[0],
    )
    monotonic_ns = [1_000_000_000]
    context = TaskToolExecutionContextFactory(
        lifecycle_reader=_ActiveLifecycle(),
        materializer=materializer,
        wall_clock_high_water=first_authority,
        monotonic_ns=lambda: monotonic_ns[0],
    ).create(request)
    assert context.remaining_timeout_ms() == 500

    monotonic_ns[0] += 400_000_000
    context.checkpoint_deadline()
    assert context.remaining_timeout_ms() == 100
    assert first_authority.observed_wall_clock_high_water(
        request.execution_id
    ) == 10_400

    wall_ms[0] = 8_000
    restarted_authority = MainSessionLeaseManager(
        TaskExecutionStore(tmp_path / "deadline-store"),
        wall_clock=lambda: wall_ms[0],
    )
    restarted = TaskToolExecutionContextFactory(
        lifecycle_reader=_ActiveLifecycle(),
        materializer=materializer,
        wall_clock_high_water=restarted_authority,
        monotonic_ns=lambda: 20_000_000_000,
    ).create(request)
    assert restarted.remaining_timeout_ms() == 100


def test_task_context_deadline_persistence_is_coarser_than_cancellation_polling(
    tmp_path: Path,
) -> None:
    original, _detached_context, materializer = _request_and_context(tmp_path)
    values = original.model_dump(
        mode="python",
        exclude={"schema_version", "request_sha256", "deadline_unix_ms"},
    )
    values["timeout_ms"] = 5_000
    request = ToolBackendRequest.create(
        **values,
        deadline_unix_ms=15_000,
    )
    monotonic_ns = [1_000_000_000]

    class _ActiveLifecycle:
        def read_lifecycle_view(self, execution_id: str):
            return SimpleNamespace(
                execution_id=execution_id,
                generation=request.generation,
                task_execution=SimpleNamespace(
                    lifecycle_state=TaskLifecycleState.ACTIVE,
                ),
            )

    class _RecordingHighWater:
        def __init__(self) -> None:
            self.high_water = 10_000
            self.advance_calls: list[int] = []

        def observed_wall_clock_high_water(self, execution_id: str) -> int:
            assert execution_id == request.execution_id
            return self.high_water

        def advance_observed_wall_clock_high_water(
            self,
            execution_id: str,
            observed_wall_clock_unix_ms: int,
        ) -> int:
            assert execution_id == request.execution_id
            self.advance_calls.append(observed_wall_clock_unix_ms)
            self.high_water = max(self.high_water, observed_wall_clock_unix_ms)
            return self.high_water

    authority = _RecordingHighWater()
    context = TaskToolExecutionContextFactory(
        lifecycle_reader=_ActiveLifecycle(),
        materializer=materializer,
        wall_clock_high_water=authority,
        monotonic_ns=lambda: monotonic_ns[0],
    ).create(request)

    for _ in range(10):
        monotonic_ns[0] += 50_000_000
        assert context.is_cancelled() is False
    assert authority.advance_calls == []

    monotonic_ns[0] = 2_000_000_000
    assert context.is_cancelled() is False
    assert authority.advance_calls == [11_000]

    monotonic_ns[0] = 6_000_000_000
    assert context.is_cancelled() is True
    assert authority.advance_calls == [11_000, 15_000]
    for _ in range(5):
        monotonic_ns[0] += 50_000_000
        assert context.is_cancelled() is True
    assert authority.advance_calls == [11_000, 15_000]


def test_unavailable_pp_is_dormant_and_has_no_backend() -> None:
    registry = _Registry(
        _probe(
            availability="unavailable",
            reason_code="llm.workbench.ocr.model_missing",
        )
    )
    components = build_managed_ocr_tool_components(
        registry=registry,
        pp_policy=_policy(),
        checked_at_unix_ms=10,
        prepare_pp=False,
    )

    pp = next(
        item for item in components.descriptors if item.descriptor_ref == PP_OCR_DESCRIPTOR_REF
    )
    assert pp.health.state is ToolAvailabilityState.DORMANT
    assert components.pp_asset_snapshot is None
    assert components.backends == {}
    components.to_managed_non_web_tool_bundle()


def test_production_owner_uses_exact_roots_without_preparer_thread(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    for name in (
        "YICHEN_PP_OCRV5_DET_MODEL_DIR",
        "YICHEN_PP_OCRV5_REC_MODEL_DIR",
        "YICHEN_PP_OCRV5_MODEL_REVISION",
        "YICHEN_LLM_WORKBENCH_OCR_PYTHON",
        "YICHEN_LLM_WORKBENCH_OCR_WORKER",
    ):
        monkeypatch.delenv(name, raising=False)
    repository_root = Path(__file__).resolve().parents[3]
    roots = WorkbenchRoots.resolve(
        str(tmp_path / "production-data"),
        str(repository_root),
    )
    owner = ManagedOcrProductionOwner.prepare(
        roots=roots,
        credential_root=roots.data_root / "v2_control" / "ocr_model_credentials",
        pp_policy=_policy(),
        checked_at_unix_ms=10,
    )
    try:
        assert owner.registry.resource_root == roots.resource_root
        assert owner.registry._credentials.preparer_thread_active is False
        assert owner.components.to_managed_non_web_tool_bundle()
        owner.open()
        assert owner.opened is True
        assert owner.registry._credentials.preparer_thread_active is False
    finally:
        owner.stop()
    assert owner.closed is True
    assert owner.registry._credentials.preparer_thread_active is False


def _synthetic_available_production_owner(tmp_path: Path) -> ManagedOcrProductionOwner:
    repository_root = Path(__file__).resolve().parents[3]
    roots = WorkbenchRoots.resolve(
        str(tmp_path / "production-data"),
        str(repository_root),
    )
    registry = WorkbenchOcrRegistry(
        roots.resource_root,
        ocr_runtime_root=roots.ocr_runtime_root,
        model_asset_root=roots.model_asset_root,
        credential_root=roots.data_root / "v2_control" / "ocr_model_credentials",
    )
    components = build_managed_ocr_tool_components(
        registry=registry,
        pp_policy=_policy(),
        checked_at_unix_ms=10,
        prepare_pp=False,
        _frozen_pp_probe=_probe(),
    )
    return ManagedOcrProductionOwner(
        roots=roots,
        credential_root=roots.data_root / "v2_control" / "ocr_model_credentials",
        registry=registry,
        components=components,
    )


def test_production_owner_seals_exact_ocr_provenance_and_refuses_foreign_stop(
    tmp_path: Path,
) -> None:
    owner = _synthetic_available_production_owner(tmp_path)
    registry = owner.registry
    backend = owner.components.backends[PP_OCR_DESCRIPTOR_REF]
    authority = owner.components.backend_identity_authorities[
        OCR_EXECUTION_AUTHORITY_REF
    ]
    original_registry = backend._registry
    original_command = registry.worker_command
    original_script = registry.worker_script
    original_credentials = registry._credentials
    try:
        bundle = owner.components.to_managed_non_web_tool_bundle()
        assert bundle.backends[PP_OCR_DESCRIPTOR_REF] is backend
        assert bundle.backend_identity_authorities[
            OCR_EXECUTION_AUTHORITY_REF
        ] is authority
        with pytest.raises(OcrToolAdapterError, match="sealed"):
            owner.registry = registry
        with pytest.raises(OcrToolAdapterError, match="sealed"):
            owner.components = owner.components
        with pytest.raises(OcrToolAdapterError, match="sealed"):
            authority._backend = backend

        owner.open()
        assert authority.verify_backend_identity(
            descriptor=backend._descriptor,
            backend=backend,
        ) is True

        registry.worker_command = ("foreign-ocr-worker",)
        assert authority.verify_backend_identity(
            descriptor=backend._descriptor,
            backend=backend,
        ) is False
        with pytest.raises(OcrToolAdapterError, match="provenance"):
            owner.stop()
        assert owner.closed is False
        registry.worker_command = original_command

        registry.worker_script = tmp_path / "foreign_worker.py"
        assert authority.verify_backend_identity(
            descriptor=backend._descriptor,
            backend=backend,
        ) is False
        registry.worker_script = original_script

        registry._credentials = object()
        assert authority.verify_backend_identity(
            descriptor=backend._descriptor,
            backend=backend,
        ) is False
        registry._credentials = original_credentials

        backend._registry = object()
        assert authority.verify_backend_identity(
            descriptor=backend._descriptor,
            backend=backend,
        ) is False
        backend._registry = original_registry
    finally:
        registry.worker_command = original_command
        registry.worker_script = original_script
        registry._credentials = original_credentials
        backend._registry = original_registry
        if not owner.closed:
            owner.stop()
    assert owner.closed is True
    assert authority.verify_backend_identity(
        descriptor=backend._descriptor,
        backend=backend,
    ) is True
    closed_bundle = owner.components.to_managed_non_web_tool_bundle()
    assert closed_bundle.backends[PP_OCR_DESCRIPTOR_REF] is backend
    with pytest.raises(WorkbenchOcrError, match="worker_admission_closed"):
        registry.start()


def test_production_owner_refuses_false_close_while_worker_or_lease_is_unsettled(
    tmp_path: Path,
) -> None:
    owner = _synthetic_available_production_owner(tmp_path)
    releases: list[str] = []

    class _UnreapedProcess:
        def __init__(self) -> None:
            self.returncode: int | None = None
            self.stdin = None
            self.stdout = None
            self.stderr = None

        def poll(self) -> int | None:
            return self.returncode

        def kill(self) -> None:
            return None

        def wait(self, *, timeout: int) -> int:
            del timeout
            if self.returncode is None:
                raise TimeoutError("synthetic OCR child is still active")
            return self.returncode

    request = OcrExecuteRequest(
        request_id="ocr-owner-stop-unsettled",
        model_id=PP_OCR_MODEL_ID,
        input_path=str((tmp_path / "unread-input.png").resolve()),
        source_sha256="a" * 64,
        expected_engine_version="fixture-engine-1",
        expected_model_revision="fixture-model-1",
        model_digest_sha256="c" * 64,
        dependency_digest_sha256="d" * 64,
        policy_revision=1,
        timeout_ms=1_000,
        max_input_bytes=DEFAULT_MAX_INPUT_BYTES,
        max_output_bytes=DEFAULT_MAX_OUTPUT_BYTES,
        max_rss_bytes=DEFAULT_MAX_RSS_BYTES,
    )
    lease = OcrWorkerMaterializationLease(lambda: releases.append("released"))
    process = _UnreapedProcess()
    registry = owner.registry
    tracked = registry._begin_tracked_worker(
        request=request,
        credential=object(),
        attempt_fence_sha256="e" * 64,
        materialization_lease=lease,
    )
    registry._attach_tracked_process(tracked, process)
    owner.open()

    with pytest.raises(WorkbenchOcrError) as failure:
        owner.stop()

    assert failure.value.worker_dispatch_state is OcrWorkerDispatchState.UNKNOWN
    assert owner.closed is False
    assert owner.opened is True
    assert registry.active_worker_count == 1
    assert lease.registry_owned is True
    assert releases == []

    process.returncode = 1
    owner.stop()

    assert owner.closed is True
    assert registry.active_worker_count == 0
    assert lease.released is True
    assert releases == ["released"]


def test_production_owner_stop_closes_worker_admission_before_new_execution(
    tmp_path: Path,
) -> None:
    owner = _synthetic_available_production_owner(tmp_path)
    registry = owner.registry
    request = OcrExecuteRequest(
        request_id="ocr-owner-stop-admission",
        model_id=PP_OCR_MODEL_ID,
        input_path=str((tmp_path / "unread-input.png").resolve()),
        source_sha256="a" * 64,
        expected_engine_version="fixture-engine-1",
        expected_model_revision="fixture-model-1",
        model_digest_sha256="c" * 64,
        dependency_digest_sha256="d" * 64,
        policy_revision=1,
        timeout_ms=1_000,
        max_input_bytes=DEFAULT_MAX_INPUT_BYTES,
        max_output_bytes=DEFAULT_MAX_OUTPUT_BYTES,
        max_rss_bytes=DEFAULT_MAX_RSS_BYTES,
    )
    retained_lease = OcrWorkerMaterializationLease(lambda: None)
    retained = registry._begin_tracked_worker(
        request=request,
        credential=object(),
        attempt_fence_sha256="e" * 64,
        materialization_lease=retained_lease,
    )
    owner.open()

    with pytest.raises(WorkbenchOcrError) as failure:
        owner.stop()

    assert failure.value.worker_dispatch_state is OcrWorkerDispatchState.UNKNOWN
    assert owner.closed is False
    assert registry.active_worker_count == 1

    rejected_lease = OcrWorkerMaterializationLease(lambda: None)
    with pytest.raises(WorkbenchOcrError) as rejection:
        registry._begin_tracked_worker(
            request=request,
            credential=object(),
            attempt_fence_sha256="f" * 64,
            materialization_lease=rejected_lease,
        )

    assert rejection.value.code == "llm.workbench.ocr.worker_admission_closed"
    assert rejection.value.worker_dispatch_state is OcrWorkerDispatchState.NOT_STARTED
    assert rejected_lease.registry_owned is False
    assert rejected_lease.released is False
    assert registry.active_worker_count == 1
    assert owner.closed is False

    rejected_lease.release_from_adapter()
    registry._release_tracked_worker(retained, allow_not_started=True)
    owner.stop()

    assert owner.closed is True
    with pytest.raises(WorkbenchOcrError, match="worker_admission_closed"):
        registry.start()


def test_production_owner_prepare_stops_registry_when_constructor_fails(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    for name in (
        "YICHEN_PP_OCRV5_DET_MODEL_DIR",
        "YICHEN_PP_OCRV5_REC_MODEL_DIR",
        "YICHEN_PP_OCRV5_MODEL_REVISION",
        "YICHEN_LLM_WORKBENCH_OCR_PYTHON",
        "YICHEN_LLM_WORKBENCH_OCR_WORKER",
    ):
        monkeypatch.delenv(name, raising=False)
    repository_root = Path(__file__).resolve().parents[3]
    roots = WorkbenchRoots.resolve(
        str(tmp_path / "production-data"),
        str(repository_root),
    )
    stopped: list[WorkbenchOcrRegistry] = []
    original_stop = WorkbenchOcrRegistry.stop

    def track_stop(registry: WorkbenchOcrRegistry) -> None:
        stopped.append(registry)
        original_stop(registry)

    def fail_constructor(self, **_kwargs) -> None:
        raise OcrToolAdapterError("synthetic owner constructor failure")

    monkeypatch.setattr(WorkbenchOcrRegistry, "stop", track_stop)
    monkeypatch.setattr(ManagedOcrProductionOwner, "__init__", fail_constructor)

    with pytest.raises(OcrToolAdapterError, match="synthetic owner constructor failure"):
        ManagedOcrProductionOwner.prepare(
            roots=roots,
            credential_root=roots.data_root / "v2_control" / "ocr_model_credentials",
            pp_policy=_policy(),
            checked_at_unix_ms=10,
        )

    assert len(stopped) == 1


def test_source_fence_rejects_paths_and_non_step_artifacts() -> None:
    registry = _Registry(_probe())
    components = build_managed_ocr_tool_components(
        registry=registry,
        pp_policy=_policy(),
        checked_at_unix_ms=10,
    )
    descriptor = next(
        item for item in components.descriptors if item.descriptor_ref == PP_OCR_DESCRIPTOR_REF
    )
    source = ArtifactRef(
        artifact_ref="artifact:source",
        sha256="a" * 64,
        media_type="image/png",
        size_bytes=10,
    )
    with pytest.raises(ValueError):
        descriptor.validate_arguments(
            {
                TASK_ARTIFACT_ARGUMENT: source.model_dump(mode="json"),
                "input_path": "C:/outside.png",
            }
        )
    with pytest.raises(ToolExecutionContextError):
        bind_disclosed_source_artifacts(
            descriptor=descriptor,
            arguments={TASK_ARTIFACT_ARGUMENT: source.model_dump(mode="json")},
            disclosed_artifacts=(),
        )


def test_pp_backend_materializes_once_and_uses_frozen_registry_execution(
    tmp_path: Path,
) -> None:
    registry = _Registry(_probe())
    components = build_managed_ocr_tool_components(
        registry=registry,
        pp_policy=_policy(),
        checked_at_unix_ms=10,
        wall_clock_ms=lambda: 100,
        monotonic_ns=lambda: 10_000_000_000,
    )
    backend = components.backends[PP_OCR_DESCRIPTOR_REF]
    request, context, materializer = _request_and_context(tmp_path)

    assert backend.query(request, context=context) is None
    outcome = backend.execute(request, context=context)
    assert outcome.state.value == "succeeded"
    assert outcome.executed is True
    assert outcome.effect is False
    assert registry.executions and materializer.exited
    assert backend.reconcile(request, context=context) is None
    payload_bytes = len(canonical_json_bytes(outcome.model_dump(mode="json")["payload"]))
    assert outcome.measurement_provenance[0].method_ref == "workbench.ocr.pp.local-receipt.v2"
    assert outcome.cumulative_usage.artifact_bytes.value == 0
    assert outcome.cumulative_usage.step_working_set_bytes.value == len(b"fixture-image") + payload_bytes
    canonical = CanonicalToolOutcome.create(
        **outcome.model_dump(
            mode="python",
            exclude={"schema_version", "outcome_sha256", "state", "measurement_responsibility_receipt_ref"},
        ),
        attempt_state=outcome.state,
        idempotency_key=request.idempotency_key,
    )
    store = TaskExecutionStore(tmp_path / "projection-store")
    _initialize_execution(store, request.execution_id)
    projected = ToolResultProjector(_artifact_service_for_store(store)).project(
        execution_id=request.execution_id,
        owner=_owner(request.execution_id),
        generation=request.generation,
        created_sequence=1,
        call_ref=request.call_ref,
        descriptor=next(item for item in components.descriptors if item.descriptor_ref == PP_OCR_DESCRIPTOR_REF),
        outcome=canonical,
    )
    assert projected.artifact_bundle.descriptor.artifact.size_bytes == payload_bytes
    assert projected.lossless_measurement.artifact_bytes.value == payload_bytes
    assert projected.lossless_measurement.step_working_set_bytes == outcome.cumulative_usage.step_working_set_bytes
    profile = next(
        item for item in components.attempt_reservation_profiles
        if item.descriptor_ref == PP_OCR_DESCRIPTOR_REF
    )
    assert profile.profile_ref.endswith(".v2")
    assert profile.reservation.model_projection_bytes == 2 * 32 * 1024
    assert profile.reservation.ui_projection_bytes == 2 * 12 * 1024
    assert profile.reservation.database_write_bytes == 2 * 12 * 1024
    assert all(
        getattr(projected.lossless_measurement, field).value <= getattr(profile.reservation, field)
        for field in type(profile.reservation).model_fields
    )


@pytest.mark.parametrize(
    ("dispatch_state", "expected_executed"),
    [
        (OcrWorkerDispatchState.NOT_STARTED, False),
        (OcrWorkerDispatchState.STARTED, True),
    ],
)
def test_pp_backend_settlement_uses_typed_worker_dispatch_fact(
    tmp_path: Path,
    dispatch_state: OcrWorkerDispatchState,
    expected_executed: bool,
) -> None:
    registry = _Registry(_probe())
    registry.failure = WorkbenchOcrError(
        "llm.workbench.ocr.worker_failed",
        worker_dispatch_state=dispatch_state,
    )
    components = build_managed_ocr_tool_components(
        registry=registry,
        pp_policy=_policy(),
        checked_at_unix_ms=10,
    )
    request, context, _materializer = _request_and_context(tmp_path)

    outcome = components.backends[PP_OCR_DESCRIPTOR_REF].execute(
        request,
        context=context,
    )

    assert outcome.state.value == "failed"
    assert outcome.executed is expected_executed
    assert outcome.disposition.value == (
        "executed_no_effect" if expected_executed else "not_executed"
    )


def test_pp_backend_delegates_pre_spawn_cancellation_to_registry(
    tmp_path: Path,
) -> None:
    registry = _Registry(_probe())
    components = build_managed_ocr_tool_components(
        registry=registry,
        pp_policy=_policy(),
        checked_at_unix_ms=10,
    )
    request, context, materializer = _request_and_context(tmp_path)
    context = replace(
        context,
        cancellation=_Cancellation(cancelled=True),
    )

    outcome = components.backends[PP_OCR_DESCRIPTOR_REF].execute(
        request,
        context=context,
    )

    assert registry.execute_calls == 1
    assert materializer.exited is True
    assert outcome.state.value == "cancelled"
    assert outcome.executed is False
    assert outcome.disposition.value == "not_executed"


def test_pp_backend_leaves_unknown_dispatch_for_b09_recovery(tmp_path: Path) -> None:
    registry = _Registry(_probe())
    registry.failure = WorkbenchOcrError(
        "llm.workbench.ocr.worker_failed",
        worker_dispatch_state=OcrWorkerDispatchState.UNKNOWN,
    )
    registry.retain_unknown_lease = True
    components = build_managed_ocr_tool_components(
        registry=registry,
        pp_policy=_policy(),
        checked_at_unix_ms=10,
    )
    request, context, materializer = _request_and_context(tmp_path)

    with pytest.raises(WorkbenchOcrError):
        components.backends[PP_OCR_DESCRIPTOR_REF].execute(
            request,
            context=context,
        )

    assert registry.unknown_lease is not None
    assert registry.unknown_lease.registry_owned is True
    assert materializer.exited is False
    registry.unknown_lease.release_from_registry()
    assert materializer.exited is True
