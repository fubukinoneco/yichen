"""Standalone boundary tests; not a production graph/performance certificate."""
from dataclasses import replace
from types import SimpleNamespace

import pytest

from core.yichen_llm_workbench.v2 import kernel as kernel_module
from core.yichen_llm_workbench.v2.task_runtime_kernel import CurrentTaskProductionKernel
from core.yichen_llm_workbench.v2.task_runtime_state import (
    RuntimeTaskRegistry, RuntimeValueRef, RuntimeDataRef, RuntimeAttemptKind,
    RuntimeAttemptStatus, RuntimeTaskStatus, RuntimeStateConflict,
)
from core.yichen_llm_workbench.v2.task_runtime_tools import CurrentTaskToolRuntime
from core.yichen_llm_workbench.v2.task_runtime_web import CurrentWebMeasurements, CurrentWebToolBackend
from core.yichen_llm_workbench.v2.tools.execution_context import ToolExecutionContextError
from core.yichen_llm_workbench.v2.tools.generic_package_host import GenericToolPackageHost, GenericPackageTransportResponse
from core.yichen_llm_workbench.v2.tools.package_adapter import ToolPackageDescriptorAdapter, ToolPackageExecutionBackend
from tests.yichen_llm_workbench.v2.test_unified_tools import (
    _common_descriptor, _registry_context, _owner, _outcome, EXECUTION_ID, NOW,
)
from tests.yichen_llm_workbench.v2.test_managed_runtime import (
    _manifest, _package_binding, _package_result, _ArtifactIngestor, _Transport,
)


class Projection:
    def __init__(self):
        self.calls = []

    def project(self, **values):
        self.calls.append(values)
        return SimpleNamespace(lossless_measurement=values["outcome"].cumulative_usage)


def setup(monkeypatch, descriptor, backend, *, descriptors=None):
    # This isolates adapter contracts. Full kernel issuer tests belong to the
    # integrated acceptance workload, not this uninitialized kernel fixture.
    kernel = object.__new__(CurrentTaskProductionKernel)
    owned = []
    monkeypatch.setattr(kernel_module, "_kernel_is_issued", lambda value: value is kernel)
    monkeypatch.setattr(CurrentTaskProductionKernel, "_owns_current_tool_runtime", lambda self, value: self is kernel and value in owned, raising=False)
    monkeypatch.setattr(CurrentTaskProductionKernel, "_authorize_current_tool_scope", lambda self, *args: self is kernel, raising=False)
    monkeypatch.setattr(CurrentTaskProductionKernel, "_current_task_tool_bundle", lambda self, execution_id: None)
    registry = RuntimeTaskRegistry()
    owner = registry.admit(execution_id=EXECUTION_ID, command_id="admit", admission=RuntimeValueRef("input", ()))
    if descriptors is None:
        _, envelope, disclosure = _registry_context(descriptor)
    else:
        from core.yichen_llm_workbench.v2.tools.registry import UnifiedToolRegistry, TaskToolEnvelopeRequest
        tool_registry = UnifiedToolRegistry(clock=lambda: NOW)
        for item in descriptors:
            tool_registry.register_management_descriptor(item)
        snapshot = tool_registry.seal_management_registry()
        refs = tuple(item.descriptor_ref for item in descriptors)
        envelope = tool_registry.freeze_task_envelope(TaskToolEnvelopeRequest(created_by_controller=True,
            execution_id=EXECUTION_ID, generation=1, management_registry_sha256=snapshot.registry_sha256,
            allowed_tool_refs=refs,
            allowed_capability_refs=tuple(dict.fromkeys(ref for item in descriptors for ref in item.required_capability_refs)),
            allowed_permission_refs=tuple(dict.fromkeys(ref for item in descriptors for ref in item.security.permission_refs)),
            policy_ref="policy:task-tools", frozen_at_unix_ms=NOW))
        disclosure = tool_registry.disclose_step_tools(envelope=envelope, step_id="step-1", descriptor_refs=refs,
            policy_receipt_ref="policy-receipt-1", disclosed_at_unix_ms=NOW)
    projector = Projection()
    runtime = CurrentTaskToolRuntime(kernel=kernel, registry=registry,
        backends={descriptor.descriptor_ref: backend}, projector=projector,
        monotonic_ns=lambda: 0, clock=lambda: NOW)
    owned.append(runtime)
    runtime.bind_task(owner=owner, envelope=envelope, agent_owner=_owner())
    token = owner.claim_attempt(expected=owner.snapshot().version, command_id="claim", attempt_id="attempt-current",
        kind=RuntimeAttemptKind.TOOL, request_ref=RuntimeDataRef("request")).attempt
    call = dict(owner=owner, expected=owner.snapshot().version, token=token, disclosure=disclosure,
        step_id="step-1", call_ref="call-current", descriptor_ref=descriptor.descriptor_ref,
        arguments={"message": "hello"}, idempotency_key="idem-current", deadline_unix_ms=NOW + 5000)
    return runtime, owner, token, call, projector


def test_exact_owner_dispatch_once_and_context_revoked(monkeypatch):
    descriptor = _common_descriptor()

    class Backend:
        descriptor_ref = descriptor.descriptor_ref
        calls = 0

        def execute(self, request, *, context):
            context.assert_request(request)
            context.execution_control().assert_current_authority()
            self.request, self.context = request, context
            self.calls += 1
            return _outcome(attempt_ref=request.attempt_ref)

    backend = Backend()
    runtime, owner, token, call, projector = setup(monkeypatch, descriptor, backend)
    journal = []
    result = runtime.execute(**call, before_dispatch=lambda request: journal.append(request))
    assert result.dispatched and backend.calls == 1
    assert len(projector.calls) == len(journal) == 1
    repeated = runtime.execute(**call, before_dispatch=lambda request: journal.append(request))
    assert repeated.error_code == "tool_dispatch_already_consumed"
    assert backend.calls == len(journal) == 1
    with pytest.raises(ToolExecutionContextError):
        backend.context.assert_request(backend.request)
    assert owner.snapshot().status is RuntimeTaskStatus.ACTIVE


def test_context_clone_cannot_manufacture_authorization(monkeypatch):
    descriptor = _common_descriptor()

    class Backend:
        descriptor_ref = descriptor.descriptor_ref

        def execute(self, request, *, context):
            with pytest.raises(ToolExecutionContextError):
                replace(context).assert_request(request)
            return _outcome(attempt_ref=request.attempt_ref)

    runtime, _, _, call, _ = setup(monkeypatch, descriptor, Backend())
    runtime.execute(**call)


def test_failed_request_journal_never_starts_backend(monkeypatch):
    descriptor = _common_descriptor()
    backend = SimpleNamespace(descriptor_ref=descriptor.descriptor_ref, execute=lambda *args, **kwargs: pytest.fail("physical call"))
    runtime, owner, token, call, _ = setup(monkeypatch, descriptor, backend)

    def fail(_request):
        raise OSError("journal unavailable")

    with pytest.raises(OSError):
        runtime.execute(**call, before_dispatch=fail)
    assert owner.attempt(token).status is RuntimeAttemptStatus.CLAIMED


def test_backend_exception_unknown_does_not_cancel_task(monkeypatch):
    descriptor = _common_descriptor()

    class Backend:
        descriptor_ref = descriptor.descriptor_ref

        def execute(self, *_args, **_kwargs):
            raise OSError("response lost after physical call")

        def reconcile(self, request, *, context):
            context.assert_request(request)
            return None

    runtime, owner, token, call, _ = setup(monkeypatch, descriptor, Backend())
    result = runtime.execute(**call)
    assert result.outcome.outcome_known is False
    assert result.outcome.cumulative_usage.unknown_dimensions()
    assert owner.snapshot().status is RuntimeTaskStatus.ACTIVE
    assert runtime.reconcile(owner=owner, token=token).error_code == "tool_outcome_still_unknown"


def test_schema_scope_and_stale_revision_prevent_effect(monkeypatch):
    descriptor = _common_descriptor()
    backend = SimpleNamespace(descriptor_ref=descriptor.descriptor_ref, execute=lambda *args, **kwargs: pytest.fail("physical call"))
    runtime, owner, token, call, _ = setup(monkeypatch, descriptor, backend)
    assert runtime.execute(**{**call, "arguments": {"unexpected": 1}}).error_code == "tool_arguments_rejected"
    assert runtime.execute(**{**call, "descriptor_ref": "foreign"}).error_code == "tool_scope_rejected"
    stale = replace(call["expected"], revision=0)
    with pytest.raises(RuntimeStateConflict):
        runtime.execute(**{**call, "expected": stale})
    assert owner.attempt(token).status is RuntimeAttemptStatus.CLAIMED


def test_real_generic_host_and_package_backend_use_current_transport(monkeypatch):
    manifest = _manifest()
    binding = _package_binding(manifest)
    descriptor = ToolPackageDescriptorAdapter().adapt(manifest, binding.descriptor_binding())[0]
    events = []
    transport = _Transport(response=GenericPackageTransportResponse(result=_package_result(
        attempt_ref="attempt-current", authority_ref=binding.host_authority_ref)), events=events)
    host = GenericToolPackageHost(manifest=manifest, binding=binding, transport=transport, artifact_ingestor=_ArtifactIngestor(events))
    backend = ToolPackageExecutionBackend(descriptor=descriptor, host=host)
    runtime, owner, _, call, _ = setup(monkeypatch, descriptor, backend)
    call["arguments"] = {"base_revision": 1, "action": {}}
    result = runtime.execute(**call)
    assert result.outcome.outcome_known is True
    assert result.outcome.executed is True
    assert events == ["invoke"]
    request = transport.requests[0]
    assert request.current_owner_epoch == owner.snapshot().version.owner_epoch
    assert request.effect_receipt_ref is None
    assert request.arguments == call["arguments"]
    assert not hasattr(result.request, "effect_receipt_sha256")


def test_current_epoch_text_alone_is_not_host_authority():
    from core.yichen_llm_workbench.v2.tools.execution_context import ToolExecutionControl
    control = ToolExecutionControl(execution_id="task", generation=1, step_id="step", attempt_ref="attempt",
        request_sha256="a" * 64, deadline_monotonic_ns=100, cancellation=None, _monotonic_ns=lambda: 0,
        current_owner_epoch="fabricated")
    with pytest.raises(ToolExecutionContextError):
        control.assert_current_authority()


def test_web_measurement_is_actual_subcalls_not_assumed_zero():
    recorder = CurrentWebMeasurements()
    provider = recorder.begin_provider_call("provider")
    page = recorder.begin_search_page_get("source", 0)
    recorder.complete_provider_call(provider, elapsed_ms=3, success=True, error_code=None)
    _, pending = recorder.snapshot()
    assert pending.wall_time_ms.value is None
    assert pending.tool_cost_units.value == pending.search_queries.value == 2
    recorder.complete_page_get(page, elapsed_ms=7, success=True, error_code=None, transfer_payload_bytes=11, decompressed_bytes=14)
    facts, settled = recorder.snapshot()
    assert settled.wall_time_ms.value == 10
    assert settled.page_reads.value == 1
    assert facts[1]["transfer_payload_bytes"] == 11


def test_web_public_backend_cannot_bypass_current_service_dispatch():
    backend = object.__new__(CurrentWebToolBackend)
    backend._runtime_identity_authority = SimpleNamespace(_active={})
    with pytest.raises(ToolExecutionContextError):
        backend._verify_dispatch_capability(SimpleNamespace(execution_id="foreign", attempt_ref="foreign"))


def test_real_web_service_current_broker_preserves_policy_and_projection(monkeypatch):
    import time
    from core.yichen_llm_workbench.v2.tools.web import create_web_tool_descriptors, WEB_OPEN_DESCRIPTOR_REF
    from core.yichen_llm_workbench.v2.task_runtime_tools import CurrentToolProjector
    from core.yichen_llm_workbench.v2.task_runtime_web import bind_current_web_services, release_current_web_services
    from core.yichen_llm_workbench.search import WebSearchService
    from core.yichen_llm_workbench.contracts import WebSearchSettingsConfig
    from core.yichen_llm_workbench.web_open import WebOpenService
    from core.yichen_llm_workbench.web_open import ManagedProcessWebSupervisor
    from tests.yichen_llm_workbench.web_worker_fixtures import OnePageTransport, BoundedResolver, BoundedReaders, AllowRobotsPolicy
    descriptors = create_web_tool_descriptors(production_kernel_managed=True, checked_at_unix_ms=NOW)
    descriptor = next(item for item in descriptors if item.descriptor_ref == WEB_OPEN_DESCRIPTOR_REF)
    runtime, owner, _, call, _ = setup(monkeypatch, descriptor, object(), descriptors=descriptors)
    runtime._backends.clear()
    runtime._projector = CurrentToolProjector()
    runtime._monotonic_ns = time.monotonic_ns
    call["deadline_unix_ms"] = NOW + descriptor.timeout_ms
    search = WebSearchService(WebSearchSettingsConfig(), so360_runner=lambda *_args: [],
        local_no_api_min_interval_seconds=0)
    opened = WebOpenService(transport=OnePageTransport(), resolver=BoundedResolver(), readers=BoundedReaders(),
        robots_policy=AllowRobotsPolicy(), supervisor=ManagedProcessWebSupervisor(), wall_clock_ms=lambda: NOW)
    bind_current_web_services(runtime=runtime, descriptors=descriptors, search_service=search, open_service=opened)
    try:
        call["arguments"] = {"url": "https://example.test/records/42?view=public"}
        result = runtime.execute(**call)
        assert result.error_code is None
        assert result.outcome.executed and result.outcome.cumulative_usage.page_reads.value >= 1
        assert result.projected_result is None and result.model_content is not None
        assert result.artifacts == ()
        assert "artifact_ref" not in result.model_content["result"]
        assert owner.snapshot().status is RuntimeTaskStatus.ACTIVE
    finally:
        release_current_web_services(runtime)


def test_current_projection_failure_preserves_physical_outcome(monkeypatch):
    from core.yichen_llm_workbench.v2.task_runtime_tools import CurrentToolProjector
    descriptor = _common_descriptor()
    backend = SimpleNamespace(descriptor_ref=descriptor.descriptor_ref,
        execute=lambda request, **kwargs: _outcome(attempt_ref=request.attempt_ref))
    runtime, owner, _, call, _ = setup(monkeypatch, descriptor, backend)
    runtime._projector = CurrentToolProjector()
    monkeypatch.setattr(CurrentToolProjector, "project_current", lambda *args, **kwargs: (_ for _ in ()).throw(ValueError("projection")))
    result = runtime.execute(**call)
    assert result.error_code == "tool_projection_failed" and result.outcome.outcome_known
    assert owner.snapshot().status is RuntimeTaskStatus.ACTIVE


def test_current_artifact_store_checks_scope_and_real_bytes(tmp_path):
    from core.yichen_llm_workbench.v2.task_runtime_artifacts import CurrentTaskArtifactStore
    registry = RuntimeTaskRegistry()
    for execution in ("one", "two"):
        registry.admit(execution_id=execution, command_id="admit:" + execution, admission=RuntimeValueRef("input", ()))
    store = CurrentTaskArtifactStore(directory=tmp_path / "artifacts", registry=registry)
    try:
        ref = store.put_artifact("one", b"actual source bytes", media_type="text/plain")
        assert store.read_artifact("one", ref) == b"actual source bytes"
        with pytest.raises((OSError, ValueError, RuntimeError)):
            store.read_artifact("two", ref)
    finally:
        store.close()


def test_artifact_retention_protects_parent_referenced_child_scope(tmp_path):
    import os
    from datetime import datetime, timedelta, timezone
    from core.yichen_llm_workbench.v2.task_runtime_artifacts import CurrentTaskArtifactStore
    registry = RuntimeTaskRegistry()
    registry.admit(execution_id="child", command_id="admit-child", admission=RuntimeValueRef("input", ()))
    store = CurrentTaskArtifactStore(directory=tmp_path / "artifacts", registry=registry)
    now = datetime.now(timezone.utc)
    try:
        artifact = store.put_artifact("child", b"child output", media_type="text/plain")
        path = store._path("child", artifact.sha256)
        expired = (now - timedelta(days=8)).timestamp()
        os.utime(path, (expired, expired))
        assert store.cleanup(now=now, protected_execution_ids={"child"}) == ()
        assert store.read_artifact("child", artifact) == b"child output"
        assert store.cleanup(now=now, protected_execution_ids=()) == (path.name,)
    finally:
        store.close()


def test_managed_ocr_backend_reads_only_current_disclosed_artifact(monkeypatch, tmp_path):
    from pathlib import Path
    from core.yichen_llm_workbench.v2.tools.ocr_adapter import build_managed_ocr_tool_components, PP_OCR_DESCRIPTOR_REF
    from core.yichen_llm_workbench.v2.task_runtime_artifacts import CurrentTaskArtifactStore, CurrentToolSourceMaterializer
    from core.yichen_llm_workbench.v2.task_runtime_tools import CurrentToolProjector
    from tests.yichen_llm_workbench.v2.test_ocr_tool_adapter import _Registry, _probe, _policy
    worker = _Registry(_probe())
    components = build_managed_ocr_tool_components(registry=worker, pp_policy=_policy(), checked_at_unix_ms=NOW, prepare_pp=False)
    descriptor = next(item for item in components.descriptors if item.descriptor_ref == PP_OCR_DESCRIPTOR_REF)
    backend = components.backends[descriptor.descriptor_ref]
    runtime, owner, _, call, _ = setup(monkeypatch, descriptor, backend)
    store = CurrentTaskArtifactStore(directory=tmp_path / "artifacts", registry=runtime._registry)
    runtime._materializer = CurrentToolSourceMaterializer(artifact_store=store, runtime=runtime)
    runtime._projector = CurrentToolProjector()
    try:
        source = store.put_artifact(EXECUTION_ID, b"fixture-image", media_type="image/png")
        call["arguments"] = {"source_artifact": source.model_dump(mode="json")}
        rejected = runtime.execute(**call)
        assert rejected.dispatched is False and worker.execute_calls == 0
        result = runtime.execute(**call, disclosed_artifacts=(source,))
        assert result.outcome.outcome_known and result.outcome.executed
        assert worker.execute_calls == 1
        assert not Path(worker.executions[0]["input_path"]).exists()
    finally:
        store.close()
