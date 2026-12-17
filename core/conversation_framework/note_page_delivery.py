"""Return an authorized note page through Workbench's existing inline artifact port."""

from collections.abc import Callable
from dataclasses import dataclass
from hashlib import sha256
from time import monotonic_ns, time_ns

from core.yichen_llm_workbench.tool_package import ToolPackageManifest, ToolPackageTool, tool_package_digest
from core.yichen_llm_workbench.v2.budget import BudgetLimitVector, ToolAttemptReservationProfile
from core.yichen_llm_workbench.v2.contracts import ErrorEnvelope, _thaw_json_containers, canonical_sha256
from core.yichen_llm_workbench.v2.generated_digests import create_with_digests
from core.yichen_llm_workbench.v2.managed_runtime import (
    ToolPackageRuntimeBinding, ToolPackageRuntimeHandlerBinding, _build_identity_authorities,
)
from core.yichen_llm_workbench.v2.measurements import MeasuredBudgetVector, MeasurementProvenance, MeasurementSourceKind
from core.yichen_llm_workbench.v2.production_config import ManagedNonWebToolBundle
from core.yichen_llm_workbench.v2.tool_artifacts import GenericPackageArtifactAckReceipt
from core.yichen_llm_workbench.v2.tools.execution_context import ToolExecutionCancelled
from core.yichen_llm_workbench.v2.tools.generic_package_host import (
    ControllerCanonicalToolArtifactIngestor, GenericPackageBinaryAttachment, GenericPackageHostError,
    GenericPackageTransportResponse, GenericToolPackageHost,
)
from core.yichen_llm_workbench.v2.tools.package_adapter import ToolPackageDescriptorAdapter, ToolPackageExecutionBackend, ToolPackageV2HostResult
from core.yichen_llm_workbench.v2.tools.result_projection import default_tool_output_projection_policy, tool_result_reservation_bytes

from .contracts import FrameworkError


NOTE_PAGE_TIMEOUT_MS = 120_000
MAX_NOTE_PAGE_IMAGE_BYTES = 16 * 1024 * 1024
_RESULT_BYTES = 4096
_PACKAGE = "workbench.note_pages"
_HANDLER = "conversation.notes.read_page"
_AUTHORITY = "host:conversation.note-pages.v1"
_UNAVAILABLE = "conversation.framework.note_page_not_delivered"
_CANCELLED = "conversation.framework.engineering_cancelled"


@dataclass(frozen=True, slots=True)
class NoteInlinePage:
    payload: dict
    png: bytes
    assert_current: Callable[[], None]


def declare_note_page(spec):
    tool = ToolPackageTool(name=spec.action, version="1.0.0", description=spec.description,
        argument_schema=spec.schema, handler_ref=_HANDLER, host_operation=_HANDLER, max_calls_per_step=1,
        timeout_ms=spec.timeout_ms, max_result_bytes=_RESULT_BYTES, required_capabilities=["tool_calling"])
    manifest = ToolPackageManifest.model_construct(package_id=_PACKAGE, package_version=1, package_digest="0" * 64,
        owner_module="conversation.framework", tools=[tool])
    manifest = ToolPackageManifest.model_validate({**manifest.model_dump(), "package_digest": tool_package_digest(manifest)})
    binding = ToolPackageRuntimeBinding.create(
        binding_ref="binding:conversation.note-pages.v1", package_id=manifest.package_id,
        package_version=manifest.package_version, package_digest=manifest.package_digest,
        host_authority_ref=_AUTHORITY, permission_authority_ref="permission:conversation.note-pages.v1",
        permission_refs=("permission:conversation.note-pages.read.v1",),
        authorization_policy_ref="conversation.framework.approval.v1",
        sandbox_policy_ref="conversation.engineering.exact-file-authority.v1", network_policy_ref="workbench.network.offline.v1",
        handler_bindings=(ToolPackageRuntimeHandlerBinding(handler_ref=_HANDLER, host_operation=_HANDLER),),
        v2_attempt_protocol=True, request_bound_control=True, stable_idempotency=True,
        measured_usage=True, measurement_provenance=True, canonical_binary_ingest=True,
        artifact_commit_ack=True, caller_identity_binding=True, checked_at_unix_ms=0,
    )
    (descriptor,) = ToolPackageDescriptorAdapter().adapt(manifest, binding.descriptor_binding())
    return manifest, binding, descriptor


def create_note_page_bundle(declaration, execute_effect):
    manifest, binding, descriptor = declaration
    key = descriptor.descriptor_ref
    host = GenericToolPackageHost(manifest=manifest, binding=binding,
        transport=_NotePageTransport(key, execute_effect), artifact_ingestor=ControllerCanonicalToolArtifactIngestor())
    backends = {key: ToolPackageExecutionBackend(descriptor=descriptor, host=host)}
    return ManagedNonWebToolBundle(descriptors=(descriptor,), backends=backends,
        backend_identity_authorities=_build_identity_authorities({key: descriptor}, backends),
        attempt_reservation_profiles=(ToolAttemptReservationProfile.create(profile_ref="attempt-profile:conversation-note-page.v1",
            descriptor_ref=key, descriptor_sha256=descriptor.descriptor_sha256, cost_class_ref=descriptor.cost_class_ref,
            rate_scope_ref=descriptor.rate_scope_ref, retry_policy_ref=descriptor.retry_policy_ref,
            timeout_ms=descriptor.timeout_ms, reservation=BudgetLimitVector.from_overrides(wall_time_ms=descriptor.timeout_ms,
                active_time_ms=descriptor.timeout_ms, tool_cost_units=1, step_working_set_bytes=MAX_NOTE_PAGE_IMAGE_BYTES + _RESULT_BYTES,
                **tool_result_reservation_bytes(canonical_max_bytes=_RESULT_BYTES, policy=default_tool_output_projection_policy(),
                    backend_artifact_max_bytes=MAX_NOTE_PAGE_IMAGE_BYTES))),))


@dataclass(slots=True)
class _Attempt:
    identity: tuple
    proof: tuple[str, str, str] | None = None
    assert_current: Callable[[], None] | None = None


class _NotePageTransport:
    def __init__(self, descriptor_ref, execute_effect):
        self._ref = descriptor_ref
        self._execute = execute_effect

    def _dispatch(self):
        from .engineering_tools import _authorized

        dispatch = _authorized.get()
        return dispatch if dispatch is not None and dispatch.descriptor_ref == self._ref else None

    def invoke(self, request, *, control):
        if request.operation != "execute":
            return None  # Reconciliation never re-reads the source or re-sends its pixels.
        started = monotonic_ns()
        dispatch = self._dispatch()
        identity = _identity(control)
        args = _thaw_json_containers(request.arguments)
        if (dispatch is None or dispatch.note_page_attempt is not None or not request.current_owner_epoch
                or dispatch.execution_id != request.execution_id or not request.execution_id.startswith("interactive-")
                or identity != (request.execution_id, request.generation, request.step_id, request.attempt_ref,
                                request.controller_request_sha256, request.current_owner_epoch)
                or canonical_sha256(args) != dispatch.arguments_sha256):
            return _outcome(request, {}, started, code=_UNAVAILABLE)

        attempt = dispatch.note_page_attempt = _Attempt(identity)
        try:
            control.raise_if_cancelled()
            page = self._execute(dispatch.binding, turn_id=dispatch.turn_id, ref=self._ref,
                arguments=args, plan=dispatch.plan, approved_mode=dispatch.approve_mode,
                effect_id=request.idempotency_key, is_cancelled=control.is_cancelled,
                approval_revision=dispatch.approval_revision, risk_revision=dispatch.risk_revision,
                sequence_revision=dispatch.sequence_revision)
            control.checkpoint_deadline()
            control.raise_if_cancelled()
        except FrameworkError as error:
            return _outcome(request, {}, started, code=error.code)
        except ToolExecutionCancelled:
            return _outcome(request, {}, started, code=_CANCELLED)
        if type(page) is not NoteInlinePage:
            return _outcome(request, {}, started, code=_UNAVAILABLE)

        ref = canonical_sha256([_PACKAGE, list(identity), request.idempotency_key])[:32]
        artifact = GenericPackageBinaryAttachment(ref, "image/png", sha256(page.png).hexdigest(), page.png)
        attempt.proof = (ref, artifact.media_type, artifact.sha256)
        attempt.assert_current = page.assert_current
        return _outcome(request, {**page.payload, "inline_attachment_refs": [ref]}, started, artifacts=(artifact,))

    def acknowledge_artifacts(self, ack, *, control):
        dispatch = self._dispatch()
        attempt = None if dispatch is None else dispatch.note_page_attempt
        if (attempt is None or attempt.identity != _identity(control) or ack.handler_ref != _HANDLER
                or ack.attempt_ref != control.attempt_ref or len(ack.commits) != 1 or attempt.proof is None):
            raise GenericPackageHostError("note page artifact has no authorized attempt witness")
        (proof,) = ack.commits
        expected, attempt.proof = attempt.proof, None
        current, attempt.assert_current = attempt.assert_current, None
        if expected != (proof.attachment_ref, proof.source_media_type, proof.source_sha256):
            raise GenericPackageHostError("note page artifact differs from the authorized pixels")
        control.checkpoint_deadline()
        control.raise_if_cancelled()
        current()
        return GenericPackageArtifactAckReceipt.create(ack_sha256=ack.ack_sha256, attempt_ref=ack.attempt_ref,
            receipt_ref="note-page-ack-" + proof.proof_sha256[:32], acknowledged=True)


def _identity(control):
    return (control.execution_id, control.generation, control.step_id, control.attempt_ref,
            control.request_sha256, control.current_owner_epoch)


def _outcome(request, payload, started, *, code=None, artifacts=()):
    elapsed = min(NOTE_PAGE_TIMEOUT_MS, (monotonic_ns() - started) // 1_000_000)
    receipt = "note-page-receipt-" + canonical_sha256([request.controller_request_sha256, request.attempt_ref])[:32]
    now = time_ns() // 1_000_000
    provenance = create_with_digests(MeasurementProvenance, digest_fields=("provenance_sha256",),
        authority_ref=_AUTHORITY, source_kind=MeasurementSourceKind.PACKAGE_HOST_RECEIPT,
        source_receipt_ref=receipt, source_receipt_sha256=canonical_sha256([payload, code]), attempt_ref=request.attempt_ref,
        generation=request.generation, method_ref="workbench-note-page-receipt.v1", measured_at_unix_ms=now)
    success = code is None
    result = ToolPackageV2HostResult(attempt_ref=request.attempt_ref, result_ref="note-page-" + request.attempt_ref,
        status="succeeded" if success else "failed", disposition="applied" if success else code,
        executed=success, effect=False, outcome_known=True, retryable=False, result=payload, receipt_ref=receipt,
        cumulative_usage=MeasuredBudgetVector.known_zero(tool_cost_units=int(success), wall_time_ms=elapsed, active_time_ms=elapsed),
        measurement_provenance=(provenance,), completed_at_unix_ms=now,
        error=None if success else ErrorEnvelope(code=code, message="The note page image could not be delivered.",
                                                  retryable=False, cause_ref=receipt))
    return GenericPackageTransportResponse(result=result, attachments=artifacts)
