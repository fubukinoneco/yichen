"""Approved drawing in a direct Workbench chat; the Furnace owns Codex CLI."""

from contextvars import ContextVar
from dataclasses import dataclass, field
from functools import lru_cache
from hashlib import sha256
import re
from time import monotonic_ns, time_ns

from core.shared.official_cli_wire import (
    CLI_BRIDGE_SECONDS, CLI_IMAGE_PNG_BYTES, CLI_IMAGE_PNG_HEADER, CLI_IMAGE_PROMPT_BYTES, cli_text_valid,
)

from ..tool_package import ToolPackageManifest, ToolPackageTool, tool_package_digest
from .budget import BudgetLimitVector, ToolAttemptReservationProfile
from .contracts import ErrorEnvelope, _thaw_json_containers, canonical_sha256
from .generated_digests import create_with_digests
from .managed_runtime import ToolPackageRuntimeBinding, ToolPackageRuntimeHandlerBinding, _build_identity_authorities
from .measurements import MeasuredBudgetVector, MeasurementProvenance, MeasurementSourceKind
from .production_config import ManagedNonWebToolBundle
from .tool_artifacts import GenericPackageArtifactAckReceipt
from .tools.generic_package_host import (
    ControllerCanonicalToolArtifactIngestor, GenericPackageBinaryAttachment, GenericPackageHostError,
    GenericPackageTransportResponse, GenericToolPackageHost,
)
from .tools.package_adapter import ToolPackageDescriptorAdapter, ToolPackageExecutionBackend, ToolPackageV2HostResult
from .tools.result_projection import default_tool_output_projection_policy, tool_result_reservation_bytes


_HANDLER = "gpt_image_generate"
_HOST_OP = "host.furnace.submit"
_PACKAGE = "workbench.conversation_gpt_image"
_AUTHORITY = "host:beichen.official-cli-image.v1"
_TOOL_MS = (CLI_BRIDGE_SECONDS + 12) * 1000
_MAX_RESULT = 8 * 1024
_IMAGE_NAME = "gpt-image.png"
_UNKNOWN = "workbench.gpt-image.outcome-unknown"
_NOT_STARTED = "workbench.gpt-image.not-started"
_CANCELLED = "workbench.gpt-image.cancelled"
_UNCONFIGURED = "workbench.gpt-image.codex-unavailable"
_PRE_DISPATCH_CODES = frozenset({
    _NOT_STARTED, _UNCONFIGURED, "external_cli_not_started", "external_cli_disabled", "external_cli_not_installed",
    "external_cli_invalid_prompt", "external_cli_invalid_image_prompt", "external_cli_busy", "external_cli_isolation_unavailable",
    "external_cli_settings_unavailable",
})
_SCHEMA = {"type": "object", "properties": {"prompt": {"type": "string", "minLength": 1,
    "maxLength": CLI_IMAGE_PROMPT_BYTES}}, "required": ["prompt"], "additionalProperties": False}


@lru_cache(maxsize=1)
def _declaration():
    tool = ToolPackageTool(name=_HANDLER, version="1.0.0", handler_ref=_HANDLER, host_operation=_HOST_OP,
        description=("gpt_image_generate: Draw one original PNG with the owner's configured Codex CLI, only for a user "
                     "request to create an image. Send only the drawing prompt (up to 4096 UTF-8 bytes); no file paths, "
                     "existing assets, credentials or conversation transcript. Requires approval. A verified image is "
                     "attached to this conversation. This is not a chart tool; do not retry an unconfirmed call."),
        argument_schema=_SCHEMA, required_capabilities=["tool_calling"],
        max_calls_per_step=1, timeout_ms=_TOOL_MS, max_result_bytes=_MAX_RESULT)
    manifest = ToolPackageManifest.model_construct(package_id=_PACKAGE, package_version=1, package_digest="0" * 64,
        owner_module="conversation.framework", tools=[tool])
    manifest = ToolPackageManifest.model_validate({**manifest.model_dump(), "package_digest": tool_package_digest(manifest)})
    binding = ToolPackageRuntimeBinding.create(
        binding_ref="binding:conversation.gpt-image.v1", package_id=manifest.package_id,
        package_version=manifest.package_version, package_digest=manifest.package_digest,
        host_authority_ref=_AUTHORITY, permission_authority_ref="permission:conversation.gpt-image.v1",
        permission_refs=("permission:conversation.gpt-image.generate.v1",),
        authorization_policy_ref="policy:conversation.direct-local-approved-gpt-image.v1",
        sandbox_policy_ref="policy:beichen.official-cli-isolated.v1", network_policy_ref="policy:beichen.official-cli-vendor.v1",
        handler_bindings=(ToolPackageRuntimeHandlerBinding(handler_ref=_HANDLER, host_operation=_HOST_OP),),
        v2_attempt_protocol=True, request_bound_control=True, stable_idempotency=True,
        measured_usage=True, measurement_provenance=True, canonical_binary_ingest=True,
        artifact_commit_ack=True, caller_identity_binding=True, checked_at_unix_ms=0,
    )
    (descriptor,) = ToolPackageDescriptorAdapter().adapt(manifest, binding.descriptor_binding())
    return manifest, binding, descriptor


def gpt_image_ref(descriptor_ref):
    return (type(descriptor_ref) is str and descriptor_ref.startswith("tool-package:")
            and descriptor_ref == _declaration()[2].descriptor_ref)


def gpt_image_descriptor(descriptor):
    return gpt_image_ref(descriptor.descriptor_ref) and descriptor == _declaration()[2]


def _valid_args(arguments):
    return (type(arguments) is dict and arguments.keys() == {"prompt"}
            and cli_text_valid(arguments["prompt"], CLI_IMAGE_PROMPT_BYTES))


def gpt_image_policy(arguments):
    from core.conversation_framework.contracts import ToolCapability

    if not _valid_args(arguments):
        return ToolCapability("denied")
    return ToolCapability("approvable", custom="user_approval", requires_human_approval=True,
        preview={"operation": _HANDLER, "destination": "Codex CLI (ChatGPT)", "prompt": arguments["prompt"]},
        effect_revision=_declaration()[0].package_digest, review_risk="high", review_risk_reason="external_image_generation")


def create_gpt_image_bundle(transport):
    manifest, binding, descriptor = _declaration()
    ref = descriptor.descriptor_ref
    host = GenericToolPackageHost(manifest=manifest, binding=binding, transport=transport,
        artifact_ingestor=ControllerCanonicalToolArtifactIngestor())
    backends = {ref: ToolPackageExecutionBackend(descriptor=descriptor, host=host)}
    # The owned source, canonical commit and chat copy have the same bounded bytes.
    binary = 3 * CLI_IMAGE_PNG_BYTES
    reservation = BudgetLimitVector.from_overrides(wall_time_ms=_TOOL_MS, active_time_ms=_TOOL_MS,
        tool_cost_units=1, step_working_set_bytes=binary + _MAX_RESULT,
        **tool_result_reservation_bytes(canonical_max_bytes=_MAX_RESULT, policy=default_tool_output_projection_policy(),
            backend_artifact_max_bytes=binary, backend_database_write_max_bytes=binary + _MAX_RESULT))
    profile = ToolAttemptReservationProfile.create(profile_ref="attempt-profile:conversation.gpt-image.v1",
        descriptor_ref=ref, descriptor_sha256=descriptor.descriptor_sha256, cost_class_ref=descriptor.cost_class_ref,
        rate_scope_ref=descriptor.rate_scope_ref, retry_policy_ref=descriptor.retry_policy_ref,
        timeout_ms=descriptor.timeout_ms, reservation=reservation)
    return ManagedNonWebToolBundle(descriptors=(descriptor,), backends=backends,
        backend_identity_authorities=_build_identity_authorities({ref: descriptor}, backends),
        attempt_reservation_profiles=(profile,))


@dataclass(slots=True)
class _Dispatch:
    binding: object
    execution_id: str
    turn_id: str
    descriptor_ref: str
    args_sha256: str
    furnace_generation: int
    current: object = field(repr=False)
    used: bool = False
    delivery: tuple | None = field(default=None, repr=False)


_current: ContextVar[_Dispatch | None] = ContextVar("approved_gpt_image_dispatch", default=None)


def run_gpt_image_effect(effect, turn, call, *, record, authorize_dispatch, current):
    from .agent_runtime.contracts import InteractiveBinding, valid_object_id

    binding = turn.binding
    snapshot = turn.spec.furnace_snapshot
    token = _current.set(None)

    def authorize():
        if (_current.get() is not None or type(binding) is not InteractiveBinding or binding.child is not None
                or not valid_object_id(turn.turn_id) or call.descriptor_ref not in binding.tool_refs
                or not gpt_image_ref(call.descriptor_ref) or not _valid_args(call.arguments)
                or snapshot is None or snapshot.kind != "interactive" or snapshot.parent_id != binding.conversation_id
                or authorize_dispatch() is not True):
            return False
        _current.set(_Dispatch(binding, turn.execution_id, turn.turn_id, call.descriptor_ref,
            canonical_sha256(call.arguments), snapshot.generation, current))
        return True

    try:
        return effect(turn, call, record=record, authorize_dispatch=authorize)
    finally:
        _current.reset(token)


def _control(control):
    return (control.execution_id, control.generation, control.step_id, control.attempt_ref,
            control.request_sha256, control.current_owner_epoch)


class GptImageTransport:
    def __init__(self, furnace, *, scope, publish):
        self._furnace, self._scope, self._publish = furnace, scope, publish

    def _live(self, dispatch, control, expected=None):
        if control.is_cancelled() or dispatch.current() is not True:
            return None
        try:
            scope = self._scope(dispatch.binding, dispatch.turn_id, dispatch.descriptor_ref)
        except (OSError, RuntimeError, ValueError):
            return None
        return scope if expected is None or scope == expected else None

    def invoke(self, request, *, control):
        from .furnace_client import FurnaceTransportError

        manifest, _, _ = _declaration()
        identity = _control(control)
        if (identity != (request.execution_id, request.generation, request.step_id, request.attempt_ref,
                request.controller_request_sha256, request.current_owner_epoch)
                or request.current_owner_epoch is None or not request.execution_id.startswith("interactive-")
                or (request.package_id, request.package_version, request.package_digest, request.host_operation,
                    request.handler_ref) != (_PACKAGE, manifest.package_version, manifest.package_digest, _HOST_OP, _HANDLER)):
            raise GenericPackageHostError("drawing controller binding differs")
        if request.operation != "execute":
            return None  # Never launch another Codex invocation to recover an observation.
        dispatch = _current.get()
        args = _thaw_json_containers(request.arguments)
        if (dispatch is None or dispatch.used or dispatch.execution_id != request.execution_id
                or not _valid_args(args) or canonical_sha256(args) != dispatch.args_sha256):
            raise GenericPackageHostError("drawing has no exact approved dispatch")
        dispatch.used = True
        started = monotonic_ns()
        scope = self._live(dispatch, control)
        if scope is None:
            return _outcome(request, _NOT_STARTED, started=started)
        drawing_id = canonical_sha256(["approved-gpt-image.v1", list(identity), request.idempotency_key])[:32]

        def current():
            return self._live(dispatch, control, scope) is not None

        try:
            snapshot = self._furnace.bind_cli_image(scope_id="image-" + drawing_id, parent_id=scope["conversation_id"],
                furnace_generation=dispatch.furnace_generation)
        except FurnaceTransportError as error:
            return _outcome(request, _UNCONFIGURED if error.code == "furnace.cli_unavailable" else _NOT_STARTED,
                            started=started)
        try:
            result = self._furnace.run_cli_image(snapshot, request.attempt_ref, args["prompt"], current=current)
        finally:
            self._furnace.release(snapshot)
        if result.state != "completed":
            code = (_CANCELLED if result.state == "cancelled" else result.code if result.state == "failed"
                    and type(result.code) is str and re.fullmatch(r"external_cli_[a-z_]{1,45}", result.code) else _UNKNOWN)
            return _outcome(request, code, started=started)
        png = result.png
        if (type(png) is not bytes or not 33 <= len(png) <= CLI_IMAGE_PNG_BYTES
                or not png.startswith(CLI_IMAGE_PNG_HEADER)):
            return _outcome(request, _UNKNOWN, started=started)
        if not current():
            return _outcome(request, _CANCELLED, started=started)
        blob = GenericPackageBinaryAttachment(drawing_id, "image/png", sha256(png).hexdigest(), png)
        # GenericToolPackageHost ingests and acknowledges synchronously on the same effect worker.
        # Do not keep uncommitted drawings in a second store or publish from an observation path.
        dispatch.delivery = (identity, scope, request.request_sha256, request.idempotency_key, blob)
        return _outcome(request, None, started=started, blob=blob)

    def acknowledge_artifacts(self, ack, *, control):
        dispatch = _current.get()
        if dispatch is None or dispatch.delivery is None or not dispatch.used:
            raise GenericPackageHostError("drawing has no current artifact proof")
        identity, scope, transport_sha, idempotency_key, blob = dispatch.delivery
        dispatch.delivery = None
        if (identity != _control(control) or ack.handler_ref != _HANDLER or ack.attempt_ref != control.attempt_ref
                or ack.transport_request_sha256 != transport_sha or ack.idempotency_key != idempotency_key
                or len(ack.commits) != 1 or self._live(dispatch, control, scope) is None):
            raise GenericPackageHostError("drawing acknowledgement is not current")
        proof, = ack.commits
        if ((proof.attachment_ref, proof.source_media_type, proof.source_size_bytes, proof.source_sha256)
                != (blob.attachment_ref, blob.media_type, len(blob.data), blob.sha256)):
            raise GenericPackageHostError("drawing acknowledgement does not match the verified image")
        self._publish(dispatch.binding, dispatch.turn_id, dispatch.descriptor_ref, proof, _IMAGE_NAME, blob.data)
        return GenericPackageArtifactAckReceipt.create(ack_sha256=ack.ack_sha256, attempt_ref=ack.attempt_ref,
            receipt_ref="gpt-image-ack-" + blob.attachment_ref, acknowledged=True)


def _outcome(request, code, *, started, blob=None):
    success, unknown = code is None, code == _UNKNOWN
    executed = None if unknown else code not in _PRE_DISPATCH_CODES
    effect = None if unknown else success
    result = {"status": "completed" if success else "unknown" if unknown else "cancelled" if code == _CANCELLED else "failed"}
    if success:
        result.update(media_type=blob.media_type, image_sha256=blob.sha256, image_bytes=len(blob.data))
    else:
        result["code"] = code
    now = time_ns() // 1_000_000
    elapsed = min(_TOOL_MS, (monotonic_ns() - started) // 1_000_000)
    digest = canonical_sha256([request.request_sha256, result])
    receipt = "gpt-image-receipt-" + digest[:32]
    provenance = create_with_digests(MeasurementProvenance, digest_fields=("provenance_sha256",),
        authority_ref=_AUTHORITY, source_kind=MeasurementSourceKind.PACKAGE_HOST_RECEIPT,
        source_receipt_ref=receipt, source_receipt_sha256=digest, attempt_ref=request.attempt_ref,
        generation=request.generation, method_ref="workbench-gpt-image-furnace-receipt.v1", measured_at_unix_ms=now)
    host = ToolPackageV2HostResult(attempt_ref=request.attempt_ref, result_ref="gpt-image-result-" + request.attempt_ref,
        status="outcome_unknown" if unknown else "succeeded" if success else "cancelled" if code == _CANCELLED else "failed",
        disposition="applied" if success else code, executed=executed, effect=effect,
        effect_ref="gpt-image-" + blob.attachment_ref if success else None, outcome_known=not unknown, retryable=False,
        receipt_ref=receipt, responsibility_receipt_ref=receipt if unknown else None,
        measurement_responsibility_receipt_ref=receipt if unknown else None, result=result,
        cumulative_usage=MeasuredBudgetVector.unknown_all() if unknown else MeasuredBudgetVector.known_zero(
            tool_cost_units=int(executed), wall_time_ms=elapsed, active_time_ms=elapsed,
            artifact_bytes=len(blob.data) if blob is not None else 0),
        measurement_provenance=(provenance,), completed_at_unix_ms=now,
        error=None if success else ErrorEnvelope(code=code, message="Drawing did not return a confirmed image.",
            retryable=False, cause_ref=receipt))
    return GenericPackageTransportResponse(result=host, attachments=(blob,) if blob is not None else ())
