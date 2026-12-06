"""Request-bound Workbench Tool Package for the fixed external Sequence exports."""

from __future__ import annotations

from base64 import b64decode
from contextvars import ContextVar
from dataclasses import dataclass
from functools import lru_cache
import re
from threading import Lock
from time import monotonic, sleep, time_ns
from weakref import ref

from jsonschema import Draft202012Validator

from core.shared.data_chart_design_schema import design_input_schema
from core.shared.sequence_external_contract import (
    CHART_DESIGN_ID, CHART_DESIGN_VERSION, MAX_SEQUENCE_CHUNK_BYTES, MAX_SEQUENCE_IMAGE_BYTES,
    MAX_SEQUENCE_INPUT_BYTES, MAX_SEQUENCE_RESULT_BYTES, MEDIA_PLAN_ID, MEDIA_PLAN_VERSION,
    SEQUENCE_HOST_OPERATION, SEQUENCE_HOST_ROUTE, media_plan_input_schema,
)

from ..sidecar_protocol import SidecarHostGatewayError
from ..tool_package import ToolPackageManifest, ToolPackageTool, tool_package_digest
from .budget import BudgetLimitVector, ToolAttemptReservationProfile
from .contracts import ErrorEnvelope, _thaw_json_containers, canonical_json_bytes, canonical_sha256
from .generated_digests import create_with_digests
from .managed_runtime import (
    ToolPackageRuntimeBinding, ToolPackageRuntimeHandlerBinding, _build_identity_authorities,
)
from .measurements import MeasuredBudgetVector, MeasurementProvenance, MeasurementSourceKind
from .production_config import ManagedNonWebToolBundle
from .tool_artifacts import GenericPackageArtifactAckReceipt
from .tools.generic_package_host import (
    ControllerCanonicalToolArtifactIngestor, GenericPackageBinaryAttachment, GenericPackageHostError,
    GenericPackageTransportResponse, GenericToolPackageHost,
)
from .tools.package_adapter import (
    ToolPackageDescriptorAdapter, ToolPackageExecutionBackend, ToolPackageV2HostResult,
)
from .tools.result_projection import default_tool_output_projection_policy, tool_result_reservation_bytes


_PACKAGE_ID = "workbench.sequence_external"
_AUTHORITY = "host:beichen.sequence.workbench-external.v1"
_PENDING = frozenset({"accepted", "running"})
_NOT_ADMITTED = frozenset({"unavailable", "busy", "rejected"})
_SCOPE_FIELDS = frozenset({
    "owner_person_id", "subject_id", "workspace_id", "identity_epoch",
    "project_id", "conversation_id", "owner_epoch",
})
_MAX_OBSERVED = 64
_MAX_OBSERVED_BYTES = 32 * 1024 * 1024
_OBSERVATION_SECONDS = 300
_HOST_TIMEOUT_MS = 3_500
_TOOL_TIMEOUT_MS = 155_000
_TOOL_RESULT_BYTES = 256 * 1024
_HEX32 = re.compile(r"[a-f0-9]{32}")
_HEX64 = re.compile(r"[a-f0-9]{64}")
_PNG_NAME = re.compile(r"[a-z][a-z0-9_-]{0,79}\.png")
_EXPORTS = {
    "sequence_external.chart_design": (
        CHART_DESIGN_ID, CHART_DESIGN_VERSION, design_input_schema, "owned_chart",
        "Design a data chart with the installed Beichen chart workflow. Use its navigate, select, and submit stages. A completed render returns a PNG owned by this conversation.",
    ),
    "sequence_external.read_media_plan": (
        MEDIA_PLAN_ID, MEDIA_PLAN_VERSION, media_plan_input_schema, "read_plan",
        "Read the installed media-reading plan for a specified purpose. This returns instructions only, not media, a transcript, or authority to execute other tools.",
    ),
}


@lru_cache(maxsize=1)
def _declaration():
    release = {}
    tools = []
    for handler, (protocol_id, version, schema_factory, effect, description) in _EXPORTS.items():
        schema = schema_factory()
        release[handler] = (protocol_id, version, schema, effect)
        tools.append(ToolPackageTool(
            name=handler.replace(".", "_"), version=version, description=description,
            argument_schema=schema, handler_ref=handler, host_operation=SEQUENCE_HOST_OPERATION,
            max_calls_per_step=1, timeout_ms=_TOOL_TIMEOUT_MS, max_result_bytes=_TOOL_RESULT_BYTES,
            required_capabilities=["tool_calling"],
        ))
    manifest = ToolPackageManifest.model_construct(
        package_id=_PACKAGE_ID, package_version=1, package_digest="0" * 64,
        owner_module="beichen.sequence", tools=tools,
    )
    manifest = ToolPackageManifest.model_validate({
        **manifest.model_dump(), "package_digest": tool_package_digest(manifest),
    })
    binding = ToolPackageRuntimeBinding.create(
        binding_ref="binding:beichen.sequence.workbench-external.v1",
        package_id=_PACKAGE_ID, package_version=manifest.package_version, package_digest=manifest.package_digest,
        host_authority_ref=_AUTHORITY, permission_authority_ref="permission:sequence.workbench-external.v1",
        permission_refs=("permission:sequence.workbench-external.invoke.v1",),
        authorization_policy_ref="policy:sequence.exact-conversation-and-release.v1",
        sandbox_policy_ref="policy:sequence.fixed-owner-graph.v1",
        network_policy_ref="policy:sequence.no-network.v1",
        handler_bindings=tuple(ToolPackageRuntimeHandlerBinding(
            handler_ref=handler, host_operation=SEQUENCE_HOST_OPERATION,
        ) for handler in sorted(_EXPORTS)),
        v2_attempt_protocol=True, request_bound_control=True, stable_idempotency=True,
        measured_usage=True, measurement_provenance=True, canonical_binary_ingest=True,
        artifact_commit_ack=True, caller_identity_binding=True, checked_at_unix_ms=0,
    )
    descriptors = ToolPackageDescriptorAdapter().adapt(manifest, binding.descriptor_binding())
    return manifest, binding, {item.descriptor_ref: item for item in descriptors}, release


def is_sequence_tool_ref(descriptor_ref: str) -> bool:
    return descriptor_ref.startswith("tool-package:") and descriptor_ref in _declaration()[2]


def sequence_descriptor(descriptor) -> bool:
    return is_sequence_tool_ref(descriptor.descriptor_ref) and _declaration()[2][descriptor.descriptor_ref] == descriptor


def is_sequence_chart_ref(descriptor_ref: str) -> bool:
    return (is_sequence_tool_ref(descriptor_ref) and
            _declaration()[2][descriptor_ref].origin.package_handler_ref == "sequence_external.chart_design")


def sequence_policy(descriptor_ref: str, arguments: dict, *, preference: dict):
    from core.conversation_framework.contracts import ToolCapability

    if not is_sequence_tool_ref(descriptor_ref):
        return None
    manifest, _, descriptors, release = _declaration()
    handler = descriptors[descriptor_ref].origin.package_handler_ref
    protocol_id, _, schema, effect = release[handler]
    if (preference["enabled"] is not True or type(arguments) is not dict
            or len(canonical_json_bytes(arguments)) > MAX_SEQUENCE_INPUT_BYTES
            or not Draft202012Validator(schema).is_valid(arguments)):
        return ToolCapability("denied")
    preview = {"operation": protocol_id, "external_effect": effect}
    if effect == "owned_chart":
        request = arguments["request"]
        preview.update({"chart_stage": request["action"], "chart_session": request["session"]})
    return ToolCapability("approvable" if effect == "owned_chart" else "covered",
                          preview=preview, effect_revision=f"{manifest.package_digest}:{preference['revision']}")


def sequence_tool_bundle(transport) -> ManagedNonWebToolBundle:
    manifest, binding, descriptors, _ = _declaration()
    host = GenericToolPackageHost(
        manifest=manifest, binding=binding, transport=transport,
        artifact_ingestor=ControllerCanonicalToolArtifactIngestor(),
    )
    backends = {key: ToolPackageExecutionBackend(descriptor=item, host=host)
                for key, item in descriptors.items()}
    profiles = []
    for key, item in descriptors.items():
        # One source copy and one canonical commit; the framework owns its
        # separate durable publication only after this exact readback.
        binary = 3 * MAX_SEQUENCE_IMAGE_BYTES if is_sequence_chart_ref(key) else 0
        durable = _TOOL_RESULT_BYTES + binary
        profiles.append(ToolAttemptReservationProfile.create(
            profile_ref=f"attempt-profile:sequence.external.v1:{item.origin.package_handler_ref}",
            descriptor_ref=key, descriptor_sha256=item.descriptor_sha256,
            cost_class_ref=item.cost_class_ref, rate_scope_ref=item.rate_scope_ref,
            retry_policy_ref=item.retry_policy_ref, timeout_ms=item.timeout_ms,
            reservation=BudgetLimitVector.from_overrides(
                wall_time_ms=item.timeout_ms, active_time_ms=item.timeout_ms, tool_cost_units=1,
                step_working_set_bytes=durable + _TOOL_RESULT_BYTES,
                **tool_result_reservation_bytes(
                    canonical_max_bytes=_TOOL_RESULT_BYTES, policy=default_tool_output_projection_policy(),
                    backend_artifact_max_bytes=binary,
                    backend_database_write_max_bytes=durable + _TOOL_RESULT_BYTES,
                ),
            ),
        ))
    return ManagedNonWebToolBundle(
        descriptors=tuple(descriptors[key] for key in sorted(descriptors)),
        attempt_reservation_profiles=tuple(sorted(profiles, key=lambda item: item.descriptor_ref)),
        backends=backends, backend_identity_authorities=_build_identity_authorities(descriptors, backends),
    )


@dataclass(frozen=True, slots=True)
class SequenceOffer:
    state: str
    grant_id: str | None = None
    pins: tuple[tuple[str, str], ...] = ()

    @property
    def descriptor_refs(self) -> frozenset[str]:
        return frozenset(ref for ref, _ in self.pins)


@dataclass(frozen=True, slots=True)
class _Dispatch:
    binding: object
    execution_id: str
    handler_ref: str
    arguments_sha256: str
    grant_id: str
    definition_hash: str


_dispatch: ContextVar[_Dispatch | None] = ContextVar("external_sequence_dispatch", default=None)


def run_sequence_effect(effect, turn, call, *, record, authorize_dispatch):
    from .agent_runtime.contracts import InteractiveBinding

    offer = turn.sequence_offer
    descriptor = _declaration()[2].get(call.descriptor_ref)
    if (offer is None or not offer.grant_id or descriptor is None
            or call.descriptor_ref not in offer.descriptor_refs):
        raise GenericPackageHostError("external Sequence was not disclosed to this turn")
    dispatch = _Dispatch(turn.binding, turn.spec.execution_id, descriptor.origin.package_handler_ref,
                         canonical_sha256(call.arguments), offer.grant_id, dict(offer.pins)[call.descriptor_ref])
    mark = _dispatch.set(None)
    issued = False

    def authorize():
        nonlocal issued
        if (issued or type(dispatch.binding) is not InteractiveBinding
                or call.descriptor_ref not in dispatch.binding.tool_refs
                or authorize_dispatch() is not True):
            return False
        issued = True
        _dispatch.set(dispatch)
        return True

    try:
        return effect(turn, call, record=record, authorize_dispatch=authorize)
    finally:
        _dispatch.reset(mark)


def _controls(control):
    return control.generation, control.step_id, control.request_sha256, control.current_owner_epoch


def _handler(request):
    return (request.package_id, request.package_version, request.package_digest,
            request.handler_ref, request.idempotency_key)


@dataclass(slots=True)
class _Attempt:
    binding: object
    scope: dict
    controls: tuple
    handler: tuple
    call_id: str
    expires_at: float
    response: GenericPackageTransportResponse | None = None
    names: dict[str, str] | None = None


class ExternalSequenceTransport:
    def __init__(self, gateway, *, scope, preference, publish):
        self._gateway = gateway
        self._scope = scope
        self._preference = preference
        self._publish = publish
        self._lock = Lock()
        self._attempts: dict[tuple[str, str], _Attempt] = {}

    def _request(self, kind, scope, *, timeout_ms=_HOST_TIMEOUT_MS, **fields):
        try:
            response = self._gateway.request(
                parent_request_id=SEQUENCE_HOST_ROUTE, operation=SEQUENCE_HOST_OPERATION,
                payload={"kind": kind, "scope": scope, **fields},
                timeout_seconds=max(.001, min(_HOST_TIMEOUT_MS, timeout_ms) / 1000),
            )
        except SidecarHostGatewayError as error:
            raise GenericPackageHostError("external Sequence outcome is unavailable") from error
        if type(response) is not dict or type(response.get("state")) is not str:
            raise GenericPackageHostError("invalid external Sequence receipt")
        return response

    def _live_scope(self, binding):
        scope = self._scope(binding)
        if type(scope) is not dict or scope.keys() != _SCOPE_FIELDS:
            raise GenericPackageHostError("invalid external Sequence authority")
        return scope

    def discover(self, binding) -> SequenceOffer:
        _, _, descriptors, release = _declaration()
        try:
            if self._preference()["enabled"] is not True:
                return SequenceOffer("disabled")
            result = self._request("discover", self._live_scope(binding))
        except (RuntimeError, ValueError):
            return SequenceOffer("unavailable")
        if (result["state"] != "available" or not _matches(_HEX32, result.get("grant_id"))
                or type(result.get("exports")) is not list or len(result["exports"]) > len(release)):
            return SequenceOffer("unavailable")
        accepted = []
        for descriptor_ref, descriptor in descriptors.items():
            if descriptor_ref not in binding.tool_refs:
                continue
            protocol, version, schema, effect = release[descriptor.origin.package_handler_ref]
            exports = [item for item in result["exports"]
                       if type(item) is dict and item.get("protocol_id") == protocol]
            if len(exports) != 1:
                continue
            export = exports[0]
            pin = export.get("pin")
            if (export.keys() == {"protocol_id", "pin", "input_schema", "effect"}
                    and export["input_schema"] == schema and export["effect"] == effect
                    and type(pin) is dict and pin.keys() == {"schema_version", "ref_id", "version", "definition_hash"}
                    and pin["schema_version"] == "1.0" and pin["ref_id"] == protocol and pin["version"] == version
                    and _matches(_HEX64, pin["definition_hash"])):
                accepted.append((descriptor_ref, pin["definition_hash"]))
        return (SequenceOffer("available", result["grant_id"], tuple(accepted)) if accepted
                else SequenceOffer("unavailable"))

    def _expire_locked(self):
        now = monotonic()
        for key, item in tuple(self._attempts.items()):
            if item.expires_at <= now or item.binding() is None:
                self._attempts.pop(key)

    def _known(self, request, control):
        with self._lock:
            self._expire_locked()
            item = self._attempts.get((control.execution_id, control.attempt_ref))
        if item is None:
            return None
        binding = item.binding()
        if (binding is None or item.controls != _controls(control) or item.handler != _handler(request)
                or self._live_scope(binding) != item.scope):
            raise GenericPackageHostError("external Sequence receipt belongs to another authority")
        return item

    @staticmethod
    def _lookup(item, control):
        return {"call_id": item.call_id, "attempt_ref": control.attempt_ref,
                "controller_request_sha256": control.request_sha256}

    def _observe(self, kind, item, control, **fields):
        binding = item.binding()
        if binding is None or self._live_scope(binding) != item.scope:
            raise GenericPackageHostError("external Sequence authority expired")
        return self._request(kind, item.scope, timeout_ms=control.remaining_timeout_ms(),
                             **self._lookup(item, control), **fields)

    def invoke(self, request, *, control):
        manifest, _, _, release = _declaration()
        if (not control.execution_id.startswith("interactive-") or control.current_owner_epoch is None
                or (request.execution_id, request.generation, request.step_id, request.attempt_ref,
                    request.controller_request_sha256, request.current_owner_epoch)
                != (control.execution_id, control.generation, control.step_id, control.attempt_ref,
                    control.request_sha256, control.current_owner_epoch)
                or (request.package_id, request.package_version, request.package_digest)
                != (manifest.package_id, manifest.package_version, manifest.package_digest)
                or request.handler_ref not in release):
            raise GenericPackageHostError("external Sequence control belongs to another request")
        control.checkpoint_deadline()
        protocol_id, version, _, _ = release[request.handler_ref]
        if request.operation == "execute":
            dispatch = _dispatch.get()
            if (dispatch is None or request.host_operation != SEQUENCE_HOST_OPERATION
                    or (dispatch.execution_id, dispatch.handler_ref, dispatch.arguments_sha256)
                    != (request.execution_id, request.handler_ref, canonical_sha256(request.arguments))):
                raise GenericPackageHostError("external Sequence effect has no live authorization")
            control.raise_if_cancelled()
            try:
                enabled = self._preference()["enabled"] is True
                scope = self._live_scope(dispatch.binding)
            except (RuntimeError, ValueError):
                enabled = False
            if not enabled:
                return self._result(request, {"state": "rejected"}, ())
            item = _Attempt(
                ref(dispatch.binding), scope, _controls(control), _handler(request),
                canonical_sha256([control.execution_id, control.attempt_ref, control.request_sha256])[:32],
                monotonic() + _OBSERVATION_SECONDS,
            )
            key = (control.execution_id, control.attempt_ref)
            with self._lock:
                self._expire_locked()
                if key in self._attempts:
                    raise GenericPackageHostError("external Sequence Attempt cannot be replayed")
                if len(self._attempts) >= _MAX_OBSERVED:
                    return self._result(request, {"state": "busy"}, ())
                self._attempts[key] = item
            payload = self._observe("submit", item, control, grant_id=dispatch.grant_id,
                                    pin={"schema_version": "1.0", "ref_id": protocol_id, "version": version,
                                         "definition_hash": dispatch.definition_hash},
                                    protocol_id=protocol_id,
                                    arguments=_thaw_json_containers(request.arguments))
            while payload["state"] in _PENDING:
                if payload.get("call_id") != item.call_id:
                    raise GenericPackageHostError("external Sequence receipt belongs to another invocation")
                control.checkpoint_deadline()
                if control.is_cancelled():
                    payload = self._observe("cancel", item, control)
                    break
                sleep(min(.25, control.remaining_timeout_ms() / 1000))
                payload = self._observe("read", item, control)
                if payload["state"] in _NOT_ADMITTED:
                    raise GenericPackageHostError("external Sequence observation is unavailable")
        else:
            item = self._known(request, control)
            if item is None:
                return None
            if item.response is not None:
                return item.response
            payload = self._observe("read", item, control)
            if payload["state"] in _PENDING | _NOT_ADMITTED | {"absent"}:
                return None
        state = payload["state"]
        if state not in _NOT_ADMITTED and (state not in {"completed", "failed", "cancelled_before_start"}
                                           or payload.get("call_id") != item.call_id):
            raise GenericPackageHostError("external Sequence outcome is unknown")
        attachments, names = self._read_images(payload, item, control, protocol_id)
        response = self._result(request, payload, attachments)
        with self._lock:
            self._expire_locked()
            total = sum(len(blob.data) for previous in self._attempts.values()
                        if previous is not item and previous.response is not None
                        for blob in previous.response.attachments)
            if total + sum(len(blob.data) for blob in attachments) > _MAX_OBSERVED_BYTES:
                raise GenericPackageHostError("external Sequence observation capacity")
            if item.response is None:
                item.response, item.names = response, names
            return item.response

    def _read_images(self, payload, item, control, protocol_id):
        metadata = payload.get("attachments", [])
        if (type(metadata) is not list or len(metadata) > 4
                or (metadata and (protocol_id != CHART_DESIGN_ID or payload["state"] != "completed"))):
            raise GenericPackageHostError("invalid external Sequence artifact set")
        attachments, names, total = [], {}, 0
        for image in metadata:
            if type(image) is not dict or image.keys() != {
                "artifact_ref", "media_type", "sha256", "size_bytes", "name",
            }:
                raise GenericPackageHostError("invalid external Sequence artifact")
            artifact, media_type, digest, size, name = (image[key] for key in (
                "artifact_ref", "media_type", "sha256", "size_bytes", "name",
            ))
            if (not _matches(_HEX32, artifact) or artifact in names or media_type != "image/png"
                    or not _matches(_HEX64, digest) or not _matches(_PNG_NAME, name)
                    or type(size) is not int or size <= 0 or total + size > MAX_SEQUENCE_IMAGE_BYTES):
                raise GenericPackageHostError("invalid external Sequence artifact")
            chunks = bytearray()
            while len(chunks) < size:
                length = min(MAX_SEQUENCE_CHUNK_BYTES, size - len(chunks))
                response = self._observe("chunk", item, control, artifact_ref=artifact,
                                         offset=len(chunks), length=length)
                encoded = response.get("data_base64")
                if (response["state"] != "chunk" or type(encoded) is not str
                        or len(encoded) != ((length + 2) // 3) * 4):
                    raise GenericPackageHostError("invalid external Sequence artifact chunk")
                try:
                    chunk = b64decode(encoded, validate=True)
                except ValueError as error:
                    raise GenericPackageHostError("invalid external Sequence artifact bytes") from error
                if len(chunk) != length:
                    raise GenericPackageHostError("external Sequence artifact length changed")
                chunks.extend(chunk)
            data = bytes(chunks)
            if not data.startswith(b"\x89PNG\r\n\x1a\n"):
                raise GenericPackageHostError("external Sequence artifact is not PNG")
            names[artifact] = name
            total += size
            attachments.append(GenericPackageBinaryAttachment(artifact, media_type, digest, data))
        return tuple(attachments), names

    def acknowledge_artifacts(self, ack, *, control):
        item = self._known(ack, control)
        if item is None or item.response is None or ack.attempt_ref != control.attempt_ref:
            raise GenericPackageHostError("external Sequence artifact proof has no exact Attempt")
        blobs = {blob.attachment_ref: blob for blob in item.response.attachments}
        if not blobs or set(blobs) != {proof.attachment_ref for proof in ack.commits}:
            raise GenericPackageHostError("external Sequence artifact proof set changed")
        descriptor_ref = next((key for key, value in _declaration()[2].items()
                               if value.origin.package_handler_ref == ack.handler_ref), None)
        if descriptor_ref is None or not is_sequence_chart_ref(descriptor_ref):
            raise GenericPackageHostError("external Sequence does not own this artifact")
        binding = item.binding()
        if binding is None:
            raise GenericPackageHostError("external Sequence attachment owner expired")
        for proof in ack.commits:
            blob = blobs[proof.attachment_ref]
            if ((proof.source_media_type, proof.source_size_bytes, proof.source_sha256)
                    != (blob.media_type, len(blob.data), blob.sha256)):
                raise GenericPackageHostError("external Sequence artifact proof changed")
        for proof in ack.commits:
            self._publish(binding, descriptor_ref, proof, item.names[proof.attachment_ref],
                          blobs[proof.attachment_ref].data)
        response = self._observe("ack", item, control, artifacts=sorted(blobs))
        if response["state"] != "acknowledged":
            raise GenericPackageHostError("external Sequence artifact ACK is unconfirmed")
        return GenericPackageArtifactAckReceipt.create(
            ack_sha256=ack.ack_sha256, attempt_ref=ack.attempt_ref,
            receipt_ref="sequence-ack-" + item.call_id, acknowledged=True,
        )

    @staticmethod
    def _result(request, payload, attachments):
        state = payload["state"]
        executed = state not in _NOT_ADMITTED | {"cancelled_before_start"}
        output = payload.get("output")
        if state == "completed":
            expected = _EXPORTS[request.handler_ref][0]
            if (payload.get("protocol_id") != expected or type(output) is not dict
                    or len(canonical_json_bytes(output)) > MAX_SEQUENCE_RESULT_BYTES):
                raise GenericPackageHostError("external Sequence output does not match its release")
        effect = state == "completed" and _EXPORTS[request.handler_ref][3] == "owned_chart"
        chart_result = output.get("result") if effect else None
        chart_failed = type(chart_result) is dict and chart_result.get("status") == "failed"
        success = state == "completed" and not chart_failed
        receipt = "sequence-receipt-" + canonical_sha256([request.attempt_ref, payload])[:32]
        measured_at = time_ns() // 1_000_000
        provenance = create_with_digests(
            MeasurementProvenance, digest_fields=("provenance_sha256",),
            authority_ref=_AUTHORITY, source_kind=MeasurementSourceKind.PACKAGE_HOST_RECEIPT,
            source_receipt_ref=receipt, source_receipt_sha256=canonical_sha256(payload),
            attempt_ref=request.attempt_ref, generation=request.generation,
            method_ref="sequence-external-owner-result-v1", measured_at_unix_ms=measured_at,
        )
        code = "sequence_external." + ("chart_failed" if chart_failed else state)
        business_result = {"state": "chart_failed" if chart_failed else state,
                           "protocol_id": _EXPORTS[request.handler_ref][0]}
        if state == "completed":
            business_result["output"] = output
        elif type(payload.get("code")) is str and len(payload["code"]) <= 160:
            business_result["owner_code"] = payload["code"]
        result = ToolPackageV2HostResult(
            attempt_ref=request.attempt_ref, result_ref="sequence-result-" + request.attempt_ref,
            status="succeeded" if success else ("cancelled" if state == "cancelled_before_start" else "failed"),
            disposition="applied" if success else code, executed=executed, effect=effect,
            effect_ref=("sequence-invocation-" + payload["call_id"]) if effect else None,
            outcome_known=True, receipt_ref=receipt, retryable=False, result=business_result,
            cumulative_usage=MeasuredBudgetVector.known_zero(
                tool_cost_units=int(executed), artifact_bytes=sum(len(blob.data) for blob in attachments),
            ),
            measurement_provenance=(provenance,),
            error=None if success else ErrorEnvelope(
                code=code, message="The installed Sequence owner did not complete this operation.",
                retryable=False, cause_ref=receipt,
            ),
            completed_at_unix_ms=measured_at,
        )
        return GenericPackageTransportResponse(result=result, attachments=attachments)


def _matches(pattern, value):
    return type(value) is str and pattern.fullmatch(value) is not None
