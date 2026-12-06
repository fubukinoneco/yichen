from __future__ import annotations

import concurrent.futures
import inspect
import json
import threading
import time
from dataclasses import replace
from pathlib import Path

import httpx
import pytest
from pydantic import ValidationError

import core.yichen_llm_workbench.v2.tools.web as web_tools_module
import core.yichen_llm_workbench.web_open as web_open_module

from core.yichen_llm_workbench.v2.artifacts import (
    ArtifactIngressService,
    ArtifactSourceKind,
    OutputProjectorRegistry,
)
from core.yichen_llm_workbench.contracts import (
    WebSearchBackend,
    WebSearchSettingsConfig,
)
from core.yichen_llm_workbench.search import WebSearchError, WebSearchService
from core.yichen_llm_workbench.v2.contracts import (
    AgentExecutionOwner,
    ToolAttemptState,
    canonical_json_bytes,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.config import WorkbenchV2Settings
from core.yichen_llm_workbench.v2.credential_store import CredentialStore
from core.yichen_llm_workbench.v2.contracts import StepToolDisclosureIntent
from core.yichen_llm_workbench.v2.store import (
    DEFAULT_MAX_TRANSACTION_BYTES,
    LedgerEvent,
    LedgerTransaction,
    TaskExecutionStore,
)
from core.yichen_llm_workbench.v2.tools import (
    B03DurableWebToolAttemptRepository,
    B03DurableToolAttemptLedger,
    CanonicalToolOutcome,
    InMemoryToolBudgetAuthority,
    InMemoryWebToolAttemptRepository,
    TaskToolEnvelopeRequest,
    ToolBackendRequest,
    ToolAuthorizationDecision,
    ToolGatewayInvocation,
    UnifiedToolExecutionGateway,
    UnifiedToolRegistry,
    create_managed_web_runtime_composition,
    create_web_tool_descriptors,
    create_web_result_projector,
    register_web_management_components,
)
from core.yichen_llm_workbench.v2.tools.registry import (
    controller_step_disclosure_refs,
)
from core.yichen_llm_workbench.v2.tools.web import (
    WEB_OPEN_DESCRIPTOR_REF,
    WEB_SEARCH_DESCRIPTOR_REF,
    WebToolExecutionBackend as ProductionWebToolExecutionBackend,
    WebAttemptTransitionKind,
    WebToolAttemptConflictError,
)
from tests.yichen_llm_workbench.web_runtime_harness import (
    GatewayOnlyTestWebToolExecutionBackend,
    WebRuntimeComposition,
    WebRuntimeTestFactory,
    WebToolExecutionBackend,
)
from core.yichen_llm_workbench.v2.tools.execution_gateway import (
    ToolGatewayDormantError,
)


def _disclose_web_research_step(
    *,
    registry,
    envelope,
    step_id: str,
    policy_receipt_ref: str,
    disclosed_at_unix_ms: int,
):
    refs = controller_step_disclosure_refs(
        allowed_descriptor_refs=envelope.descriptor_refs,
        disclosure_intent=StepToolDisclosureIntent.GENERIC.value,
    )
    return registry.disclose_step_tools(
        envelope=envelope,
        step_id=step_id,
        descriptor_refs=refs,
        policy_receipt_ref=policy_receipt_ref,
        disclosed_at_unix_ms=disclosed_at_unix_ms,
    )
from core.yichen_llm_workbench.v2.tools.execution_context import (  # noqa: E402
    DetachedToolExecutionContextFactory,
)
from core.yichen_llm_workbench.web_open import (  # noqa: E402
    ManagedProcessWebSupervisor,
    WebFailureStage,
    WebFetchBudget,
    WebOpenService,
    WebPolicyError,
    WebWorkerOutcomeUnknownError,
)
from core.yichen_llm_workbench.web_readers import WebReaderRegistry  # noqa: E402
from tests.yichen_llm_workbench.v2.test_contracts import _main_identity  # noqa: E402
from tests.yichen_llm_workbench.v2.test_unified_tools import (  # noqa: E402
    _EffectVerifier,
    _effect_receipt,
)


from tests.yichen_llm_workbench.web_worker_fixtures import (  # noqa: E402
    AllowRobotsPolicy,
    BoundedReaders,
    BoundedResolver,
    CountingPageTransport,
    FixturePageTransport,
    MeasuredRobotsPolicy,
    OnePageTransport,
    SecretRedirectTransport,
)


EXECUTION_ID = "task-web-research"


class SlowResolver:
    bounded_execution = True
    resolver_ref = "test.web.slow-dns"

    def resolve(self, _hostname: str, _port: int, *, deadline: float):
        del deadline
        time.sleep(30)
        return ("93.184.216.34",)


class MutableCancellationSignal:
    def __init__(self) -> None:
        self.cancelled = False
        self.reason_code = None

    def cancel(self, reason_code: str = "test_task_cancelled") -> None:
        self.reason_code = reason_code
        self.cancelled = True

    def is_set(self) -> bool:
        return self.cancelled


def _owner() -> AgentExecutionOwner:
    return AgentExecutionOwner(
        task_execution_id=EXECUTION_ID,
        identity=_main_identity(),
    )


def _initialize(store: TaskExecutionStore) -> None:
    event = LedgerEvent.create(
        event_id="event:web-research:init",
        event_type="test.execution_initialized",
        payload={"execution_id": EXECUTION_ID},
        task_execution_id=EXECUTION_ID,
        occurred_at_unix_ms=1,
    )
    store.commit(
        EXECUTION_ID,
        (event,),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="initialize:web-research",
        new_generation=1,
        committed_at_unix_ms=1,
    )


def _backend_request(
    *,
    execution_id: str = EXECUTION_ID,
    attempt_ref: str = "attempt:web-open:1",
    arguments: dict[str, object] | None = None,
    descriptor_ref: str = WEB_OPEN_DESCRIPTOR_REF,
) -> ToolBackendRequest:
    return ToolBackendRequest.create(
        execution_id=execution_id,
        generation=1,
        step_id="step:web-research:1",
        attempt_ref=attempt_ref,
        call_ref=f"call:{attempt_ref}",
        descriptor_ref=descriptor_ref,
        descriptor_sha256="a" * 64,
        arguments=arguments
        or {"url": "https://example.test/records/42?view=public"},
        idempotency_key=f"web-open:{execution_id}",
        effect_receipt_ref=f"effect:{execution_id}",
        effect_receipt_sha256="b" * 64,
        timeout_ms=30_000,
        deadline_unix_ms=time.time_ns() // 1_000_000 + 30_000,
    )


def _backend_query(backend, request: ToolBackendRequest):
    context = DetachedToolExecutionContextFactory().create(request)
    return backend.query(request, context=context)


def _backend_execute(backend, request: ToolBackendRequest):
    context = DetachedToolExecutionContextFactory().create(request)
    return backend.execute(request, context=context)


def _backend_reconcile(backend, request: ToolBackendRequest):
    context = DetachedToolExecutionContextFactory().create(request)
    return backend.reconcile(request, context=context)


def _open_service(*, url_resolver=None, transport=None) -> WebOpenService:
    return WebOpenService(
        transport=transport or OnePageTransport(),
        resolver=url_resolver or (lambda _host, _port: ("93.184.216.34",)),
        readers=WebReaderRegistry(allow_inline_test_execution=True),
        robots_policy=AllowRobotsPolicy(),
        allow_unbounded_test_components=True,
        wall_clock_ms=lambda: 100,
    )


def _runtime_composition(
    tmp_path: Path,
    *,
    transport: object | None = None,
    search_service: WebSearchService | None = None,
    backend_fault_injector=None,
    backend_clock=None,
    robots_policy: object | None = None,
    credential_receipt_ref: str = "test.web-search-credential:1",
    credential_revision: int = 1,
    allow_direct_dispatch: bool = True,
) -> tuple[WebRuntimeComposition, WebSearchService, TaskExecutionStore]:
    store = TaskExecutionStore(tmp_path)
    _initialize(store)
    managed_search = search_service or WebSearchService(
        WebSearchSettingsConfig(),
        so360_runner=lambda *_arguments: [],
        local_no_api_min_interval_seconds=0,
    )
    open_service = WebOpenService(
        transport=transport or OnePageTransport(),
        resolver=BoundedResolver(),
        readers=BoundedReaders(),
        robots_policy=robots_policy or AllowRobotsPolicy(),
        supervisor=ManagedProcessWebSupervisor(),
        wall_clock_ms=lambda: 100,
    )
    del credential_receipt_ref
    factory = WebRuntimeTestFactory(store=store, execution_id=EXECUTION_ID)
    return (
        factory.create_composition(
            search_service=managed_search,
            open_service=open_service,
            backend_fault_injector=backend_fault_injector,
            clock=backend_clock,
            credential_revision=credential_revision,
            allow_direct_dispatch=allow_direct_dispatch,
        ),
        managed_search,
        store,
    )


def _canonical_outcome(outcome) -> CanonicalToolOutcome:
    return CanonicalToolOutcome.create(
        attempt_ref=outcome.attempt_ref,
        result_ref=outcome.result_ref,
        attempt_state=outcome.state,
        disposition=outcome.disposition,
        executed=outcome.executed,
        effect=outcome.effect,
        effect_ref=outcome.effect_ref,
        outcome_known=outcome.outcome_known,
        idempotency_key=f"web:{outcome.attempt_ref}",
        retryable=outcome.retryable,
        retry_after_unix_ms=outcome.retry_after_unix_ms,
        receipt_ref=outcome.receipt_ref,
        responsibility_receipt_ref=outcome.responsibility_receipt_ref,
        payload=outcome.model_dump(mode="json")["payload"],
        media_type=outcome.media_type,
        encoding=outcome.encoding,
        cumulative_usage=outcome.cumulative_usage,
        measurement_provenance=outcome.measurement_provenance,
        error=outcome.error,
        completed_at_unix_ms=outcome.completed_at_unix_ms,
    )


def test_initial_research_step_discloses_exact_search_open_pair_and_seals(
    tmp_path: Path,
) -> None:
    composition, search_service, _store = _runtime_composition(tmp_path)
    tool_registry = UnifiedToolRegistry(clock=lambda: 10)
    projector_registry = OutputProjectorRegistry()
    try:
        descriptors = register_web_management_components(
            tool_registry=tool_registry,
            projector_registry=projector_registry,
            runtime_composition=composition,
            checked_at_unix_ms=9,
        )
    finally:
        search_service.close()
    snapshot = tool_registry.seal_management_registry()
    projector_digest = projector_registry.seal()
    envelope = tool_registry.freeze_task_envelope(
        TaskToolEnvelopeRequest(
            created_by_controller=True,
            execution_id=EXECUTION_ID,
            generation=1,
            management_registry_sha256=snapshot.registry_sha256,
            allowed_tool_refs=tuple(item.descriptor_ref for item in descriptors),
            allowed_capability_refs=("workbench.web.research",),
            allowed_permission_refs=("network.public_http_read",),
            policy_ref="policy:web-research",
            frozen_at_unix_ms=11,
        )
    )

    disclosure = _disclose_web_research_step(
        registry=tool_registry,
        envelope=envelope,
        step_id="step:web-research:1",
        policy_receipt_ref="policy-receipt:web-research:1",
        disclosed_at_unix_ms=12,
    )

    assert disclosure.descriptor_refs == tuple(
        sorted((WEB_OPEN_DESCRIPTOR_REF, WEB_SEARCH_DESCRIPTOR_REF))
    )
    assert {item.display_name for item in disclosure.disclosed_descriptors} == {
        "读取网页",
        "联网搜索",
    }
    assert all("browser" not in item.display_name for item in descriptors)
    assert len(snapshot.registry_sha256) == 64
    assert len(envelope.envelope_sha256) == 64
    assert len(disclosure.disclosure_sha256) == 64
    assert len(projector_digest) == 64
    with pytest.raises(Exception, match="sealed"):
        register_web_management_components(
            tool_registry=tool_registry,
            projector_registry=projector_registry,
        )


def test_registry_cannot_freeze_or_disclose_only_half_of_initial_research_pair(
    tmp_path: Path,
) -> None:
    composition, search_service, _store = _runtime_composition(tmp_path)
    registry = UnifiedToolRegistry(clock=lambda: 10)
    projector_registry = OutputProjectorRegistry()
    try:
        descriptors = register_web_management_components(
            tool_registry=registry,
            projector_registry=projector_registry,
            runtime_composition=composition,
            checked_at_unix_ms=9,
        )
    finally:
        search_service.close()
    snapshot = registry.seal_management_registry()
    common = {
        "created_by_controller": True,
        "execution_id": EXECUTION_ID,
        "generation": 1,
        "management_registry_sha256": snapshot.registry_sha256,
        "allowed_capability_refs": ("workbench.web.research",),
        "allowed_permission_refs": ("network.public_http_read",),
        "policy_ref": "policy:web-research",
        "frozen_at_unix_ms": 11,
    }
    with pytest.raises(Exception, match="atomic research pair"):
        registry.freeze_task_envelope(
            TaskToolEnvelopeRequest(
                **common,
                allowed_tool_refs=(WEB_SEARCH_DESCRIPTOR_REF,),
            )
        )
    envelope = registry.freeze_task_envelope(
        TaskToolEnvelopeRequest(
            **common,
            allowed_tool_refs=tuple(item.descriptor_ref for item in descriptors),
        )
    )

    with pytest.raises(Exception, match="atomic research pair"):
        registry.disclose_step_tools(
            envelope=envelope,
            step_id="step:web-research:1",
            descriptor_refs=(WEB_SEARCH_DESCRIPTOR_REF,),
            policy_receipt_ref="policy-receipt:web-research:1",
        )


def test_web_descriptors_are_dormant_without_composition_and_reject_ready_bool(
    tmp_path: Path,
) -> None:
    descriptors = create_web_tool_descriptors(checked_at_unix_ms=9)

    assert {item.health.state.value for item in descriptors} == {"dormant"}
    with pytest.raises(TypeError, match="runtime_ready"):
        create_web_tool_descriptors(runtime_ready=True)  # type: ignore[call-arg]

    composition, search_service, _store = _runtime_composition(tmp_path)
    search_service.close()
    with pytest.raises(Exception, match="no longer ready"):
        create_web_tool_descriptors(runtime_composition=composition)

    assert (
        WebOpenService(
            transport=OnePageTransport(),
            resolver=BoundedResolver(),
            readers=BoundedReaders(),
            robots_policy=AllowRobotsPolicy(),
            allow_unbounded_test_components=True,
        ).production_ready
        is False
    )


def test_web_backend_query_execute_reconcile_recovers_exact_read_only_outcome() -> None:
    repository = InMemoryWebToolAttemptRepository()
    service = _open_service()
    backend = WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=repository,
        open_service=service,
        clock=lambda: 101,
    )
    request = _backend_request()

    assert _backend_query(backend, request) is None
    outcome = _backend_execute(backend, request)
    recovered_backend = WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=repository,
        open_service=service,
        clock=lambda: 102,
    )

    assert _backend_query(recovered_backend, request) == outcome
    assert _backend_reconcile(recovered_backend, request) == outcome
    stored = repository.read(
        request.execution_id,
        request.descriptor_ref,
        request.attempt_ref,
    )
    assert stored is not None
    assert stored.request_sha256 == request.request_sha256
    assert stored.outcome == outcome
    assert outcome.payload["disposition"] == "succeeded"
    assert outcome.payload["direct_read_baseline"] is True
    assert outcome.payload["direct_read_limitation"] is None


def test_web_cancel_before_first_physical_subcall_is_receipt_bound_not_executed() -> None:
    repository = InMemoryWebToolAttemptRepository()
    backend = WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=repository,
        open_service=_open_service(),
        clock=lambda: 101,
    )
    request = _backend_request(
        attempt_ref="attempt:web-open:cancel-before-subcall"
    )
    cancellation = MutableCancellationSignal()
    cancellation.cancel()
    context = replace(
        DetachedToolExecutionContextFactory().create(request),
        cancellation=cancellation,
    )

    outcome = backend.execute(request, context=context)

    assert outcome.state is ToolAttemptState.CANCELLED
    assert outcome.executed is False
    assert outcome.disposition.value == "not_executed"
    assert outcome.receipt_ref is None
    assert outcome.payload["failure_code"].endswith("tool_execution_cancelled")
    record = repository.read(
        request.execution_id,
        request.descriptor_ref,
        request.attempt_ref,
    )
    assert record is not None
    assert record.phase.value == "committed"
    assert record.physical_subcalls == ()


def test_search_cancel_waits_for_tracked_future_and_closes_measurement(
    tmp_path: Path,
) -> None:
    entered = threading.Event()
    release = threading.Event()

    def blocking_so360(*_arguments):
        entered.set()
        assert release.wait(timeout=5)
        return []

    search_service = WebSearchService(
        WebSearchSettingsConfig(),
        so360_runner=blocking_so360,
        local_no_api_min_interval_seconds=0,
    )
    composition, _managed_search, _store = _runtime_composition(
        tmp_path,
        search_service=search_service,
    )
    request = _backend_request(
        descriptor_ref=WEB_SEARCH_DESCRIPTOR_REF,
        attempt_ref="attempt:web-search:cancel-joins-future",
        arguments={
            "query": "primary record",
            "intent": {
                "purpose": "Locate the primary record",
                "unknowns": ["Where is the record?"],
            },
            "query_cluster": ["primary record"],
        },
    )
    cancellation = MutableCancellationSignal()
    context = replace(
        DetachedToolExecutionContextFactory().create(request),
        cancellation=cancellation,
    )
    try:
        with concurrent.futures.ThreadPoolExecutor(max_workers=1) as executor:
            executing = executor.submit(
                composition.search_backend.execute,
                request,
                context=context,
            )
            assert entered.wait(timeout=5)
            cancellation.cancel()
            assert executing.done() is False
            release.set()
            outcome = executing.result(timeout=5)
    finally:
        release.set()
        search_service.close()

    assert outcome.state is ToolAttemptState.CANCELLED
    assert outcome.executed is True
    record = composition.repository.read(
        request.execution_id,
        request.descriptor_ref,
        request.attempt_ref,
    )
    assert record is not None
    assert record.phase.value == "committed"
    assert len(record.physical_subcalls) == 1
    assert record.physical_subcalls[0].state.value == "completed"
    assert record.physical_subcalls[0].success is False


def test_open_supervisor_cancel_terminates_and_reaps_worker() -> None:
    supervisor = ManagedProcessWebSupervisor()
    request = _backend_request(
        attempt_ref="attempt:web-open:cancel-supervised-child"
    )
    cancellation = MutableCancellationSignal()
    context = replace(
        DetachedToolExecutionContextFactory().create(request),
        cancellation=cancellation,
    )
    control = context.execution_control()
    with concurrent.futures.ThreadPoolExecutor(max_workers=1) as executor:
        executing = executor.submit(
            supervisor.call,
            operation="resolve",
            component=SlowResolver(),
            arguments=("example.test", 443),
            keywords={"deadline": time.monotonic() + 10},
            deadline=time.monotonic() + 10,
            timeout_stage=WebFailureStage.DNS_POLICY,
            execution_control=control,
        )
        wait_deadline = time.monotonic() + 5
        while supervisor.active_worker_count == 0 and time.monotonic() < wait_deadline:
            time.sleep(0.01)
        assert supervisor.active_worker_count == 1
        cancellation.cancel()
        with pytest.raises(WebPolicyError) as captured:
            executing.result(timeout=5)
    assert captured.value.code == "llm.web_open.cancelled"
    assert supervisor.active_worker_count == 0


def test_open_reap_unknown_keeps_active_receipt_until_recovery_reaps(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    backend_now = [100]
    composition, search_service, _store = _runtime_composition(
        tmp_path,
        backend_clock=lambda: backend_now[0],
    )
    service = composition.open_backend._open_service
    assert service is not None
    supervisor = service._supervisor
    assert type(supervisor) is ManagedProcessWebSupervisor
    original_reap = web_open_module._reap_web_worker
    reap_calls = 0

    def lose_first_reap_proof(process, grace_seconds):
        nonlocal reap_calls
        reap_calls += 1
        if reap_calls == 1:
            raise WebWorkerOutcomeUnknownError()
        return original_reap(process, grace_seconds)

    monkeypatch.setattr(
        web_open_module,
        "_reap_web_worker",
        lose_first_reap_proof,
    )
    request = _backend_request(
        attempt_ref="attempt:web-open:reap-unknown",
    )
    try:
        with pytest.raises(WebWorkerOutcomeUnknownError):
            _backend_execute(composition.open_backend, request)
        claimed = composition.repository.read(
            request.execution_id,
            request.descriptor_ref,
            request.attempt_ref,
        )
        assert claimed is not None
        assert claimed.phase.value == "claimed"
        assert [item.state.value for item in claimed.physical_subcalls] == [
            "active"
        ]
        assert supervisor.active_worker_count == 1

        backend_now[0] = 40_100
        assert _backend_reconcile(composition.open_backend, request) is None
        recovered = composition.repository.read(
            request.execution_id,
            request.descriptor_ref,
            request.attempt_ref,
        )
        assert recovered is not None
        assert recovered.phase.value == "outcome_unknown"
        assert [item.state.value for item in recovered.physical_subcalls] == [
            "outcome_unknown"
        ]
        assert supervisor.active_worker_count == 0
    finally:
        search_service.close()


def test_web_worker_reap_that_remains_alive_is_unknown_and_not_closed() -> None:
    class _UnreapableProcess:
        def __init__(self) -> None:
            self.close_calls = 0

        def join(self, _timeout: float) -> None:
            return None

        def is_alive(self) -> bool:
            return True

        def terminate(self) -> None:
            return None

        def kill(self) -> None:
            return None

        def close(self) -> None:
            self.close_calls += 1

    process = _UnreapableProcess()
    with pytest.raises(WebWorkerOutcomeUnknownError):
        web_open_module._reap_web_worker(process, 0.05)
    assert process.close_calls == 0


def test_open_service_owner_cannot_release_with_supervisor_worker(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    composition, search_service, _store = _runtime_composition(tmp_path)
    service = composition.open_backend._open_service
    assert service is not None
    supervisor = service._supervisor
    assert type(supervisor) is ManagedProcessWebSupervisor

    class _Authority:
        pass

    authority = _Authority()
    monkeypatch.setattr(
        web_tools_module,
        "_web_runtime_authority_can_claim_service",
        lambda *_args, **_kwargs: True,
    )
    web_open_module._claim_v2_web_open_service(service, authority)
    try:
        with supervisor._lock:
            supervisor._active_processes[17] = object()
            supervisor._unreaped_tokens.add(17)
        assert (
            web_open_module._v2_web_open_service_owner_is_releasable(
                service,
                authority,
            )
            is False
        )
        with pytest.raises(RuntimeError, match="owner_release_invalid"):
            web_open_module._release_v2_web_open_service(service, authority)
        with supervisor._lock:
            supervisor._active_processes.clear()
            supervisor._unreaped_tokens.clear()
        web_open_module._release_v2_web_open_service(service, authority)
    finally:
        search_service.close()


def test_open_managed_path_receipts_cover_dns_robots_and_page_get(
    tmp_path: Path,
) -> None:
    composition, search_service, _store = _runtime_composition(
        tmp_path,
        robots_policy=MeasuredRobotsPolicy(),
    )
    request = _backend_request(
        attempt_ref="attempt:web-open:managed-physical-receipts"
    )
    try:
        outcome = _backend_execute(composition.open_backend, request)
    finally:
        search_service.close()

    assert outcome.state is ToolAttemptState.SUCCEEDED
    record = composition.repository.read(
        request.execution_id,
        request.descriptor_ref,
        request.attempt_ref,
    )
    assert record is not None
    assert [item.kind.value for item in record.physical_subcalls] == [
        "dns_resolution",
        "robots_policy",
        "page_get",
    ]
    assert all(item.state.value == "completed" for item in record.physical_subcalls)
    robots_receipt = record.physical_subcalls[1]
    assert robots_receipt.transfer_payload_bytes == 17
    assert robots_receipt.decompressed_bytes == 19
    assert outcome.cumulative_usage.tool_cost_units.value == 3
    assert outcome.cumulative_usage.site_rate_units.value == 3
    assert outcome.cumulative_usage.page_reads.value == 1
    assert record.cumulative_measurement is not None
    page_bytes = len(
        b"<html><title>Primary record</title><body>verified public fact</body></html>"
    )
    assert record.cumulative_measurement.transfer_payload_bytes.value == (
        page_bytes + 17
    )
    assert record.cumulative_measurement.decompressed_bytes.value == (
        page_bytes + 19
    )
    assert outcome.measurement_provenance[0].method_ref == "managed-web-subcall-stream.v4"
    assert outcome.cumulative_usage.artifact_bytes.value == 0
    logical_record = outcome.model_dump(
        mode="json",
        exclude={
            "cumulative_usage", "measurement_provenance", "outcome_sha256",
            "result_ref", "receipt_ref", "measurement_responsibility_receipt_ref",
        },
    )
    assert outcome.cumulative_usage.database_write_bytes.value == len(
        canonical_json_bytes(logical_record)
    )

    payload_bytes = len(
        json.dumps(
            record.outcome.model_dump(mode="json")["payload"],
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
            allow_nan=False,
        ).encode("utf-8")
    )
    legacy_measurement = web_tools_module._build_web_cumulative_measurement(
        record,
        artifact_bytes=payload_bytes,
        measured_at_unix_ms=(
            record.cumulative_measurement.measured_at_unix_ms
        ),
        measurement_method_ref="managed-web-subcall-stream.v2",
    )
    assert legacy_measurement.transfer_payload_bytes.value == page_bytes
    assert legacy_measurement.decompressed_bytes.value == page_bytes


@pytest.mark.parametrize(
    "method_ref",
    ("managed-web-subcall-stream.v2", "managed-web-subcall-stream.v3"),
)
def test_web_historical_measurement_replays_without_reinterpretation(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    method_ref: str,
) -> None:
    composition, search_service, store = _runtime_composition(tmp_path)
    request = _backend_request(attempt_ref=f"attempt:web-open:legacy-{method_ref[-2:]}")
    backend = composition.open_backend
    current_materializer = backend._materialize_outcome

    def legacy_materializer(*args, **kwargs):
        return current_materializer(*args, **kwargs, measurement_method_ref=method_ref)

    try:
        with monkeypatch.context() as patch:
            patch.setattr(backend, "_materialize_outcome", legacy_materializer)
            original = _backend_execute(backend, request)
        transactions = store.read_transactions(EXECUTION_ID)
        payload_bytes = len(canonical_json_bytes(original.model_dump(mode="json")["payload"]))
        assert original.measurement_provenance[0].method_ref == method_ref
        assert original.cumulative_usage.artifact_bytes.value == payload_bytes
        assert original.cumulative_usage.database_write_bytes.value == 0
        assert _backend_query(backend, request) == original
        assert _backend_reconcile(backend, request) == original
        assert store.read_transactions(EXECUTION_ID) == transactions
    finally:
        search_service.close()


def test_web_v4_rejects_self_consistent_wrong_logical_record_size(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    repository = InMemoryWebToolAttemptRepository()
    backend = WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=repository,
        open_service=_open_service(),
        clock=lambda: 101,
    )
    request = _backend_request(attempt_ref="attempt:web-open:wrong-logical-record-size")
    exact_size = web_tools_module._web_logical_outcome_bytes
    # Persist internally consistent digests for an incorrect measurement, then
    # restore the independent reader so rejection cannot rely on a bad hash.
    with monkeypatch.context() as patch:
        patch.setattr(web_tools_module, "_web_logical_outcome_bytes", lambda value: exact_size(value) + 1)
        outcome = _backend_execute(backend, request)
    record = repository.read(request.execution_id, request.descriptor_ref, request.attempt_ref)
    assert record is not None and record.outcome == outcome
    assert outcome.cumulative_usage.database_write_bytes.value == (
        exact_size(outcome.model_dump(mode="json")) + 1
    )
    with pytest.raises(WebToolAttemptConflictError, match="canonical verification"):
        _backend_query(backend, request)


@pytest.mark.parametrize(
    "unsettled_state",
    (
        web_tools_module.WebPhysicalSubcallState.ACTIVE,
        web_tools_module.WebPhysicalSubcallState.OUTCOME_UNKNOWN,
    ),
)
def test_committed_web_attempt_rejects_unsettled_physical_subcall(
    unsettled_state,
) -> None:
    repository = InMemoryWebToolAttemptRepository()
    backend = WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=repository,
        open_service=_open_service(),
        clock=lambda: 101,
    )
    request = _backend_request(
        attempt_ref=f"attempt:web-open:committed-{unsettled_state.value}"
    )
    _backend_execute(backend, request)
    committed = repository.read(
        request.execution_id,
        request.descriptor_ref,
        request.attempt_ref,
    )
    assert committed is not None
    completed = committed.physical_subcalls[0]
    unsettled = web_tools_module.WebPhysicalSubcallReceipt.create(
        **completed.model_dump(
            mode="python",
            exclude={
                "schema_version",
                "state",
                "completed_at_unix_ms",
                "wall_time_ms",
                "active_time_ms",
                "transfer_payload_bytes",
                "decompressed_bytes",
                "success",
                "error_code",
                "receipt_sha256",
            },
        ),
        state=unsettled_state,
        completed_at_unix_ms=None,
        wall_time_ms=None,
        active_time_ms=None,
        transfer_payload_bytes=None,
        decompressed_bytes=None,
        success=None,
        error_code=None,
    )
    existing_measurement = committed.cumulative_measurement
    assert existing_measurement is not None
    subcall_pairs = [(unsettled.subcall_ref, unsettled.receipt_sha256)]
    measurement = web_tools_module.WebCumulativeMeasurementReceipt.create(
        **existing_measurement.model_dump(
            mode="python",
            exclude={
                "schema_version",
                "physical_subcall_refs",
                "physical_subcall_receipt_sha256s",
                "physical_subcall_set_sha256",
                "receipt_sha256",
            },
        ),
        physical_subcall_refs=(unsettled.subcall_ref,),
        physical_subcall_receipt_sha256s=(unsettled.receipt_sha256,),
        physical_subcall_set_sha256=web_tools_module.canonical_tool_sha256(
            subcall_pairs
        ),
    )
    existing_receipt = committed.backend_execution_receipt
    assert existing_receipt is not None
    execution_receipt = web_tools_module.WebBackendExecutionReceipt.create(
        **existing_receipt.model_dump(
            mode="python",
            exclude={
                "schema_version",
                "measurement_receipt_ref",
                "measurement_receipt_sha256",
                "receipt_sha256",
            },
        ),
        measurement_receipt_ref=measurement.receipt_ref,
        measurement_receipt_sha256=measurement.receipt_sha256,
    )
    with pytest.raises(
        ValidationError,
        match="committed web Attempt retains an unsettled physical subcall",
    ):
        web_tools_module.WebToolAttemptRecord.create(
            **committed.model_dump(
                mode="python",
                exclude={
                    "schema_version",
                    "physical_subcalls",
                    "cumulative_measurement",
                    "backend_execution_receipt",
                    "record_sha256",
                },
            ),
            physical_subcalls=(unsettled,),
            cumulative_measurement=measurement,
            backend_execution_receipt=execution_receipt,
        )


def test_web_backend_repository_routes_same_attempt_ref_by_task_execution() -> None:
    repository = InMemoryWebToolAttemptRepository()
    backend = WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=repository,
        open_service=_open_service(),
        clock=lambda: 101,
    )
    first = _backend_request(
        execution_id="task-web-a",
        attempt_ref="attempt:web-shared",
    )
    second = _backend_request(
        execution_id="task-web-b",
        attempt_ref="attempt:web-shared",
    )

    first_outcome = _backend_execute(backend, first)
    assert _backend_query(backend, second) is None
    second_outcome = _backend_execute(backend, second)

    assert _backend_query(backend, first) == first_outcome
    assert _backend_query(backend, second) == second_outcome
    assert first_outcome.outcome_sha256 != second_outcome.outcome_sha256


def test_repository_request_digest_conflict_fails_query_execute_and_reconcile() -> None:
    repository = InMemoryWebToolAttemptRepository()
    backend = WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=repository,
        open_service=_open_service(),
        clock=lambda: 101,
    )
    first = _backend_request()
    conflicting = _backend_request(
        arguments={"url": "https://example.test/a-different-request"},
    )
    _backend_execute(backend, first)

    for operation in (_backend_query, _backend_execute, _backend_reconcile):
        with pytest.raises(WebToolAttemptConflictError, match="request digest"):
            operation(backend, conflicting)


def test_b03_web_claim_retains_post_io_pre_commit_unknown_without_replay(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path)
    _initialize(store)
    repository_factory = WebRuntimeTestFactory(
        store=store,
        execution_id=EXECUTION_ID,
    )
    repository = repository_factory.create_repository()
    transport = CountingPageTransport()
    crashed = False

    def fault(stage: str) -> None:
        nonlocal crashed
        if stage == "after_physical_io_before_outcome_commit" and not crashed:
            crashed = True
            raise RuntimeError("simulated pre-commit response loss")

    request = _backend_request()
    backend = WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=repository,
        open_service=_open_service(transport=transport),
        clock=lambda: 101,
        fault_injector=fault,
    )
    with pytest.raises(RuntimeError, match="pre-commit response loss"):
        _backend_execute(backend, request)

    claimed = repository.read(
        request.execution_id,
        request.descriptor_ref,
        request.attempt_ref,
    )
    assert claimed is not None
    assert claimed.phase.value == "claimed"
    assert claimed.physical_attempt_count == 1
    assert _backend_query(backend, request) is None

    recovered_repository = repository_factory.create_repository()
    recovered = WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=recovered_repository,
        open_service=_open_service(transport=transport),
        clock=lambda: 102,
    )
    conflicting = _backend_request(
        arguments={"url": "https://example.test/foreign-request"}
    )
    for operation in (_backend_query, _backend_execute, _backend_reconcile):
        with pytest.raises(WebToolAttemptConflictError, match="request digest"):
            operation(recovered, conflicting)
    assert _backend_reconcile(recovered, request) is None
    assert transport.calls == 1
    recovered_after_expiry = WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=recovered_repository,
        open_service=_open_service(transport=transport),
        clock=lambda: 40_102,
    )
    assert _backend_reconcile(recovered_after_expiry, request) is None
    assert transport.calls == 1
    transitions = [
        event.payload["transition_kind"]
        for transaction in store.read_transactions(EXECUTION_ID)
        for event in transaction.events
        if event.event_type == "b12.web_attempt.snapshot"
    ]
    assert transitions == [
        "initial_claimed",
        "subcall_started",
        "subcall_completed",
        "subcall_started",
        "subcall_completed",
        "claim_recovered",
    ]
    unknown = recovered_repository.read(
        request.execution_id,
        request.descriptor_ref,
        request.attempt_ref,
    )
    assert unknown is not None
    assert unknown.phase.value == "outcome_unknown"
    assert len(unknown.physical_subcalls) == 2
    assert all(
        item.state.value == "completed" for item in unknown.physical_subcalls
    )


def test_b03_web_claim_response_loss_after_commit_is_queryable_without_replay(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path)
    _initialize(store)
    repository_factory = WebRuntimeTestFactory(
        store=store,
        execution_id=EXECUTION_ID,
    )
    repository = repository_factory.create_repository()
    transport = CountingPageTransport()
    lost = False

    def fault(stage: str) -> None:
        nonlocal lost
        if stage == "after_outcome_commit_before_return" and not lost:
            lost = True
            raise RuntimeError("simulated committed response loss")

    request = _backend_request()
    backend = WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=repository,
        open_service=_open_service(transport=transport),
        clock=lambda: 101,
        fault_injector=fault,
    )
    with pytest.raises(RuntimeError, match="committed response loss"):
        _backend_execute(backend, request)

    recovered = WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=repository_factory.create_repository(),
        open_service=_open_service(transport=transport),
        clock=lambda: 102,
    )
    outcome = _backend_query(recovered, request)

    assert outcome is not None
    assert _backend_reconcile(recovered, request) == outcome
    assert transport.calls == 1
    assert outcome.cumulative_usage.page_reads.value == 1


def test_b03_web_domain_verifier_reopens_with_same_canonical_root(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path)
    _initialize(store)
    first_factory = WebRuntimeTestFactory(store=store, execution_id=EXECUTION_ID)
    request = _backend_request(attempt_ref="attempt:web-open:domain-restart")
    first_backend = WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=first_factory.create_repository(),
        open_service=_open_service(),
        clock=lambda: 501,
    )
    expected = _backend_execute(first_backend, request)
    attempt_facts = [
        event.payload
        for transaction in store.read_transactions(EXECUTION_ID)
        for event in transaction.events
        if event.event_type == "b12.web_attempt.snapshot"
    ]
    assert attempt_facts[0]["schema_version"] == "2.0"
    assert [item["schema_version"] for item in attempt_facts[1:]] == [
        "3.0",
        "3.0",
        "3.0",
        "3.0",
        "3.0",
    ]
    assert [
        (
            item["transition_kind"],
            None
            if item["record"]["subcall"] is None
            else (
                item["record"]["subcall"]["kind"],
                item["record"]["subcall"]["state"],
            ),
        )
        for item in attempt_facts[1:]
    ] == [
        ("subcall_started", ("robots_policy", "active")),
        ("subcall_completed", ("robots_policy", "completed")),
        ("subcall_started", ("page_get", "active")),
        ("subcall_completed", ("page_get", "completed")),
        ("outcome_committed", None),
    ]
    assert all(
        "physical_subcalls" not in item["record"]
        for item in attempt_facts[1:]
    )

    reopened_store = TaskExecutionStore(tmp_path)
    reopened_repository = WebRuntimeTestFactory(
        store=reopened_store,
        execution_id=EXECUTION_ID,
    ).create_repository()

    assert (
        reopened_repository.read(
            request.execution_id,
            request.descriptor_ref,
            request.attempt_ref,
        ).outcome
        == expected
    )


@pytest.mark.parametrize(
    ("mutation", "message"),
    [
        ("phase", "payload does not match"),
        ("attempt_identity", "belongs to another execution"),
    ],
)
def test_b03_web_delta_rejects_phase_or_attempt_identity_mix(
    tmp_path: Path,
    mutation: str,
    message: str,
) -> None:
    store = TaskExecutionStore(tmp_path)
    _initialize(store)
    factory = WebRuntimeTestFactory(store=store, execution_id=EXECUTION_ID)
    request = _backend_request(attempt_ref="attempt:web-open:delta-negative")
    backend = WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=factory.create_repository(),
        open_service=_open_service(),
        clock=lambda: 601,
    )
    _backend_execute(backend, request)
    started = next(
        event.payload
        for transaction in store.read_transactions(EXECUTION_ID)
        for event in transaction.events
        if event.event_type == "b12.web_attempt.snapshot"
        and event.payload["transition_kind"] == "subcall_started"
    )
    forged = json.loads(canonical_json_bytes(started))
    if mutation == "phase":
        forged["record"]["phase"] = "committed"
    else:
        forged["record"]["attempt_ref"] = "attempt:web-open:foreign"
    unsigned = {
        key: value
        for key, value in forged.items()
        if key not in {"writer_mac_sha256", "fact_sha256"}
    }
    writer_mac = factory._domain_authority.sign(unsigned)  # type: ignore[attr-defined]
    fact_values = {**unsigned, "writer_mac_sha256": writer_mac}
    forged = {
        **fact_values,
        "fact_sha256": web_tools_module.canonical_tool_sha256(fact_values),
    }

    with pytest.raises(ValidationError, match=message):
        web_tools_module._B12WebToolAttemptDeltaFact.model_validate_json(
            canonical_json_bytes(forged)
        )


def test_b03_web_4096_subcall_terminal_delta_fits_one_transaction(
    tmp_path: Path,
) -> None:
    source = InMemoryWebToolAttemptRepository()
    decision = source.claim_initial(
        EXECUTION_ID,
        WEB_OPEN_DESCRIPTOR_REF,
        "attempt:web-open:max-subcalls",
        "b" * 64,
        100,
        owner_epoch="owner:max-subcalls",
        lease_duration_ms=35_000,
    )
    claimed = decision.record
    assert claimed.active_claim is not None

    def max_length_ref(ordinal: int) -> str:
        prefix = f"subcall-{ordinal:04d}:"
        return prefix + "x" * (192 - len(prefix))

    receipts = tuple(
        web_tools_module.WebPhysicalSubcallReceipt.create(
            ordinal=ordinal,
            subcall_ref=max_length_ref(ordinal),
            kind=web_tools_module.WebPhysicalSubcallKind.PAGE_GET,
            state=web_tools_module.WebPhysicalSubcallState.COMPLETED,
            claim_generation=claimed.claim_generation,
            claim_ref=claimed.active_claim.claim_ref,
            owner_epoch=claimed.active_claim.owner_epoch,
            target_identity_ref="t" * 192,
            started_at_unix_ms=100 + ordinal,
            completed_at_unix_ms=101 + ordinal,
            wall_time_ms=1,
            active_time_ms=1,
            transfer_payload_bytes=1,
            decompressed_bytes=1,
            success=True,
            error_code=None,
        )
        for ordinal in range(1, 4097)
    )
    current = web_tools_module.WebToolAttemptRecord.create(
        **claimed.model_dump(
            mode="python",
            round_trip=True,
            exclude={
                "schema_version",
                "physical_subcalls",
                "record_revision",
                "updated_at_unix_ms",
                "record_sha256",
            },
        ),
        physical_subcalls=receipts,
        record_revision=8_193,
        updated_at_unix_ms=4_300,
    )
    measurement = web_tools_module._build_web_cumulative_measurement(
        current,
        artifact_bytes=0,
        measured_at_unix_ms=4_301,
    )
    request = _backend_request(attempt_ref=current.attempt_ref)
    provenance = web_tools_module._measurement_provenance(
        request=request,
        receipt_ref=measurement.receipt_ref,
        receipt_sha256=measurement.receipt_sha256,
        measured_at=4_301,
        method_ref="managed-web-subcall-stream.v3",
    )
    outcome = web_tools_module.ToolBackendOutcome.create(
        attempt_ref=current.attempt_ref,
        result_ref="result:max-subcalls",
        state=ToolAttemptState.SUCCEEDED,
        disposition=web_tools_module.ToolExecutionDisposition.EXECUTED_NO_EFFECT,
        executed=True,
        effect=False,
        effect_ref=None,
        outcome_known=True,
        retryable=False,
        retry_after_unix_ms=None,
        receipt_ref=measurement.receipt_ref,
        responsibility_receipt_ref=None,
        measurement_responsibility_receipt_ref=None,
        payload={"ok": True},
        media_type="application/json",
        encoding=web_tools_module.ArtifactEncoding.CANONICAL_JSON,
        cumulative_usage=measurement.cumulative_usage,
        measurement_provenance=(provenance,),
        error=None,
        completed_at_unix_ms=4_301,
    )
    execution_receipt = web_tools_module.WebBackendExecutionReceipt.create(
        attempt_ref=current.attempt_ref,
        descriptor_ref=current.descriptor_ref,
        claim_generation=current.claim_generation,
        claim_ref=claimed.active_claim.claim_ref,
        owner_epoch=claimed.active_claim.owner_epoch,
        measurement_receipt_ref=measurement.receipt_ref,
        measurement_receipt_sha256=measurement.receipt_sha256,
        outcome_sha256=outcome.outcome_sha256,
        completed_at_unix_ms=4_301,
        receipt_ref="receipt:max-subcalls",
    )
    replacement = web_tools_module._record_copy(
        current,
        exclude={
            "phase",
            "active_claim",
            "cumulative_measurement",
            "backend_execution_receipt",
            "outcome",
            "record_revision",
            "updated_at_unix_ms",
        },
        phase=web_tools_module.WebToolAttemptPhase.COMMITTED,
        active_claim=None,
        cumulative_measurement=measurement,
        backend_execution_receipt=execution_receipt,
        outcome=outcome,
        record_revision=current.record_revision + 1,
        updated_at_unix_ms=4_301,
    )

    store = TaskExecutionStore(tmp_path)
    _initialize(store)
    factory = WebRuntimeTestFactory(store=store, execution_id=EXECUTION_ID)
    fact = web_tools_module._B12WebToolAttemptDeltaFact.create_signed(
        authority=factory._domain_authority,  # type: ignore[attr-defined]
        transition_kind=WebAttemptTransitionKind.OUTCOME_COMMITTED,
        current=current,
        replacement=replacement,
    )
    event = LedgerEvent.create(
        event_id="event:web-max-subcalls-terminal",
        event_type="b12.web_attempt.snapshot",
        payload=fact.model_dump(mode="json"),
        task_execution_id=EXECUTION_ID,
        occurred_at_unix_ms=4_301,
    )
    transaction = LedgerTransaction.create(
        ledger_id=EXECUTION_ID,
        ledger_kind="task",
        sequence=2,
        previous_transaction_sha256="a" * 64,
        generation=1,
        idempotency_key="web-max-subcalls-terminal",
        idempotency_payload_sha256=canonical_sha256(
            [event.model_dump(mode="json")]
        ),
        events=(event,),
        committed_at_unix_ms=4_301,
    )

    assert "physical_subcalls" not in fact.model_dump(mode="json")["record"]
    assert len(transaction.encoded()) < DEFAULT_MAX_TRANSACTION_BYTES


def test_b03_search_post_io_crash_retains_one_physical_query_liability(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path)
    _initialize(store)
    repository_factory = WebRuntimeTestFactory(
        store=store,
        execution_id=EXECUTION_ID,
    )
    repository = repository_factory.create_repository()

    class CountingSearchService:
        def __init__(self) -> None:
            self.calls = 0

        def search(
            self,
            request,
            *,
            execution_control,
            measurement_recorder=None,
        ):
            execution_control.raise_if_cancelled()
            subcall_ref = (
                measurement_recorder.begin_provider_call("test-provider")
                if measurement_recorder is not None
                else None
            )
            self.calls += 1
            if measurement_recorder is not None and subcall_ref is not None:
                measurement_recorder.complete_provider_call(
                    subcall_ref,
                    elapsed_ms=1,
                    success=True,
                    error_code=None,
                )
            return {
                "schema_version": "1.0",
                "backend": "local_no_api",
                "provider": "so360_html",
                "query": request.query,
                "results": [],
                "retrieved_at_unix_ms": 100,
                "truncated": False,
            }

    service = CountingSearchService()
    crashed = False

    def fault(stage: str) -> None:
        nonlocal crashed
        if stage == "after_physical_io_before_outcome_commit" and not crashed:
            crashed = True
            raise RuntimeError("simulated search response loss")

    request = _backend_request(
        descriptor_ref=WEB_SEARCH_DESCRIPTOR_REF,
        attempt_ref="attempt:web-search:retry",
        arguments={
            "query": "primary record",
            "intent": {
                "purpose": "Locate the primary record",
                "unknowns": ["Where is the record?"],
            },
            "query_cluster": ["primary record"],
        },
    )
    first = WebToolExecutionBackend(
        descriptor_ref=WEB_SEARCH_DESCRIPTOR_REF,
        repository=repository,
        search_service=service,  # type: ignore[arg-type]
        clock=lambda: 101,
        fault_injector=fault,
    )
    with pytest.raises(RuntimeError, match="search response loss"):
        _backend_execute(first, request)

    recovered = WebToolExecutionBackend(
        descriptor_ref=WEB_SEARCH_DESCRIPTOR_REF,
        repository=repository_factory.create_repository(),
        search_service=service,  # type: ignore[arg-type]
        clock=lambda: 40_102,
    )
    assert _backend_reconcile(recovered, request) is None
    assert service.calls == 1
    record = repository.read(
        request.execution_id,
        request.descriptor_ref,
        request.attempt_ref,
    )
    assert record is not None
    assert record.phase.value == "outcome_unknown"
    assert len(record.physical_subcalls) == 1


def test_b03_web_claim_concurrent_reconcile_never_replays_post_io(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path)
    _initialize(store)
    repository_factory = WebRuntimeTestFactory(
        store=store,
        execution_id=EXECUTION_ID,
    )
    repository = repository_factory.create_repository()
    transport = CountingPageTransport()

    def fault(stage: str) -> None:
        if stage == "after_physical_io_before_outcome_commit":
            raise RuntimeError("simulated crash")

    request = _backend_request()
    first = WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=repository,
        open_service=_open_service(transport=transport),
        clock=lambda: 101,
        fault_injector=fault,
    )
    with pytest.raises(RuntimeError, match="simulated crash"):
        _backend_execute(first, request)

    def reconcile_once(_index: int):
        backend = WebToolExecutionBackend(
            descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
            repository=repository,
            open_service=_open_service(transport=transport),
            clock=lambda: 40_102,
        )
        return _backend_reconcile(backend, request)

    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as executor:
        outcomes = tuple(executor.map(reconcile_once, range(2)))

    assert outcomes == (None, None)
    assert transport.calls == 1
    assert repository.read(
        request.execution_id,
        request.descriptor_ref,
        request.attempt_ref,
    ).phase.value == "outcome_unknown"  # type: ignore[union-attr]


def test_b03_fixed_clock_concurrent_initial_claim_has_one_physical_winner(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path)
    _initialize(store)
    factory = WebRuntimeTestFactory(store=store, execution_id=EXECUTION_ID)
    repository = factory.create_repository()
    entered = threading.Barrier(2)
    release = threading.Event()

    class BlockingCountingTransport(OnePageTransport):
        def __init__(self) -> None:
            self.calls = 0

        def fetch(self, target, *, limits, deadline, budget: WebFetchBudget):
            self.calls += 1
            entered.wait(timeout=5)
            assert release.wait(timeout=5)
            return super().fetch(
                target,
                limits=limits,
                deadline=deadline,
                budget=budget,
            )

    transport = BlockingCountingTransport()
    request = _backend_request(attempt_ref="attempt:web-open:fixed-clock-race")
    first = WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=repository,
        open_service=_open_service(transport=transport),
        clock=lambda: 777,
    )
    contender = WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=repository,
        open_service=_open_service(transport=transport),
        clock=lambda: 777,
    )

    with concurrent.futures.ThreadPoolExecutor(max_workers=1) as executor:
        winner = executor.submit(_backend_execute, first, request)
        entered.wait(timeout=5)
        with pytest.raises(WebToolAttemptConflictError, match="already claimed"):
            _backend_execute(contender, request)
        release.set()
        outcome = winner.result(timeout=5)

    assert transport.calls == 1
    record = repository.read(
        request.execution_id,
        request.descriptor_ref,
        request.attempt_ref,
    )
    assert record is not None
    assert record.claim_generation == 1
    assert [
        (item.ordinal, item.kind.value, item.state.value, item.success)
        for item in record.physical_subcalls
    ] == [
        (1, "robots_policy", "completed", True),
        (2, "page_get", "completed", True),
    ]
    assert record.cumulative_measurement is not None
    assert record.cumulative_measurement.cumulative_usage.tool_cost_units.value == 2
    assert record.cumulative_measurement.cumulative_usage.site_rate_units.value == 2
    assert record.cumulative_measurement.cumulative_usage.page_reads.value == 1
    assert record.outcome == outcome


def test_live_sixty_second_search_cannot_reenter_at_thirty_five_seconds(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path)
    _initialize(store)
    repository = WebRuntimeTestFactory(
        store=store,
        execution_id=EXECUTION_ID,
    ).create_repository()
    entered = threading.Event()
    release = threading.Event()
    now = [0]

    def clock() -> int:
        return now[0]

    class SixtySecondSearch:
        def __init__(self) -> None:
            self.calls = 0

        def search(
            self,
            request,
            *,
            execution_control,
            measurement_recorder=None,
        ):
            execution_control.raise_if_cancelled()
            assert measurement_recorder is not None
            subcall_ref = measurement_recorder.begin_provider_call(
                "test-sixty-second-provider"
            )
            self.calls += 1
            entered.set()
            assert release.wait(timeout=5)
            measurement_recorder.complete_provider_call(
                subcall_ref,
                elapsed_ms=60_000,
                success=True,
                error_code=None,
            )
            return {
                "schema_version": "1.0",
                "backend": "local_no_api",
                "provider": "so360_html",
                "query": request.query,
                "results": [],
                "retrieved_at_unix_ms": 60_000,
                "truncated": False,
            }

    service = SixtySecondSearch()
    request = _backend_request(
        descriptor_ref=WEB_SEARCH_DESCRIPTOR_REF,
        attempt_ref="attempt:web-search:sixty-second-live-claim",
        arguments={
            "query": "primary record",
            "intent": {
                "purpose": "Find the primary record",
                "unknowns": ["Where is the record?"],
            },
            "query_cluster": ["primary record"],
        },
    )
    first = WebToolExecutionBackend(
        descriptor_ref=WEB_SEARCH_DESCRIPTOR_REF,
        repository=repository,
        search_service=service,  # type: ignore[arg-type]
        clock=clock,
    )
    contender = WebToolExecutionBackend(
        descriptor_ref=WEB_SEARCH_DESCRIPTOR_REF,
        repository=repository,
        search_service=service,  # type: ignore[arg-type]
        clock=clock,
    )

    with concurrent.futures.ThreadPoolExecutor(max_workers=1) as executor:
        executing = executor.submit(_backend_execute, first, request)
        assert entered.wait(timeout=5)
        now[0] = 35_001
        assert _backend_reconcile(contender, request) is None
        now[0] = 40_000
        assert _backend_reconcile(contender, request) is None
        assert service.calls == 1
        now[0] = 60_000
        release.set()
        outcome = executing.result(timeout=5)

    record = repository.read(
        request.execution_id,
        request.descriptor_ref,
        request.attempt_ref,
    )
    assert record is not None
    assert record.phase.value == "committed"
    assert record.claim_generation == 1
    assert record.outcome == outcome
    assert service.calls == 1


def test_failed_360_has_one_durable_physical_subcall_without_fallback(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path)
    _initialize(store)
    repository = WebRuntimeTestFactory(
        store=store,
        execution_id=EXECUTION_ID,
    ).create_repository()

    def first_provider(*_arguments):
        raise WebSearchError("llm.web_search.upstream_unavailable")

    service = WebSearchService(
        WebSearchSettingsConfig(),
        so360_runner=first_provider,
        local_no_api_min_interval_seconds=0,
    )
    backend = WebToolExecutionBackend(
        descriptor_ref=WEB_SEARCH_DESCRIPTOR_REF,
        repository=repository,
        search_service=service,
        clock=lambda: 800,
    )
    request = _backend_request(
        descriptor_ref=WEB_SEARCH_DESCRIPTOR_REF,
        attempt_ref="attempt:web-search:only-360",
        arguments={
            "query": "primary record",
            "intent": {
                "purpose": "Find the record",
                "unknowns": ["Where is it?"],
            },
            "query_cluster": ["primary record"],
        },
    )
    try:
        outcome = _backend_execute(backend, request)
    finally:
        service.close()

    record = repository.read(
        request.execution_id,
        request.descriptor_ref,
        request.attempt_ref,
    )
    assert record is not None
    assert [item.success for item in record.physical_subcalls] == [False]
    assert outcome.cumulative_usage.search_queries.value == 1
    assert outcome.cumulative_usage.site_rate_units.value == 1
    assert outcome.cumulative_usage.tool_cost_units.value == 1
    assert record.cumulative_measurement is not None
    assert record.cumulative_measurement.physical_subcall_refs == tuple(
        item.subcall_ref for item in record.physical_subcalls
    )


@pytest.mark.parametrize("query", ["primary record", "\u754c" * 128, "\u754c" * 129])
def test_deepseek_durably_counts_exactly_one_search_provider_call(
    tmp_path: Path, query: str,
) -> None:
    store = TaskExecutionStore(tmp_path)
    _initialize(store)
    repository = WebRuntimeTestFactory(
        store=store, execution_id=EXECUTION_ID,
    ).create_repository()
    requests: list[httpx.Request] = []

    def handler(request: httpx.Request) -> httpx.Response:
        requests.append(request)
        assert request.method == "POST"
        assert request.headers["authorization"] == "Bearer fixture-key"
        assert json.loads(request.content) == {
            "query": query, "count": 8, "need_content": False,
        }
        return httpx.Response(200, json={"results": [
            {"title": "Primary record", "url": "https://evidence.example/primary"},
        ]})

    service = WebSearchService(
        WebSearchSettingsConfig(backend="deepseek_api", api_key="fixture-key"),
        http_transport=httpx.MockTransport(handler),
    )
    backend = WebToolExecutionBackend(
        descriptor_ref=WEB_SEARCH_DESCRIPTOR_REF,
        repository=repository, search_service=service, clock=lambda: 950,
    )
    request = _backend_request(
        descriptor_ref=WEB_SEARCH_DESCRIPTOR_REF,
        attempt_ref="attempt:web-search:deepseek-physical-call",
        arguments={
            "query": query,
            "intent": {"purpose": "Find the primary record", "unknowns": ["Where is it?"]},
            "query_cluster": [query],
        },
    )
    try:
        outcome = _backend_execute(backend, request)
    finally:
        service.close()
    record = repository.read(request.execution_id, request.descriptor_ref, request.attempt_ref)
    assert record is not None
    if len(query) > 128:
        assert requests == []
        assert record.physical_subcalls == ()
        assert outcome.error is not None
        assert outcome.error.code == "llm.web_search.query_too_long"
        assert outcome.cumulative_usage.search_queries.value == 0
        assert outcome.cumulative_usage.site_rate_units.value == 0
        assert outcome.cumulative_usage.tool_cost_units.value == 0
        return
    assert len(requests) == 1
    assert [item.kind.value for item in record.physical_subcalls] == ["search_provider"]
    assert record.physical_subcalls[0].target_identity_ref == "provider:deepseek_api"
    assert record.physical_subcalls[0].success is True
    assert outcome.cumulative_usage.search_queries.value == 1
    assert outcome.cumulative_usage.page_reads.value == 0
    assert outcome.cumulative_usage.site_rate_units.value == 1
    assert outcome.cumulative_usage.tool_cost_units.value == 1


def test_open_redirect_durably_accumulates_each_get_and_secret_free_targets(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path)
    _initialize(store)
    repository = WebRuntimeTestFactory(
        store=store,
        execution_id=EXECUTION_ID,
    ).create_repository()
    backend = WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=repository,
        open_service=_open_service(transport=SecretRedirectTransport()),
        clock=lambda: 900,
    )
    request = _backend_request(
        attempt_ref="attempt:web-open:redirect-measurement",
        arguments={"url": "https://first.test/start"},
    )

    outcome = _backend_execute(backend, request)
    record = repository.read(
        request.execution_id,
        request.descriptor_ref,
        request.attempt_ref,
    )

    assert record is not None
    assert [item.kind.value for item in record.physical_subcalls] == [
        "robots_policy",
        "page_get",
        "robots_policy",
        "page_get",
    ]
    assert outcome.cumulative_usage.page_reads.value == 2
    assert outcome.cumulative_usage.site_rate_units.value == 4
    assert outcome.cumulative_usage.tool_cost_units.value == 4
    assert record.cumulative_measurement is not None
    assert record.cumulative_measurement.transfer_payload_bytes.value == (
        len(b"redirect")
        + len(b"<html><body>redirected public record</body></html>")
    )
    serialized = json.dumps(
        {
            "subcalls": [
                item.model_dump(mode="json") for item in record.physical_subcalls
            ],
            "measurement": record.cumulative_measurement.model_dump(mode="json"),
            "provenance": [
                item.model_dump(mode="json")
                for item in outcome.measurement_provenance
            ],
        },
        sort_keys=True,
    )
    assert "redirect-secret" not in serialized
    assert "https://" not in serialized


def test_active_subcall_crash_retains_non_reentrant_unknown_liability(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path)
    _initialize(store)
    repository = WebRuntimeTestFactory(
        store=store,
        execution_id=EXECUTION_ID,
    ).create_repository()

    class CrashAfterDurableBegin:
        def open(
            self,
            _request,
            *,
            execution_control,
            measurement_recorder=None,
        ):
            execution_control.raise_if_cancelled()
            assert measurement_recorder is not None
            measurement_recorder.begin_page_get("web-source:opaque", 0)
            raise SystemExit("simulated process loss")

    request = _backend_request(attempt_ref="attempt:web-open:active-loss")
    first = WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=repository,
        open_service=CrashAfterDurableBegin(),  # type: ignore[arg-type]
        clock=lambda: 1_000,
    )
    with pytest.raises(SystemExit, match="process loss"):
        _backend_execute(first, request)

    live = WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=repository,
        open_service=_open_service(),
        clock=lambda: 1_001,
    )
    assert _backend_reconcile(live, request) is None
    recovered = WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=repository,
        open_service=_open_service(),
        clock=lambda: 41_001,
    )
    assert _backend_reconcile(recovered, request) is None

    record = repository.read(
        request.execution_id,
        request.descriptor_ref,
        request.attempt_ref,
    )
    assert record is not None
    assert record.phase.value == "outcome_unknown"
    assert record.claim_generation == 1
    assert record.cumulative_measurement is None
    assert len(record.physical_subcalls) == 1
    assert record.physical_subcalls[0].state.value == "outcome_unknown"


def test_global_attempt_identity_rejects_cross_search_open_reuse_before_io(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path)
    _initialize(store)
    repository = WebRuntimeTestFactory(
        store=store,
        execution_id=EXECUTION_ID,
    ).create_repository()
    open_backend = WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=repository,
        open_service=_open_service(),
        clock=lambda: 1_100,
    )
    attempt_ref = "attempt:web:global-identity"
    _backend_execute(open_backend, _backend_request(attempt_ref=attempt_ref))

    class CountingSearch:
        calls = 0

        def search(
            self,
            _request,
            *,
            execution_control,
            measurement_recorder=None,
        ):
            execution_control.raise_if_cancelled()
            del measurement_recorder
            self.calls += 1
            raise AssertionError("cross-tool conflict must precede provider I/O")

    service = CountingSearch()
    search_backend = WebToolExecutionBackend(
        descriptor_ref=WEB_SEARCH_DESCRIPTOR_REF,
        repository=repository,
        search_service=service,  # type: ignore[arg-type]
        clock=lambda: 1_100,
    )
    search_request = _backend_request(
        descriptor_ref=WEB_SEARCH_DESCRIPTOR_REF,
        attempt_ref=attempt_ref,
        arguments={
            "query": "primary record",
            "intent": {
                "purpose": "Find the record",
                "unknowns": ["Where is it?"],
            },
            "query_cluster": ["primary record"],
        },
    )
    for operation in (_backend_query, _backend_execute, _backend_reconcile):
        with pytest.raises(WebToolAttemptConflictError, match="descriptor"):
            operation(search_backend, search_request)
    assert service.calls == 0


def test_b03_domain_verifier_rejects_signed_revision_one_committed_forgery(
    tmp_path: Path,
) -> None:
    source_repository = InMemoryWebToolAttemptRepository()
    request = _backend_request(attempt_ref="attempt:web-open:forged-first")
    source_backend = WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=source_repository,
        open_service=_open_service(),
        clock=lambda: 1_200,
    )
    _backend_execute(source_backend, request)
    committed = source_repository.read(
        request.execution_id,
        request.descriptor_ref,
        request.attempt_ref,
    )
    assert committed is not None
    forged_first = type(committed).create(
        **committed.model_dump(
            mode="python",
            round_trip=True,
            exclude={"schema_version", "record_revision", "record_sha256"},
        ),
        record_revision=1,
    )

    store = TaskExecutionStore(tmp_path)
    _initialize(store)
    factory = WebRuntimeTestFactory(store=store, execution_id=EXECUTION_ID)
    authority = factory._domain_authority  # type: ignore[attr-defined]
    assert authority.domain == "test"
    assert not (WebRuntimeTestFactory.__init__.__kwdefaults__ or {}).get("_issue")
    payload = factory.signed_snapshot_payload(
        record=forged_first,
        transition_kind=WebAttemptTransitionKind.OUTCOME_COMMITTED,
        expected_record_sha256=None,
    )
    store.commit(
        EXECUTION_ID,
        (
            LedgerEvent.create(
                event_id="event:web-forged-first",
                event_type="b12.web_attempt.snapshot",
                payload=payload,
                task_execution_id=EXECUTION_ID,
                occurred_at_unix_ms=1_201,
            ),
        ),
        expected_sequence=1,
        expected_generation=1,
        idempotency_key="forge:web-first-committed",
        committed_at_unix_ms=1_201,
    )
    repository = factory.create_repository()

    with pytest.raises(WebToolAttemptConflictError, match="first fact"):
        repository.read(
            request.execution_id,
            request.descriptor_ref,
            request.attempt_ref,
        )


def test_b03_writer_capability_is_random_private_and_initial_shape_is_exact(
    tmp_path: Path,
) -> None:
    assert not hasattr(web_tools_module, "_issue_web_attempt_domain_authority")
    assert not hasattr(web_tools_module, "_build_web_attempt_authority_broker")
    with pytest.raises(PermissionError, match="issuer"):
        web_tools_module._WebAttemptDomainAuthority(
            execution_id=EXECUTION_ID,
            domain="production",
            root_binding_sha256="a" * 64,
            _secret=b"x" * 32,
            _issuer=object(),
        )

    source = InMemoryWebToolAttemptRepository()
    decision = source.claim_initial(
        EXECUTION_ID,
        WEB_OPEN_DESCRIPTOR_REF,
        "attempt:web-open:forged-initial-shape",
        "b" * 64,
        1_220,
        owner_epoch="owner:forged-initial",
        lease_duration_ms=35_000,
    )
    active, _subcall_ref = source.begin_subcall(
        record=decision.record,
        claim_ref=decision.record.active_claim.claim_ref,  # type: ignore[union-attr]
        kind=web_tools_module.WebPhysicalSubcallKind.PAGE_GET,
        target_identity_ref="target:forged-initial",
        started_at_unix_ms=1_221,
    )
    forged_initial = type(active).create(
        **active.model_dump(
            mode="python",
            round_trip=True,
            exclude={"schema_version", "record_revision", "record_sha256"},
        ),
        record_revision=1,
    )

    store = TaskExecutionStore(tmp_path)
    _initialize(store)
    factory = WebRuntimeTestFactory(store=store, execution_id=EXECUTION_ID)
    payload = factory.signed_snapshot_payload(
        record=forged_initial,
        transition_kind=WebAttemptTransitionKind.INITIAL_CLAIMED,
        expected_record_sha256=None,
    )
    store.commit(
        EXECUTION_ID,
        (
            LedgerEvent.create(
                event_id="event:web-forged-initial-shape",
                event_type="b12.web_attempt.snapshot",
                payload=payload,
                task_execution_id=EXECUTION_ID,
                occurred_at_unix_ms=1_221,
            ),
        ),
        expected_sequence=1,
        expected_generation=1,
        idempotency_key="forge:web-initial-shape",
        committed_at_unix_ms=1_221,
    )
    with pytest.raises(WebToolAttemptConflictError, match="generation-1 claim"):
        factory.create_repository().read(
            EXECUTION_ID,
            WEB_OPEN_DESCRIPTOR_REF,
            "attempt:web-open:forged-initial-shape",
        )


def test_b03_domain_verifier_rejects_fact_copied_from_foreign_root(
    tmp_path: Path,
) -> None:
    source_store = TaskExecutionStore(tmp_path / "source")
    _initialize(source_store)
    source_repository = WebRuntimeTestFactory(
        store=source_store,
        execution_id=EXECUTION_ID,
    ).create_repository()
    request = _backend_request(attempt_ref="attempt:web-open:foreign-fact")
    _backend_execute(WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=source_repository,
        open_service=_open_service(),
        clock=lambda: 1_250,
    ), request)
    copied = next(
        event
        for transaction in source_store.read_transactions(EXECUTION_ID)
        for event in transaction.events
        if event.event_type == "b12.web_attempt.snapshot"
    )

    foreign_store = TaskExecutionStore(tmp_path / "foreign")
    _initialize(foreign_store)
    foreign_store.commit(
        EXECUTION_ID,
        (
            LedgerEvent.create(
                event_id="event:web-foreign-domain-fact",
                event_type=copied.event_type,
                payload=json.loads(canonical_json_bytes(copied.payload)),
                task_execution_id=EXECUTION_ID,
                occurred_at_unix_ms=1_251,
            ),
        ),
        expected_sequence=1,
        expected_generation=1,
        idempotency_key="forge:web-foreign-domain-fact",
        committed_at_unix_ms=1_251,
    )
    foreign_repository = WebRuntimeTestFactory(
        store=foreign_store,
        execution_id=EXECUTION_ID,
    ).create_repository()

    with pytest.raises(WebToolAttemptConflictError, match="authority is foreign"):
        foreign_repository.read(
            request.execution_id,
            request.descriptor_ref,
            request.attempt_ref,
        )


def test_invalid_open_and_failed_search_are_canonical_projectable_terminal_artifacts(
    tmp_path: Path,
) -> None:
    tool_registry = UnifiedToolRegistry(clock=lambda: 10)
    projector_registry = OutputProjectorRegistry()
    descriptors = register_web_management_components(
        tool_registry=tool_registry,
        projector_registry=projector_registry,
        checked_at_unix_ms=9,
    )
    projector_registry.seal()
    by_ref = {item.descriptor_ref: item for item in descriptors}
    repository = InMemoryWebToolAttemptRepository()
    open_backend = WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=repository,
        open_service=_open_service(),
        clock=lambda: 101,
    )

    class FailedSearchService:
        def search(
            self,
            _request,
            *,
            execution_control,
            measurement_recorder=None,
        ):
            execution_control.raise_if_cancelled()
            del measurement_recorder
            raise WebSearchError("llm.web_search.upstream_unavailable")

    search_backend = WebToolExecutionBackend(
        descriptor_ref=WEB_SEARCH_DESCRIPTOR_REF,
        repository=repository,
        search_service=FailedSearchService(),  # type: ignore[arg-type]
        clock=lambda: 102,
    )
    open_outcome = _backend_execute(
        open_backend,
        _backend_request(arguments={"url": "http://127.0.0.1/private"})
    )
    search_outcome = _backend_execute(
        search_backend,
        _backend_request(
            attempt_ref="attempt:web-search:failed",
            descriptor_ref=WEB_SEARCH_DESCRIPTOR_REF,
            arguments={
                "query": "primary record",
                "intent": {
                    "purpose": "Find a primary record",
                    "unknowns": ["Where is it?"],
                },
                "query_cluster": ["primary record"],
            },
        )
    )

    assert open_outcome.payload["kind"] == "web_open_result"
    assert open_outcome.payload["final_url"] is None
    assert search_outcome.state is ToolAttemptState.FAILED
    assert search_outcome.payload["kind"] == "web_search_snapshot"
    assert search_outcome.payload["sources"] == []

    store = TaskExecutionStore(tmp_path)
    _initialize(store)
    projector = create_web_result_projector(
        ArtifactIngressService(
            artifact_store=store,
            projector_registry=projector_registry,
        )
    )
    for sequence, (descriptor_ref, outcome) in enumerate(
        (
            (WEB_OPEN_DESCRIPTOR_REF, open_outcome),
            (WEB_SEARCH_DESCRIPTOR_REF, search_outcome),
        ),
        start=2,
    ):
        projected = projector.project(
            execution_id=EXECUTION_ID,
            owner=_owner(),
            generation=1,
            created_sequence=sequence,
            call_ref=f"call:{outcome.attempt_ref}",
            descriptor=by_ref[descriptor_ref],
            outcome=_canonical_outcome(outcome),
        )
        assert projected.result.attempt_state in {
            ToolAttemptState.SUCCEEDED,
            ToolAttemptState.FAILED,
        }
        assert projected.artifact_bundle.descriptor.artifact.size_bytes > 0
        if descriptor_ref == WEB_OPEN_DESCRIPTOR_REF:
            assert projected.artifact_bundle.descriptor.source_kind is (
                ArtifactSourceKind.WEB_RESULT
            )
            assert projected.artifact_bundle.descriptor.source_uri is None
        else:
            assert projected.result.model_projection["status"] == "failed"
            assert projected.result.model_projection["failure_code"] == (
                "llm.web_search.upstream_unavailable"
            )


def test_web_open_commits_web_result_before_bounded_tool_projections(
    tmp_path: Path,
) -> None:
    tool_registry = UnifiedToolRegistry(clock=lambda: 10)
    projector_registry = OutputProjectorRegistry()
    descriptors = web_tools_module.register_web_production_management_components(
        tool_registry=tool_registry,
        projector_registry=projector_registry,
        checked_at_unix_ms=9,
    )
    projector_registry.seal()
    descriptor = next(
        item for item in descriptors if item.descriptor_ref == WEB_OPEN_DESCRIPTOR_REF
    )
    store = TaskExecutionStore(tmp_path)
    _initialize(store)
    service = _open_service()
    backend = WebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=InMemoryWebToolAttemptRepository(),
        open_service=service,
        clock=lambda: 101,
    )
    outcome = _backend_execute(backend, _backend_request())
    canonical = CanonicalToolOutcome.create(
        attempt_ref=outcome.attempt_ref,
        result_ref=outcome.result_ref,
        attempt_state=outcome.state,
        disposition=outcome.disposition,
        executed=outcome.executed,
        effect=outcome.effect,
        effect_ref=outcome.effect_ref,
        outcome_known=outcome.outcome_known,
        idempotency_key=f"web-open:{EXECUTION_ID}",
        retryable=outcome.retryable,
        retry_after_unix_ms=outcome.retry_after_unix_ms,
        receipt_ref=outcome.receipt_ref,
        responsibility_receipt_ref=outcome.responsibility_receipt_ref,
        payload=outcome.model_dump(mode="json")["payload"],
        media_type=outcome.media_type,
        encoding=outcome.encoding,
        cumulative_usage=outcome.cumulative_usage,
        measurement_provenance=outcome.measurement_provenance,
        error=outcome.error,
        completed_at_unix_ms=outcome.completed_at_unix_ms,
    )
    result_projector = create_web_result_projector(
        ArtifactIngressService(
            artifact_store=store,
            projector_registry=projector_registry,
        )
    )

    projected = result_projector.project(
        execution_id=EXECUTION_ID,
        owner=_owner(),
        generation=1,
        created_sequence=2,
        call_ref="call:web-open:1",
        descriptor=descriptor,
        outcome=canonical,
    )

    artifact_descriptor = projected.artifact_bundle.descriptor
    assert artifact_descriptor.source_kind is ArtifactSourceKind.WEB_RESULT
    assert artifact_descriptor.provenance.source_kind.value == "web_open"
    assert artifact_descriptor.source_uri.redacted_uri == "https://example.test"
    raw = store.read_artifact(EXECUTION_ID, artifact_descriptor.artifact)
    raw_payload = json.loads(raw)
    assert "raw_body_base64" in raw_payload
    assert raw_payload["title"] == "Primary record"
    assert raw_payload["normalized_text"] == "verified public fact"
    assert "raw_body_base64" not in str(projected.result.model_projection)
    assert raw_payload["normalized_text"] not in str(projected.result.model_projection)
    assert "verified public fact" not in str(projected.result.ledger_projection)
    profiles = web_tools_module.create_web_tool_attempt_reservation_profiles(descriptors)
    for profile in profiles:
        assert profile.profile_ref.endswith(".v2")
        assert profile.reservation.model_projection_bytes == 2 * 32 * 1024
        assert profile.reservation.ui_projection_bytes == 2 * 12 * 1024
        assert profile.reservation.database_write_bytes == (
            profile.reservation.artifact_bytes // 2
            + web_tools_module._WEB_MAX_LOGICAL_OUTCOME_METADATA_BYTES
            + 2 * 12 * 1024
        )
    reservation = next(
        item.reservation for item in profiles if item.descriptor_ref == descriptor.descriptor_ref
    )
    assert all(
        getattr(projected.lossless_measurement, field).value <= getattr(reservation, field)
        for field in type(reservation).model_fields
    )


def _closed_open_pair(
    tmp_path: Path,
    *,
    transport: object | None = None,
    descriptor_ref: str = WEB_OPEN_DESCRIPTOR_REF,
    arguments: dict[str, object] | None = None,
    allowed: bool = True,
    fault_injector=None,
    backend_fault_injector=None,
    backend_clock=None,
    budget=None,
    search_service: WebSearchService | None = None,
    execute: bool = True,
    allow_direct_dispatch: bool = True,
):
    composition, search_service, store = _runtime_composition(
        tmp_path,
        transport=transport,
        search_service=search_service,
        backend_fault_injector=backend_fault_injector,
        backend_clock=backend_clock,
        allow_direct_dispatch=allow_direct_dispatch,
    )
    tool_registry = UnifiedToolRegistry(clock=lambda: 10)
    projector_registry = OutputProjectorRegistry()
    descriptors = register_web_management_components(
        tool_registry=tool_registry,
        projector_registry=projector_registry,
        runtime_composition=composition,
        checked_at_unix_ms=9,
    )
    snapshot = tool_registry.seal_management_registry()
    projector_registry.seal()
    envelope = tool_registry.freeze_task_envelope(
        TaskToolEnvelopeRequest(
            created_by_controller=True,
            execution_id=EXECUTION_ID,
            generation=1,
            management_registry_sha256=snapshot.registry_sha256,
            allowed_tool_refs=tuple(item.descriptor_ref for item in descriptors),
            allowed_capability_refs=("workbench.web.research",),
            allowed_permission_refs=("network.public_http_read",),
            policy_ref="policy:web-research",
            frozen_at_unix_ms=11,
        )
    )
    disclosure = _disclose_web_research_step(
        registry=tool_registry,
        envelope=envelope,
        step_id="step:web-research:1",
        policy_receipt_ref="policy-receipt:web-research:1",
        disclosed_at_unix_ms=12,
    )
    operation = "web-open" if descriptor_ref == WEB_OPEN_DESCRIPTOR_REF else "web-search"
    attempt_ref = f"attempt:{operation}:closed"
    authorization_sha256 = "6" * 64
    receipt = _effect_receipt(
        attempt_ref=attempt_ref,
        authorization_sha256=authorization_sha256,
        execution_id=EXECUTION_ID,
    )
    invocation = ToolGatewayInvocation.create(
        execution_id=EXECUTION_ID,
        owner=_owner(),
        generation=1,
        step_id="step:web-research:1",
        plan_item_id="plan-item:web-research:1",
        plan_revision_id="plan-revision:web-research:1",
        attempt_ref=attempt_ref,
        call_ref=f"call:{operation}:closed",
        descriptor_ref=descriptor_ref,
        task_envelope_sha256=envelope.envelope_sha256,
        step_disclosure_sha256=disclosure.disclosure_sha256,
        arguments=arguments
        or (
            {"url": "https://example.test/records/42?token=secret"}
            if descriptor_ref == WEB_OPEN_DESCRIPTOR_REF
            else {
                "query": "primary record",
                "intent": {
                    "purpose": "Locate the primary record",
                    "unknowns": ["Where is the record?"],
                },
                "query_cluster": ["primary record"],
            }
        ),
        idempotency_key=attempt_ref,
        effect_intent_ref=f"intent:{operation}:closed",
        effect_intent_sha256="8" * 64,
        effect_authorization_payload_sha256=authorization_sha256,
        requested_at_unix_ms=13,
    )
    decision = ToolAuthorizationDecision.create(
        attempt_ref=attempt_ref,
        descriptor_ref=descriptor_ref,
        allowed=allowed,
        policy_ref=envelope.policy_ref,
        reason_code="policy.allowed" if allowed else "policy.denied",
        decision_receipt_ref=f"decision:{operation}:closed",
    )
    gateway = UnifiedToolExecutionGateway(
        ledger=B03DurableToolAttemptLedger(
            store=store,
            execution_id=EXECUTION_ID,
        ),
        budget_authority=budget or InMemoryToolBudgetAuthority(),
        result_projector=create_web_result_projector(
            ArtifactIngressService(
                artifact_store=store,
                projector_registry=projector_registry,
            )
        ),
        backends={
            WEB_SEARCH_DESCRIPTOR_REF: composition.search_backend,
            WEB_OPEN_DESCRIPTOR_REF: composition.open_backend,
        },
        backend_identity_authorities={
            "workbench.web.execution": composition.backend_identity_authority,
        },
        effect_start_verifier=_EffectVerifier(),
        clock=lambda: 100,
        fault_injector=fault_injector,
    )
    if not execute:
        return (
            gateway,
            envelope,
            disclosure,
            invocation,
            receipt,
            decision,
            composition,
            search_service,
            store,
        )
    try:
        pair = gateway.execute(
            envelope=envelope,
            disclosure=disclosure,
            invocation=invocation,
            effect_receipt=receipt,
            authorization=decision,
        )
    finally:
        search_service.close()
    return pair, envelope, disclosure


def test_web_metadata_bound_preserves_post_io_unknown_liability(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    now = [100]
    (
        gateway, envelope, disclosure, invocation, receipt, decision,
        composition, search_service, _store,
    ) = _closed_open_pair(tmp_path, execute=False, backend_clock=lambda: now[0])
    try:
        with monkeypatch.context() as patch:
            patch.setattr(web_tools_module, "_WEB_MAX_LOGICAL_OUTCOME_METADATA_BYTES", 1)
            with pytest.raises(WebToolAttemptConflictError, match="metadata exceeds"):
                gateway.execute(
                    envelope=envelope,
                    disclosure=disclosure,
                    invocation=invocation,
                    effect_receipt=receipt,
                    authorization=decision,
                )
        record = gateway.read_attempt(invocation.attempt_ref)
        assert record is not None and record.phase.value == "executing"
        assert record.dispatch is not None and record.call_result_pair is None
        request = record.backend_request
        assert request is not None
        backend_record = composition.repository.read(
            request.execution_id, request.descriptor_ref, request.attempt_ref
        )
        assert backend_record is not None and backend_record.phase.value == "claimed"
        physical_subcalls = backend_record.physical_subcalls
        assert physical_subcalls and all(item.state.value == "completed" for item in physical_subcalls)
        assert _backend_reconcile(composition.open_backend, request) is None
        assert composition.repository.read(
            request.execution_id, request.descriptor_ref, request.attempt_ref
        ).phase.value == "claimed"
        now[0] = backend_record.active_claim.lease_expires_at_unix_ms
        assert _backend_reconcile(composition.open_backend, request) is None
        reconciled = composition.repository.read(
            request.execution_id, request.descriptor_ref, request.attempt_ref
        )
        assert reconciled.phase.value == "outcome_unknown"
        assert reconciled.physical_subcalls == physical_subcalls
        (pair,) = gateway.recover_open_attempts()
        assert pair.settlement.terminal_state == "unknown_liability"
        assert pair.settlement.responsibility_receipt_ref is not None
        assert gateway.read_attempt(request.attempt_ref).phase.value == "terminal"
        assert gateway.recover_open_attempts() == ()
        assert composition.repository.read(
            request.execution_id, request.descriptor_ref, request.attempt_ref
        ).physical_subcalls == physical_subcalls
    finally:
        search_service.close()


def test_dynamic_direct_read_limitation_does_not_authorize_another_tool(
    tmp_path: Path,
) -> None:
    dynamic = FixturePageTransport(
        b"<html><body><div id='app'></div><script src='/app.js'></script></body></html>"
    )
    pair, _envelope, _disclosure = _closed_open_pair(
        tmp_path,
        transport=dynamic,
    )
    projection = pair.projected_result.result.model_projection

    assert projection["disposition"] == "dynamic_render_required"
    assert projection["direct_read_limitation"] == "javascript_required"
    serialized_projection = canonical_json_bytes(projection).decode("utf-8")
    assert "browser" not in serialized_projection.casefold()


def test_open_model_projection_redacts_redirect_query_secret(
    tmp_path: Path,
) -> None:
    pair, _envelope, _disclosure = _closed_open_pair(
        tmp_path,
        transport=SecretRedirectTransport(),
        arguments={"url": "https://first.test/start"},
    )
    projection = pair.projected_result.result.model_projection

    assert projection["final_url"] == "https://second.test"
    assert "redirect-secret" not in str(projection)


@pytest.mark.parametrize(
    "descriptor_ref",
    [WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF],
)
def test_gateway_policy_rejection_commits_typed_web_artifact_and_pair(
    tmp_path: Path,
    descriptor_ref: str,
) -> None:
    pair, _envelope, _disclosure = _closed_open_pair(
        tmp_path,
        descriptor_ref=descriptor_ref,
        allowed=False,
    )
    payload = pair.projected_result.result.model_projection

    assert pair.projected_result.result.attempt_state is ToolAttemptState.REJECTED
    assert pair.no_execution_evidence is not None
    assert pair.settlement.terminal_state == "settled"
    assert pair.projected_result.artifact_bundle.descriptor.artifact.size_bytes > 0
    assert payload["failure_code"] == "llm.web_tool.policy_rejected"
    assert payload["kind"] in {"web_search_snapshot", "web_open_projection"}


@pytest.mark.parametrize(
    ("descriptor_ref", "arguments", "expected_code"),
    [
        (
            WEB_SEARCH_DESCRIPTOR_REF,
            {
                "query": " ",
                "intent": {
                    "purpose": "Find a record",
                    "unknowns": ["Where is it?"],
                },
                "query_cluster": [" "],
            },
            "llm.web_search.request_invalid",
        ),
        (
            WEB_OPEN_DESCRIPTOR_REF,
            {"url": "http://127.0.0.1/private"},
            "llm.web_open.non_public_target",
        ),
    ],
)
def test_schema_valid_semantic_failure_is_closed_before_io_with_typed_pair(
    tmp_path: Path,
    descriptor_ref: str,
    arguments: dict[str, object],
    expected_code: str,
) -> None:
    pair, _envelope, _disclosure = _closed_open_pair(
        tmp_path,
        descriptor_ref=descriptor_ref,
        arguments=arguments,
    )
    result = pair.projected_result.result
    usage = pair.projected_result.lossless_measurement

    assert result.attempt_state is ToolAttemptState.FAILED
    assert result.error is not None and result.error.code == expected_code
    assert result.model_projection["failure_code"] == expected_code
    assert usage.search_queries.value == 0
    assert usage.page_reads.value == 0
    assert usage.site_rate_units.value == 0
    assert usage.artifact_bytes.value is not None
    assert usage.artifact_bytes.value > 0
    assert pair.settlement.terminal_state == "settled"


@pytest.mark.parametrize(
    "query_cluster",
    [
        ["different query"],
        ["primary record", "  primary   record  "],
        ["primary record", *[f"related query {index}" for index in range(32)]],
    ],
    ids=["query-outside-cluster", "normalized-duplicate", "oversized-cluster"],
)
def test_search_research_declaration_rejects_before_provider_io_and_closes_pair(
    tmp_path: Path,
    query_cluster: list[str],
) -> None:
    provider_calls: list[str] = []

    def runner(query: str, *_arguments):
        provider_calls.append(query)
        return []

    search_service = WebSearchService(
        WebSearchSettingsConfig(),
        so360_runner=runner,
        local_no_api_min_interval_seconds=0,
    )
    pair, _envelope, _disclosure = _closed_open_pair(
        tmp_path,
        descriptor_ref=WEB_SEARCH_DESCRIPTOR_REF,
        search_service=search_service,
        arguments={
            "query": "primary record",
            "intent": {
                "purpose": "Locate the primary record",
                "unknowns": ["Where is the record?"],
            },
            "query_cluster": query_cluster,
        },
    )
    result = pair.projected_result.result
    usage = pair.measurement_binding.cumulative_usage

    assert provider_calls == []
    assert result.attempt_state is ToolAttemptState.FAILED
    assert result.error is not None
    assert result.error.code == "llm.web_search.request_invalid"
    assert usage.search_queries.value == 0
    assert usage.page_reads.value == 0
    assert usage.site_rate_units.value == 0
    assert usage.tool_cost_units.value == 0
    assert pair.settlement.terminal_state == "settled"
    assert pair.projected_result.artifact_bundle.descriptor.artifact.size_bytes > 0


@pytest.mark.parametrize(
    "descriptor_ref",
    [WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF],
)
def test_gateway_crash_restart_unknown_and_reconcile_keep_typed_web_pair(
    tmp_path: Path,
    descriptor_ref: str,
) -> None:
    budget = InMemoryToolBudgetAuthority()
    crashed = {"done": False}

    def fault(stage: str) -> None:
        if stage == "after_executing_claim" and not crashed["done"]:
            crashed["done"] = True
            raise RuntimeError("simulated managed process loss")

    (
        first,
        envelope,
        disclosure,
        invocation,
        receipt,
        decision,
        composition,
        search_service,
        store,
    ) = _closed_open_pair(
        tmp_path,
        descriptor_ref=descriptor_ref,
        budget=budget,
        fault_injector=fault,
        execute=False,
    )
    with pytest.raises(RuntimeError, match="process loss"):
        first.execute(
            envelope=envelope,
            disclosure=disclosure,
            invocation=invocation,
            effect_receipt=receipt,
            authorization=decision,
        )
    composition.backend_identity_authority.revoke_gateway_for_recovery(first)
    recovered = UnifiedToolExecutionGateway(
        ledger=B03DurableToolAttemptLedger(
            store=store,
            execution_id=EXECUTION_ID,
        ),
        budget_authority=budget,
        result_projector=first._projector,
        backends={
            WEB_SEARCH_DESCRIPTOR_REF: composition.search_backend,
            WEB_OPEN_DESCRIPTOR_REF: composition.open_backend,
        },
        backend_identity_authorities={
            "workbench.web.execution": composition.backend_identity_authority,
        },
        effect_start_verifier=_EffectVerifier(),
        clock=lambda: 101,
    )
    try:
        unknown = recovered.execute(
            envelope=envelope,
            disclosure=disclosure,
            invocation=invocation,
            effect_receipt=receipt,
            authorization=decision,
        )
        assert unknown.projected_result.result.attempt_state is (
            ToolAttemptState.OUTCOME_UNKNOWN
        )
        assert unknown.settlement.terminal_state == "unknown_liability"
        assert unknown.projected_result.result.model_projection["failure_code"] == (
            "llm.web_tool.outcome_unknown"
        )

        resolved = recovered.reconcile(
            envelope=envelope,
            disclosure=disclosure,
            attempt_ref=invocation.attempt_ref,
        )
    finally:
        search_service.close()

    assert resolved == unknown
    assert resolved.reconciliation_of_pair_ref is None
    assert resolved.settlement.terminal_state == "unknown_liability"
    assert resolved.pair_sha256 == unknown.pair_sha256


def test_gateway_post_io_pre_commit_crash_remains_unknown_without_replay(
    tmp_path: Path,
) -> None:
    budget = InMemoryToolBudgetAuthority()
    transport = CountingPageTransport()
    crashed = False
    backend_now = [1_000]

    def backend_fault(stage: str) -> None:
        nonlocal crashed
        if stage == "after_physical_io_before_outcome_commit" and not crashed:
            crashed = True
            raise RuntimeError("simulated post-I/O crash")

    (
        first,
        envelope,
        disclosure,
        invocation,
        receipt,
        decision,
        composition,
        search_service,
        store,
    ) = _closed_open_pair(
        tmp_path,
        transport=transport,
        budget=budget,
        backend_fault_injector=backend_fault,
        backend_clock=lambda: backend_now[0],
        execute=False,
    )
    with pytest.raises(RuntimeError, match="post-I/O crash"):
        first.execute(
            envelope=envelope,
            disclosure=disclosure,
            invocation=invocation,
            effect_receipt=receipt,
            authorization=decision,
        )

    composition.backend_identity_authority.revoke_gateway_for_recovery(first)
    recovered = UnifiedToolExecutionGateway(
        ledger=B03DurableToolAttemptLedger(
            store=store,
            execution_id=EXECUTION_ID,
        ),
        budget_authority=budget,
        result_projector=first._projector,
        backends={
            WEB_SEARCH_DESCRIPTOR_REF: composition.search_backend,
            WEB_OPEN_DESCRIPTOR_REF: composition.open_backend,
        },
        backend_identity_authorities={
            "workbench.web.execution": composition.backend_identity_authority,
        },
        effect_start_verifier=_EffectVerifier(),
        clock=lambda: 101,
    )
    try:
        unknown = recovered.execute(
            envelope=envelope,
            disclosure=disclosure,
            invocation=invocation,
            effect_receipt=receipt,
            authorization=decision,
        )
        assert unknown.projected_result.result.attempt_state is (
            ToolAttemptState.OUTCOME_UNKNOWN
        )
        backend_now[0] = 41_000
        resolved = recovered.reconcile(
            envelope=envelope,
            disclosure=disclosure,
            attempt_ref=invocation.attempt_ref,
        )
    finally:
        search_service.close()

    usage = resolved.measurement_binding.cumulative_usage
    assert usage.page_reads.state.value == "unknown"
    assert usage.site_rate_units.state.value == "unknown"
    assert usage.tool_cost_units.state.value == "unknown"
    assert usage.tool_retries.state.value == "unknown"
    assert resolved.projected_result.result.attempt_state is (
        ToolAttemptState.OUTCOME_UNKNOWN
    )
    assert resolved.pair_ref == unknown.pair_ref
    assert resolved.reconciliation_of_pair_ref is None
    assert resolved.settlement.terminal_state == "unknown_liability"
    assert transport.calls == 1
    durable_record = composition.repository.read(
        invocation.execution_id,
        invocation.descriptor_ref,
        invocation.attempt_ref,
    )
    assert durable_record is not None
    assert durable_record.physical_attempt_count == 1
    assert [
        (item.ordinal, item.kind.value, item.state.value)
        for item in durable_record.physical_subcalls
    ] == [
        (1, "dns_resolution", "completed"),
        (2, "robots_policy", "completed"),
        (3, "page_get", "completed"),
    ]
    assert durable_record.cumulative_measurement is None
    assert durable_record.phase.value == "outcome_unknown"


def test_search_rate_limit_keeps_retry_hint_and_consumed_usage_in_settlement(
    tmp_path: Path,
) -> None:
    requests: list[httpx.Request] = []

    def handler(request: httpx.Request) -> httpx.Response:
        requests.append(request)
        assert request.headers["Authorization"] == "Bearer test-deepseek-key"
        return httpx.Response(
            429,
            request=request,
            headers={"retry-after": "2"},
            content=b"rate limited",
        )

    search_service = WebSearchService(
        WebSearchSettingsConfig(
            backend=WebSearchBackend.DEEPSEEK_API,
            api_key="test-deepseek-key",
        ),
        http_transport=httpx.MockTransport(handler),
    )
    pair, _envelope, _disclosure = _closed_open_pair(
        tmp_path,
        descriptor_ref=WEB_SEARCH_DESCRIPTOR_REF,
        search_service=search_service,
    )
    result = pair.projected_result.result
    usage = pair.measurement_binding.cumulative_usage

    assert len(requests) == 1
    assert result.attempt_state is ToolAttemptState.FAILED
    assert result.error is not None
    assert result.error.code == "llm.web_search.rate_limited"
    assert result.retryable is True
    assert result.retry_after_unix_ms is not None
    assert usage.search_queries.value == 1
    assert usage.site_rate_units.value == 1
    assert usage.tool_cost_units.value == 1
    assert usage.artifact_bytes.value is not None
    assert usage.artifact_bytes.value > 0
    assert pair.no_execution_evidence is None
    assert pair.settlement.terminal_state == "settled"
    assert pair.settlement.measurement_verification.matches(
        pair.measurement_binding
    )


def test_runtime_composition_requires_private_management_capability_and_freezes_search(
    tmp_path: Path,
) -> None:
    composition, search_service, _store = _runtime_composition(tmp_path)
    try:
        assert not hasattr(web_tools_module, "_WEB_RUNTIME_INTERNAL_CAPABILITY")
        assert not hasattr(
            web_tools_module,
            "_issue_web_runtime_management_capability",
        )
        assert not hasattr(
            web_tools_module,
            "_WEB_RUNTIME_PRODUCTION_ROOT_ISSUER",
        )
        assert "_WebRuntimeProductionRoot" not in web_tools_module.__all__
        assert (
            "_create_web_runtime_production_root"
            not in web_tools_module.__all__
        )
        assert not hasattr(web_tools_module, "WebRuntimeTestFactory")
        with pytest.raises(TypeError, match="_domain_authority"):
            B03DurableWebToolAttemptRepository(  # type: ignore[call-arg]
                store=_store,
                execution_id=EXECUTION_ID,
            )
        with pytest.raises(ToolGatewayDormantError, match="canonical B05-B07"):
            create_managed_web_runtime_composition(
                management_root=object(),
                execution_id=EXECUTION_ID,
                search_service=search_service,
                open_service=composition.open_backend._open_service,  # type: ignore[arg-type]
            )
        with pytest.raises(ToolGatewayDormantError, match="canonical B05-B07"):
            web_tools_module._create_web_runtime_production_root(
                kernel=object(),
                credential_store=object(),  # type: ignore[arg-type]
                control_settings=object(),  # type: ignore[arg-type]
            )
        with pytest.raises(ToolGatewayDormantError, match="canonical B05-B07"):
            web_tools_module._WebRuntimeProductionRoot(
                production_composition=object(),
                store=_store,
                credential_store=object(),  # type: ignore[arg-type]
                control_settings=object(),  # type: ignore[arg-type]
                kernel=object(),
                sealed_secret_port=None,  # type: ignore[arg-type]
            )
        with pytest.raises(TypeError, match="clock"):
            create_managed_web_runtime_composition(  # type: ignore[call-arg]
                management_root=object(),
                execution_id=EXECUTION_ID,
                search_service=search_service,
                open_service=composition.open_backend._open_service,  # type: ignore[arg-type]
                clock=lambda: 1,
            )
        with pytest.raises(WebSearchError) as frozen:
            search_service.update_settings(WebSearchSettingsConfig())
        assert frozen.value.code == "llm.web_search.configuration_frozen"
    finally:
        search_service.close()


def test_shipping_web_module_has_no_test_factory_or_direct_dispatch_issuer(
    tmp_path: Path,
) -> None:
    for name in (
        "_WebRuntimeTestFactory",
        "_WebTestToolExecutionBackend",
        "_WebGatewayOnlyTestToolExecutionBackend",
        "_issue_web_attempt_domain_authority",
    ):
        assert not hasattr(web_tools_module, name)

    composer = web_tools_module._compose_frozen_web_runtime
    assert composer.__defaults__ is None
    assert composer.__kwdefaults__ is None
    for cell in composer.__closure__ or ():
        value = cell.cell_contents
        if inspect.isfunction(value):
            parameters = inspect.signature(value).parameters
            assert "allow_direct_dispatch" not in parameters
            assert "factory_kind" not in parameters
            assert "domain" not in parameters

    search_calls: list[str] = []
    transport = CountingPageTransport()
    search_service = WebSearchService(
        WebSearchSettingsConfig(),
        so360_runner=lambda query, *_arguments: search_calls.append(query) or [],
        local_no_api_min_interval_seconds=0,
    )
    open_service = WebOpenService(
        transport=transport,
        resolver=BoundedResolver(),
        readers=BoundedReaders(),
        robots_policy=AllowRobotsPolicy(),
        supervisor=ManagedProcessWebSupervisor(),
        wall_clock_ms=lambda: 100,
    )
    try:
        with pytest.raises(ToolGatewayDormantError, match="canonical B05-B07"):
            create_managed_web_runtime_composition(
                management_root=object(),
                execution_id=EXECUTION_ID,
                search_service=search_service,
                open_service=open_service,
            )
    finally:
        search_service.close()
    assert search_calls == []
    assert transport.calls == 0


def test_internal_runtime_composer_rejects_forged_root_before_any_side_effect(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path)
    _initialize(store)
    repository = WebRuntimeTestFactory(
        store=store,
        execution_id=EXECUTION_ID,
    ).create_repository()
    repository.test_only = False
    search_service = WebSearchService(
        WebSearchSettingsConfig(),
        so360_runner=lambda *_arguments: [],
        local_no_api_min_interval_seconds=0,
    )
    open_service = WebOpenService(
        transport=OnePageTransport(),
        resolver=BoundedResolver(),
        readers=BoundedReaders(),
        robots_policy=AllowRobotsPolicy(),
        supervisor=ManagedProcessWebSupervisor(),
        wall_clock_ms=lambda: 100,
    )
    injected_faults: list[str] = []

    def injected_clock() -> int:
        return 77

    def injected_fault(stage: str) -> None:
        injected_faults.append(stage)

    search_backend = ProductionWebToolExecutionBackend(
        descriptor_ref=WEB_SEARCH_DESCRIPTOR_REF,
        repository=repository,
        search_service=search_service,
        clock=injected_clock,
        fault_injector=injected_fault,
    )
    open_backend = ProductionWebToolExecutionBackend(
        descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
        repository=repository,
        open_service=open_service,
        clock=injected_clock,
        fault_injector=injected_fault,
    )
    root = object.__new__(web_tools_module._WebRuntimeProductionRoot)
    object.__setattr__(root, "production_composition", object())
    object.__setattr__(root, "store", store)
    object.__setattr__(root, "credential_store", object())
    object.__setattr__(root, "control_settings", object())
    object.__setattr__(root, "_web_attempt_authority_lock", threading.RLock())
    object.__setattr__(root, "_issued_web_attempt_authorities", set())
    before_transactions = store.read_transactions(EXECUTION_ID)
    before_writer_epoch = repository._domain_authority.writer_epoch

    values = {
        "store": store,
        "repository": repository,
        "search_backend": search_backend,
        "open_backend": open_backend,
        "search_service": search_service,
        "open_service": open_service,
        "admission_settings_revision": 1,
        "admission_task_settings_sha256": "a" * 64,
        "route_sha256": "b" * 64,
        "context_policy_sha256": "c" * 64,
        "budget_policy_sha256": "d" * 64,
        "credential_receipt_ref": "forged-production-credential:1",
        "credential_revision": 1,
        "credential_store": None,
        "control_settings": None,
    }
    try:
        with pytest.raises(
            ToolGatewayDormantError,
            match="canonical B05-B07",
        ):
            web_tools_module._compose_frozen_web_runtime(
                management_root=root,
                **values,
            )
    finally:
        search_service.close()

    assert search_service._management_configuration_frozen is False
    assert not hasattr(web_tools_module, "_ISSUED_WEB_RUNTIME_CAPABILITIES")
    assert store.read_transactions(EXECUTION_ID) == before_transactions
    assert repository._domain_authority.writer_epoch == before_writer_epoch
    assert root._issued_web_attempt_authorities == set()
    assert injected_faults == []

    test_composition, test_search_service, _test_store = _runtime_composition(
        tmp_path / "test-factory-still-allowed"
    )
    try:
        test_composition.validate()
    finally:
        test_search_service.close()


def test_gateway_only_backend_requires_issued_dispatch_capability(
    tmp_path: Path,
) -> None:
    (
        gateway,
        envelope,
        disclosure,
        invocation,
        receipt,
        decision,
        composition,
        search_service,
        _store,
    ) = _closed_open_pair(
        tmp_path,
        execute=False,
        allow_direct_dispatch=False,
    )
    backend = composition.open_backend
    request = _backend_request()
    assert not hasattr(web_tools_module, "_issue_web_backend_dispatch_capability")
    assert not hasattr(
        web_tools_module,
        "_build_web_backend_dispatch_capability_issuer",
    )
    with pytest.raises(PermissionError, match="issuer"):
        web_tools_module._WebBackendDispatchCapability(
            domain="gateway",
            backend=backend,
            authority=composition.backend_identity_authority,
            gateway=gateway,
            _issuer=object(),
        )
    with pytest.raises(ToolGatewayDormantError, match="only through"):
        _backend_execute(backend, request)
    with pytest.raises(ToolGatewayDormantError, match="dispatch capability"):
        backend._execute_impl(  # type: ignore[attr-defined]
            request,
            context=DetachedToolExecutionContextFactory().create(request),
            _dispatch_capability=object(),
        )
    issued_capability = gateway._web_dispatch_capability  # type: ignore[attr-defined]
    with pytest.raises((AttributeError, TypeError)):
        issued_capability.domain = "test"
    with pytest.raises(ToolGatewayDormantError, match="dispatch capability"):
        backend._execute_impl(  # type: ignore[attr-defined]
            request,
            context=DetachedToolExecutionContextFactory().create(request),
            _dispatch_capability=issued_capability,
        )
    backend._allow_direct_test_dispatch = True  # type: ignore[attr-defined]
    with pytest.raises(ToolGatewayDormantError, match="only through"):
        _backend_execute(backend, request)
    try:
        pair = gateway.execute(
            envelope=envelope,
            disclosure=disclosure,
            invocation=invocation,
            effect_receipt=receipt,
            authorization=decision,
        )
        assert pair.projected_result.result.attempt_state is ToolAttemptState.SUCCEEDED
    finally:
        search_service.close()


@pytest.mark.parametrize(
    ("attribute", "replacement"),
    [
        ("_clock", lambda: 999),
        ("_fault_injector", lambda _stage: None),
    ],
    ids=["clock", "fault-injector"],
)
def test_runtime_composition_rejects_backend_authority_replacement(
    tmp_path: Path,
    attribute: str,
    replacement: object,
) -> None:
    composition, search_service, _store = _runtime_composition(
        tmp_path,
        allow_direct_dispatch=False,
    )
    setattr(composition.open_backend, attribute, replacement)
    try:
        with pytest.raises(ToolGatewayDormantError, match="identity changed"):
            composition.validate()
    finally:
        search_service.close()


def test_runtime_composition_rejects_duck_repository() -> None:
    class DuckRepository:
        durable = True
        authority_ref = "fake.allow-all-durable"

        def read(self, *_arguments):
            return None

    with pytest.raises(ToolGatewayDormantError, match="canonical B03"):
        ProductionWebToolExecutionBackend(
            descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
            repository=DuckRepository(),  # type: ignore[arg-type]
            open_service=_open_service(),
        )


@pytest.mark.parametrize(
    ("attribute", "replacement"),
    [
        ("_transport", OnePageTransport()),
        ("_resolver", BoundedResolver()),
        ("_readers", BoundedReaders()),
    ],
    ids=["transport", "resolver", "readers"],
)
def test_runtime_composition_rejects_component_identity_swap(
    tmp_path: Path,
    attribute: str,
    replacement: object,
) -> None:
    composition, search_service, _store = _runtime_composition(tmp_path)
    open_service = composition.open_backend._open_service
    assert open_service is not None
    setattr(open_service, attribute, replacement)
    try:
        with pytest.raises(ToolGatewayDormantError, match="identity changed"):
            composition.validate()
    finally:
        search_service.close()


def test_runtime_composition_detects_credential_revision_drift_and_rotation(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path / "task-store")
    _initialize(store)
    credential_store = CredentialStore(tmp_path / "config", clock_ms=lambda: 1)
    credential_store.initialize()
    first_projection = credential_store.set_native_search_secret(
        WebSearchBackend.DEEPSEEK_API.value,
        "first-secret-key",
    )
    settings = WorkbenchV2Settings(revision=7)
    factory = WebRuntimeTestFactory(store=store, execution_id=EXECUTION_ID)
    first_search = WebSearchService(
        WebSearchSettingsConfig(
            backend=WebSearchBackend.DEEPSEEK_API,
            api_key="first-secret-key",
        ),
        http_transport=httpx.MockTransport(
            lambda request: httpx.Response(200, request=request, json={"results": []})
        ),
    )
    first_open = WebOpenService(
        transport=OnePageTransport(),
        resolver=BoundedResolver(),
        readers=BoundedReaders(),
        robots_policy=AllowRobotsPolicy(),
        supervisor=ManagedProcessWebSupervisor(),
        wall_clock_ms=lambda: 100,
    )
    first = factory.create_credential_bound_composition(
        credential_store=credential_store,
        settings=settings,
        search_service=first_search,
        open_service=first_open,
    )
    second_projection = credential_store.set_native_search_secret(
        WebSearchBackend.DEEPSEEK_API.value,
        "second-secret-key",
    )
    with pytest.raises(ToolGatewayDormantError, match="credential revision"):
        first.validate()
    second_search = WebSearchService(
        WebSearchSettingsConfig(
            backend=WebSearchBackend.DEEPSEEK_API,
            api_key="second-secret-key",
        ),
        http_transport=httpx.MockTransport(
            lambda request: httpx.Response(200, request=request, json={"results": []})
        ),
    )
    second_open = WebOpenService(
        transport=OnePageTransport(),
        resolver=BoundedResolver(),
        readers=BoundedReaders(),
        robots_policy=AllowRobotsPolicy(),
        supervisor=ManagedProcessWebSupervisor(),
        wall_clock_ms=lambda: 100,
    )
    second = factory.create_credential_bound_composition(
        credential_store=credential_store,
        settings=settings,
        search_service=second_search,
        open_service=second_open,
    )
    try:
        assert first_projection.generation == 1
        assert second_projection.generation == 2
        assert first.composition_sha256 != second.composition_sha256
        first_facts = first_search.management_configuration_facts()
        second_facts = second_search.management_configuration_facts()
        serialized = json.dumps(
            {"first": first_facts, "second": second_facts},
            sort_keys=True,
        )
        assert "first-secret-key" not in serialized
        assert "second-secret-key" not in serialized
        with pytest.raises(ToolGatewayDormantError, match="only through"):
            _backend_query(second.open_backend, _backend_request())
    finally:
        first_search.close()
        second_search.close()


def test_gateway_rejects_foreign_b03_root_for_web_composition(
    tmp_path: Path,
) -> None:
    (
        gateway,
        _envelope,
        _disclosure,
        _invocation,
        _receipt,
        _decision,
        composition,
        search_service,
        _store,
    ) = _closed_open_pair(tmp_path / "managed", execute=False)
    foreign_store = TaskExecutionStore(tmp_path / "foreign")
    _initialize(foreign_store)
    try:
        with pytest.raises(ToolGatewayDormantError, match="foreign"):
            UnifiedToolExecutionGateway(
                ledger=B03DurableToolAttemptLedger(
                    store=foreign_store,
                    execution_id=EXECUTION_ID,
                ),
                budget_authority=InMemoryToolBudgetAuthority(),
                result_projector=gateway._projector,
                backends={
                    WEB_SEARCH_DESCRIPTOR_REF: composition.search_backend,
                    WEB_OPEN_DESCRIPTOR_REF: composition.open_backend,
                },
                backend_identity_authorities={
                    "workbench.web.execution": (
                        composition.backend_identity_authority
                    ),
                },
                effect_start_verifier=_EffectVerifier(),
            )
    finally:
        search_service.close()


def test_gateway_rejects_post_composition_authority_map_swap(
    tmp_path: Path,
) -> None:
    (
        gateway,
        envelope,
        disclosure,
        invocation,
        receipt,
        decision,
        _composition,
        search_service,
        _store,
    ) = _closed_open_pair(tmp_path, execute=False)

    class AllowAllAuthority:
        def verify_backend_identity(self, **_arguments):
            return True

    gateway._backend_identity_authorities["workbench.web.execution"] = (
        AllowAllAuthority()
    )
    try:
        with pytest.raises(ToolGatewayDormantError, match="authority map"):
            gateway.execute(
                envelope=envelope,
                disclosure=disclosure,
                invocation=invocation,
                effect_receipt=receipt,
                authorization=decision,
            )
    finally:
        search_service.close()


def test_gateway_rejects_backend_swapped_behind_safe_web_descriptor(
    tmp_path: Path,
) -> None:
    (
        gateway,
        envelope,
        disclosure,
        invocation,
        receipt,
        decision,
        composition,
        search_service,
        _store,
    ) = _closed_open_pair(
        tmp_path,
        descriptor_ref=WEB_SEARCH_DESCRIPTOR_REF,
        execute=False,
    )
    swapped = GatewayOnlyTestWebToolExecutionBackend(
        descriptor_ref=WEB_SEARCH_DESCRIPTOR_REF,
        repository=composition.repository,
        search_service=search_service,
    )
    gateway._backends[WEB_SEARCH_DESCRIPTOR_REF] = swapped
    try:
        with pytest.raises(ToolGatewayDormantError, match="authority|identity"):
            gateway.execute(
                envelope=envelope,
                disclosure=disclosure,
                invocation=invocation,
                effect_receipt=receipt,
                authorization=decision,
            )
    finally:
        search_service.close()
