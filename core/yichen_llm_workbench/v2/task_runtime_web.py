"""Current-owner web execution using the managed network services.

Only request/payload rules are shared with the legacy adapter. Dispatch, service
ownership, subcall accounting and unresolved responsibility have no B03/B12 state.
"""
from __future__ import annotations

import threading
from dataclasses import dataclass

from .artifacts import ArtifactEncoding
from .contracts import ErrorEnvelope, ToolAttemptState, ToolExecutionDisposition
from .generated_digests import create_with_digests
from .measurements import BudgetMeasurement, MeasuredBudgetVector, MeasurementProvenance, MeasurementSourceKind
from .tools.descriptors import canonical_tool_sha256
from .tools.execution_context import ToolExecutionContextError, ToolExecutionCancelled
from .tools.tool_attempt_records import ToolBackendOutcome
from .tools.web import WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF, WebToolExecutionBackend
from ..search import _claim_v2_web_search_service, _release_v2_web_search_service
from ..web_open import _claim_v2_web_open_service, _release_v2_web_open_service


@dataclass
class _Subcall:
    kind: str
    target: str
    elapsed_ms: int | None = None
    success: bool | None = None
    error_code: str | None = None
    transfer_payload_bytes: int | None = None
    decompressed_bytes: int | None = None


class CurrentWebMeasurements:
    def __init__(self):
        self._calls = {}
        self._lock = threading.RLock()

    def _begin(self, kind, target):
        with self._lock:
            ref = f"web-subcall:{len(self._calls) + 1}"
            self._calls[ref] = _Subcall(kind, target)
            return ref

    def begin_provider_call(self, provider_ref):
        return self._begin("search_provider", provider_ref)

    def begin_page_get(self, source_identity_ref, redirect_index):
        return self._begin("page_get", f"{source_identity_ref}:{redirect_index}")

    def begin_dns_resolution(self, hostname, port):
        return self._begin("dns", f"{hostname}:{port}")

    def begin_robots_policy(self, normalized_url):
        return self._begin("robots", normalized_url)

    def begin_search_page_get(self, source_identity_ref, request_index):
        return self._begin("search_page_get", f"{source_identity_ref}:{request_index}")

    def _complete(self, ref, *, elapsed_ms, success, error_code,
                  transfer_payload_bytes=None, decompressed_bytes=None):
        with self._lock:
            call = self._calls[ref]
            if call.elapsed_ms is not None:
                raise ToolExecutionContextError("Web subcall completed twice")
            if type(elapsed_ms) is not int or elapsed_ms < 0 or type(success) is not bool:
                raise ToolExecutionContextError("Web subcall measurement is invalid")
            call.elapsed_ms, call.success, call.error_code = elapsed_ms, success, error_code
            call.transfer_payload_bytes, call.decompressed_bytes = transfer_payload_bytes, decompressed_bytes

    def complete_provider_call(self, subcall_ref, **values):
        self._complete(subcall_ref, **values)

    def complete_page_get(self, subcall_ref, **values):
        self._complete(subcall_ref, **values)

    def complete_open_policy_call(self, subcall_ref, **values):
        self._complete(subcall_ref, **values)

    def snapshot(self):
        with self._lock:
            facts = tuple(dict(ref=ref, **vars(call)) for ref, call in self._calls.items())
        elapsed = (BudgetMeasurement.known(sum(item["elapsed_ms"] for item in facts))
                   if all(item["elapsed_ms"] is not None for item in facts) else BudgetMeasurement.unknown())
        usage = MeasuredBudgetVector.known_zero(
            tool_cost_units=len(facts), site_rate_units=len(facts),
            search_queries=sum(item["kind"] in {"search_provider", "search_page_get"} for item in facts),
            page_reads=sum(item["kind"] in {"page_get", "search_page_get"} for item in facts),
        ).model_copy(update={"wall_time_ms": elapsed, "active_time_ms": elapsed})
        return facts, usage


class CurrentWebToolBackend:
    # These methods contain business validation and payload mapping only. They
    # call the same guarded service broker, never the legacy physical dispatcher.
    _execute_search = WebToolExecutionBackend._execute_search
    _execute_open = WebToolExecutionBackend._execute_open
    _failure_spec = WebToolExecutionBackend._failure_spec
    _typed_failure_payload = WebToolExecutionBackend._typed_failure_payload

    def __init__(self, *, runtime, descriptor, search_service=None, open_service=None):
        if descriptor.descriptor_ref not in {WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF}:
            raise ValueError("Current web descriptor is foreign")
        self.descriptor_ref, self._descriptor = descriptor.descriptor_ref, descriptor
        self._runtime_identity_authority = runtime
        self._search_service, self._open_service = search_service, open_service
        self._clock = runtime._clock
        self._pending = {}
        self._pending_specs = {}

    def verify_backend_identity(self, *, descriptor, backend):
        runtime = self._runtime_identity_authority
        return (type(backend) is CurrentWebToolBackend and backend._runtime_identity_authority is runtime
                and runtime._kernel._owns_current_tool_runtime(runtime) is True
                and runtime._backends.get(descriptor.descriptor_ref) is backend
                and backend._descriptor == descriptor)

    def _verify_dispatch_capability(self, context):
        runtime = self._runtime_identity_authority
        active = runtime._active.get((context.execution_id, context.attempt_ref))
        if active is None or not runtime.authorizes_context(self, active[1], context):
            raise ToolExecutionContextError("Current web service lacks its exact active dispatch")

    def execute(self, request, *, context):
        context.assert_request(request)
        self._verify_dispatch_capability(context)
        context.raise_if_cancelled()
        recorder = CurrentWebMeasurements()
        self._pending[(request.execution_id, request.attempt_ref)] = recorder
        try:
            method = self._execute_search if self.descriptor_ref == WEB_SEARCH_DESCRIPTOR_REF else self._execute_open
            spec = method(request, recorder=recorder, control=context.execution_control(), _dispatch_capability=context)
        except ToolExecutionCancelled:
            spec = self._failure_spec(request, code=ToolExecutionCancelled.code, state=ToolAttemptState.CANCELLED)
        except Exception:
            # Workers may still complete their recorder after the deadline. Keep
            # that observation object and do not convert the call to known zero.
            self._pending_specs[(request.execution_id, request.attempt_ref)] = self._failure_spec(
                request, code="llm.web.worker_outcome_unavailable")
            raise
        self._pending_specs[(request.execution_id, request.attempt_ref)] = spec
        return self._outcome(request, recorder, spec)

    def _outcome(self, request, recorder, spec):
        facts, usage = recorder.snapshot()
        unresolved = bool(usage.unknown_dimensions())
        now = self._clock()
        digest = canonical_tool_sha256([request.request_sha256, facts, spec])
        receipt = f"current-web-observation:{digest}"
        provenance = create_with_digests(
            MeasurementProvenance, digest_fields=("provenance_sha256",),
            authority_ref=self._descriptor.origin.execution_authority_ref,
            source_kind=MeasurementSourceKind.TOOL_RECEIPT, source_receipt_ref=receipt,
            source_receipt_sha256=digest, attempt_ref=request.attempt_ref,
            generation=request.generation, method_ref="current-web-subcall-observation.v1", measured_at_unix_ms=now,
        )
        outcome = ToolBackendOutcome.create(
            attempt_ref=request.attempt_ref, result_ref=f"current-web-result:{digest}",
            state=spec["state"], disposition=(ToolExecutionDisposition.EXECUTED_NO_EFFECT if facts else ToolExecutionDisposition.NOT_EXECUTED),
            executed=bool(facts), effect=False, outcome_known=True,
            retryable=spec["retryable"], retry_after_unix_ms=spec["retry_after_unix_ms"],
            receipt_ref=receipt if facts else None,
            measurement_responsibility_receipt_ref=receipt if unresolved else None,
            payload=spec["payload"], media_type="application/json", encoding=ArtifactEncoding.CANONICAL_JSON,
            cumulative_usage=usage, measurement_provenance=(provenance,), completed_at_unix_ms=now,
            error=(ErrorEnvelope(code=spec["error_code"], message="Managed web request failed", retryable=spec["retryable"], details={}) if spec["error_code"] else None),
        )
        if not unresolved:
            self._pending.pop((request.execution_id, request.attempt_ref), None)
            self._pending_specs.pop((request.execution_id, request.attempt_ref), None)
        return outcome

    def query(self, request, *, context):
        context.assert_request(request)
        return None

    def reconcile(self, request, *, context):
        context.assert_request(request)
        key = (request.execution_id, request.attempt_ref)
        recorder, spec = self._pending.get(key), self._pending_specs.get(key)
        if recorder is None or spec is None or recorder.snapshot()[1].unknown_dimensions():
            return None
        return self._outcome(request, recorder, spec)


def current_web_authority_can_claim(authority, *, service, kind):
    from .task_runtime_tools import CurrentTaskToolRuntime
    if type(authority) is not CurrentTaskToolRuntime or authority._kernel._owns_current_tool_runtime(authority) is not True:
        return False
    ref = WEB_SEARCH_DESCRIPTOR_REF if kind == "search" else WEB_OPEN_DESCRIPTOR_REF
    backend = authority._backends.get(ref)
    return (type(backend) is CurrentWebToolBackend and backend._runtime_identity_authority is authority
            and (backend._search_service if kind == "search" else backend._open_service) is service)


def current_web_authority_can_invoke(authority, *, service, backend, dispatch_capability, kind):
    if not current_web_authority_can_claim(authority, service=service, kind=kind):
        return False
    active = authority._active.get((dispatch_capability.execution_id, dispatch_capability.attempt_ref))
    return active is not None and authority.authorizes_context(backend, active[1], dispatch_capability)


def bind_current_web_services(*, runtime, descriptors, search_service, open_service):
    """Called by kernel assembly after it owns runtime; consumes fresh services."""
    refs = {item.descriptor_ref: item for item in descriptors}
    pair = {WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF}
    if not pair <= refs.keys() or any(ref in runtime._backends for ref in pair):
        raise ToolExecutionContextError("Current web composition requires one fresh atomic pair")
    runtime._backends.update({
        ref: CurrentWebToolBackend(runtime=runtime, descriptor=refs[ref], search_service=search_service, open_service=open_service)
        for ref in pair
    })
    try:
        _claim_v2_web_search_service(search_service, runtime)
        try:
            _claim_v2_web_open_service(open_service, runtime)
        except BaseException:
            _release_v2_web_search_service(search_service, runtime)
            raise
        for ref in pair:
            runtime._authorities[refs[ref].origin.execution_authority_ref] = runtime._backends[ref]
    except BaseException:
        for ref in pair:
            runtime._backends.pop(ref, None)
        raise


def release_current_web_services(runtime):
    search = runtime._backends.get(WEB_SEARCH_DESCRIPTOR_REF)
    opened = runtime._backends.get(WEB_OPEN_DESCRIPTOR_REF)
    if type(search) is CurrentWebToolBackend and type(opened) is CurrentWebToolBackend:
        if search._pending or opened._pending:
            raise ToolExecutionContextError("Web services retain unresolved physical observations")
        _release_v2_web_search_service(search._search_service, runtime)
        _release_v2_web_open_service(opened._open_service, runtime)
