from __future__ import annotations

import json
import hashlib
from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace

import pytest
from pydantic import ValidationError

from core.yichen_llm_workbench.v2.budget import BudgetLimitVector, ReservationTerminalState, SettlementDisposition
from core.yichen_llm_workbench.v2.contracts import (
    BudgetVector,
    ErrorEnvelope,
    ToolAttemptState,
    canonical_json_bytes,
)
from core.yichen_llm_workbench.v2.measurements import (
    MeasuredBudgetVector,
    MeasurementSourceKind,
    add_known_usage,
)
from core.yichen_llm_workbench.v2.tools.execution_gateway import (
    B03DurableToolAttemptLedger,
    InMemoryToolAttemptLedger,
    InMemoryToolBudgetAuthority,
    ToolUsageMeasurementVerifier,
    UnifiedToolExecutionGateway,
)
from core.yichen_llm_workbench.v2.tools.descriptors import (
    canonical_tool_sha256 as canonical_sha256,
)
from core.yichen_llm_workbench.v2.tools.result_projection import (
    default_tool_output_projection_policy,
    ProjectedToolResult,
    ToolResultProjector,
    tool_projection_logical_usage,
    tool_result_reservation_bytes,
)
from core.yichen_llm_workbench.v2.tools.tool_attempt_records import ToolBackendOutcome
from core.yichen_llm_workbench.v2.tools.tool_attempt_records import GatewayAttemptPhase, ToolGatewayConflictError
from core.yichen_llm_workbench.v2.tool_artifacts import (
    CanonicalArtifactCommitReadback,
    GenericPackageArtifactAck,
    GenericPackageArtifactAckReceipt,
    ToolAttachmentAcknowledgment,
    ToolAttachmentCommitment,
    ToolAttachmentDelivery,
)
from core.yichen_llm_workbench.v2.tool_runtime import KernelToolArtifactCommitter
from core.yichen_llm_workbench.v2.tools.execution_context import DetachedToolExecutionContextFactory, ToolExecutionContextError
from core.yichen_llm_workbench.v2.tools.generic_package_host import (
    ControllerCanonicalToolArtifactIngestor, GenericPackageBinaryAttachment,
    GenericPackageTransportResponse, GenericToolPackageHost,
)
from core.yichen_llm_workbench.v2.tools.package_adapter import ToolPackageDescriptorAdapter, ToolPackageExecutionBackend, ToolPackageV2HostResult
from tests.yichen_llm_workbench.v2.test_unified_tools import (
    EXECUTION_ID,
    NOW,
    _Backend,
    _EffectVerifier,
    _artifact_service,
    _common_descriptor,
    _invocation,
    _outcome,
    _provenance,
    _rebind_usage,
    _registry_context,
)
from tests.yichen_llm_workbench.v2.test_managed_runtime import (
    _control, _generic_host_fixture, _package_binding, _package_result,
)
from tests.yichen_llm_workbench.test_tool_package import _manifest


def _delivery_case(tmp_path, *, count=1, unknown=False, fail_ack=1, defer_execute=False):
    """Existing B03/gateway protocol composition, not a B04/B06 authority gate."""
    from core.yichen_llm_workbench.tool_package import tool_package_digest

    manifest = _manifest()
    manifest = manifest.model_copy(update={"tools": [manifest.tools[0].model_copy(update={"max_result_bytes": 65536})]})
    manifest = manifest.model_copy(update={"package_digest": tool_package_digest(manifest)})
    binding = _package_binding(manifest)
    binding = type(binding).create(**{
        **binding.model_dump(mode="python", exclude={"binding_sha256"}), "checked_at_unix_ms": NOW,
    })
    descriptor = ToolPackageDescriptorAdapter().adapt(manifest, binding.descriptor_binding())[0]
    _, envelope, disclosure = _registry_context(descriptor)
    invocation, receipt, decision = _invocation(
        descriptor, envelope, disclosure, attempt_ref="tool-attempt-attachment-delivery",
        arguments={"base_revision": 1, "action": {}},
    )
    service, store = _artifact_service(tmp_path)
    ledger = B03DurableToolAttemptLedger(store=store, execution_id=EXECUTION_ID)
    events = []

    class ProtocolCommitter(KernelToolArtifactCommitter):
        artifact_limit = 8 * 1024 * 1024

        def _scope(self, request, control):
            control.assert_request(request)
            record = ledger.read(request.attempt_ref)
            assert record.backend_request == request
            assert record.phase in {GatewayAttemptPhase.EXECUTING, GatewayAttemptPhase.OUTCOME_UNKNOWN}
            assert record.dispatch is not None and record.reservation is not None
            reservation = SimpleNamespace(
                reservation_id=record.reservation.reservation_id,
                reservation_sha256=record.reservation.reservation_sha256,
                execution_id=request.execution_id, generation=request.generation,
                consumer=record.invocation.owner, subject_ref=request.attempt_ref,
                reserved=BudgetLimitVector.from_overrides(artifact_bytes=self.artifact_limit),
            )
            return record, SimpleNamespace(
                reservation=reservation,
                terminal_state=(ReservationTerminalState.UNKNOWN_LIABILITY if record.phase is GatewayAttemptPhase.OUTCOME_UNKNOWN else ReservationTerminalState.ACTIVE),
            )

    committer = ProtocolCommitter(task_store=store, lifecycle=None, budget_governor=None, attempt_ledger=ledger)

    class Contexts(DetachedToolExecutionContextFactory):
        def create(self, request):
            return replace(super().create(request), _artifact_commit=committer.bind(request=request))

    contexts = Contexts(wall_clock_ms=lambda: NOW)

    def attachment(ref, data=b"one canonical binary fixture", media_type="application/octet-stream"):
        return GenericPackageBinaryAttachment(
            attachment_ref=ref, data=data, sha256=hashlib.sha256(data).hexdigest(), media_type=media_type,
        )

    class Transport:
        started = False
        outcome_unknown = unknown
        failures = fail_ack
        attachments = tuple(attachment(f"attachment:{index:02}") for index in range(count))
        acks = []
        fail_put = None
        invoke_error = None
        invocations = []
        business_result = {"status": "ok", "workbench_attachment_delivery": {"source": "package-business"}}

        def invoke(self, request, *, control):
            assert control._artifact_commit is None
            self.invocations.append(request.operation)
            if request.operation == "query" and not self.started:
                return None
            self.started = True
            if self.invoke_error is not None:
                raise self.invoke_error
            result = _package_result(attempt_ref=request.attempt_ref, authority_ref=binding.host_authority_ref)
            result = ToolPackageV2HostResult.model_validate({
                **result.model_dump(mode="python"), "completed_at_unix_ms": NOW + 20,
                "result": self.business_result,
            })
            if self.outcome_unknown:
                result = ToolPackageV2HostResult.model_validate({
                    **result.model_dump(mode="python"), "status": "outcome_unknown", "disposition": "outcome_unknown",
                    "executed": None, "effect": None, "effect_ref": None, "outcome_known": False,
                    "responsibility_receipt_ref": result.receipt_ref, "measurement_responsibility_receipt_ref": result.receipt_ref,
                    "cumulative_usage": MeasuredBudgetVector.from_known(artifact_bytes=0),
                })
            return GenericPackageTransportResponse(result=result, attachments=self.attachments)

        def acknowledge_artifacts(self, ack, *, control):
            assert control._artifact_commit is None
            current = ledger.read(ack.attempt_ref)
            assert any(item.ack == ack for item in current.attachment_delivery.acknowledgments)
            self.acks.append(ack)
            events.append("ack")
            if self.failures:
                self.failures -= 1
                raise RuntimeError("simulated ACK response loss")
            return GenericPackageArtifactAckReceipt.create(
                ack_sha256=ack.ack_sha256, attempt_ref=ack.attempt_ref,
                receipt_ref="ack:delivery-fixture", acknowledged=True,
            )

    transport = Transport()
    put = store.put_artifact

    def observed_put(execution_id, content, *, media_type):
        events.append(("put", hashlib.sha256(content).hexdigest()))
        if content in {item.data for item in transport.attachments}:
            current = ledger.read(invocation.attempt_ref)
            assert current.attachment_delivery is not None
            assert any(item.source_sha256 == hashlib.sha256(content).hexdigest() for item in current.attachment_delivery.commitments)
            if content == transport.fail_put:
                raise RuntimeError("simulated put before readback failure")
        return put(execution_id, content, media_type=media_type)

    store.put_artifact = observed_put
    host = GenericToolPackageHost(
        manifest=manifest, binding=binding, transport=transport,
        artifact_ingestor=ControllerCanonicalToolArtifactIngestor(),
    )
    backend = ToolPackageExecutionBackend(descriptor=descriptor, host=host)
    gateway = UnifiedToolExecutionGateway(
        ledger=ledger, budget_authority=InMemoryToolBudgetAuthority(),
        result_projector=ToolResultProjector(service), backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(), execution_context_factory=contexts, clock=lambda: NOW + 30,
    )
    call = dict(envelope=envelope, disclosure=disclosure, invocation=invocation, effect_receipt=receipt, authorization=decision)
    pair = None if defer_execute else gateway.execute(**call)
    return SimpleNamespace(
        gateway=gateway, ledger=ledger, store=store, transport=transport, committer=committer,
        contexts=contexts, call=call, pair=pair, attempt_ref=invocation.attempt_ref,
        events=events, attachment=attachment,
        reconcile=lambda: gateway.reconcile(envelope=envelope, disclosure=disclosure, attempt_ref=invocation.attempt_ref),
    )


def _case(tmp_path: Path, *, unknown: bool = False, source_count: int = 1):
    descriptor = _common_descriptor()
    _, envelope, disclosure = _registry_context(descriptor)
    attempt_ref = "tool-attempt-logical-bytes"
    invocation, receipt, decision = _invocation(
        descriptor, envelope, disclosure, attempt_ref=attempt_ref
    )
    known = _outcome(
        attempt_ref=attempt_ref,
        payload="A real result with a bounded model preview. " * 80,
        cumulative_usage=MeasuredBudgetVector.known_zero(
            tool_cost_units=1, database_write_bytes=17, step_working_set_bytes=23
        ),
    )
    outcome = (
        _outcome(attempt_ref=attempt_ref, state=ToolAttemptState.OUTCOME_UNKNOWN)
        if unknown
        else known
    )
    if source_count != 1:
        values = outcome.model_dump(mode="python", exclude={"outcome_sha256"})
        values["measurement_provenance"] = tuple(
            _provenance(attempt_ref=attempt_ref, receipt_ref=f"host-receipt-{index}")
            for index in range(source_count)
        )
        outcome = ToolBackendOutcome.create(**values)
    backend = _Backend(descriptor.descriptor_ref, outcome, reconciled=known)
    service, store = _artifact_service(tmp_path)
    ledger = B03DurableToolAttemptLedger(store=store, execution_id=EXECUTION_ID)
    gateway = UnifiedToolExecutionGateway(
        ledger=ledger,
        budget_authority=InMemoryToolBudgetAuthority(),
        result_projector=ToolResultProjector(service),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        clock=lambda: NOW + 30,
    )
    call = dict(
        envelope=envelope,
        disclosure=disclosure,
        invocation=invocation,
        effect_receipt=receipt,
        authorization=decision,
    )
    pair = gateway.execute(**call)
    return SimpleNamespace(
        gateway=gateway,
        ledger=ledger,
        backend=backend,
        store=store,
        pair=pair,
        call=call,
        attempt_ref=attempt_ref,
    )


def _verify(ledger, record):
    binding = record.measurement_binding
    reservation = record.reservation
    dispatch = record.dispatch
    responsibility = binding.responsibility_receipt_ref
    disposition = SettlementDisposition.EXECUTED_NO_EFFECT
    if record.previous_unknown_pair_ref is not None:
        disposition = SettlementDisposition.RECONCILED
        responsibility = record.call_result_pair.settlement.responsibility_receipt_ref
    return ToolUsageMeasurementVerifier(ledger).verify_usage_measurement(
        measurement_binding=binding,
        cumulative_usage=binding.cumulative_usage,
        usage_receipt_ref=binding.provenance[0].source_receipt_ref,
        responsibility_receipt_ref=responsibility,
        disposition=disposition,
        reservation=SimpleNamespace(
            reservation_id=reservation.reservation_id,
            reservation_sha256=reservation.reservation_sha256,
        ),
        dispatch=SimpleNamespace(
            dispatch_ref=dispatch.dispatch_ref,
            dispatch_sha256=dispatch.dispatch_sha256,
            effect_authorization_receipt_ref=dispatch.effect_receipt_ref,
        ),
        view=SimpleNamespace(execution_id=EXECUTION_ID, generation=1),
    )


def test_package_business_key_and_optional_errors_preserve_host_contract():
    host, manifest, binding, transport, events, attempt_ref = _generic_host_fixture()
    business = {"workbench_attachment_delivery": {"source": "package-business"}, "status": "ok"}
    original = ToolPackageV2HostResult.model_validate({
        **transport.response.result.model_dump(mode="python"), "result": business,
    })
    transport.response = GenericPackageTransportResponse(result=original)
    tool = manifest.tools[0]
    result = host.execute_tool_attempt(
        package_id=manifest.package_id, package_version=manifest.package_version,
        package_digest=manifest.package_digest, handler_ref=tool.handler_ref,
        host_operation=tool.host_operation, attempt_ref=attempt_ref,
        idempotency_key="business-key-compatibility", effect_receipt_ref="effect-business-key",
        arguments={"base_revision": 1, "action": {}}, timeout_ms=tool.timeout_ms,
        control=_control(attempt_ref=attempt_ref),
    )
    assert canonical_json_bytes(result.model_dump(mode="json")) == canonical_json_bytes(original.model_dump(mode="json"))
    assert events == ["invoke"] and not transport.acks
    descriptor = ToolPackageDescriptorAdapter().adapt(manifest, binding.descriptor_binding())[0]
    backend = ToolPackageExecutionBackend(descriptor=descriptor, host=host)
    request = SimpleNamespace(attempt_ref=attempt_ref)
    assert backend._map(request, result).error is None
    for status in ("failed", "outcome_unknown"):
        values = {**result.model_dump(mode="python"), "status": status, "disposition": status}
        if status == "outcome_unknown":
            values.update(
                executed=None, effect=None, effect_ref=None, outcome_known=False,
                responsibility_receipt_ref=result.receipt_ref,
                measurement_responsibility_receipt_ref=result.receipt_ref,
                cumulative_usage=MeasuredBudgetVector.from_known(artifact_bytes=0),
            )
        response = ToolPackageV2HostResult.model_validate(values)
        mapped = backend._map(request, response)
        assert mapped.state.value == status and mapped.error is not None
        assert mapped.retryable == response.retryable
        assert mapped.payload == business
        supplied = ErrorEnvelope(code="package.test_failure", message="original package diagnostic", retryable=False)
        response = ToolPackageV2HostResult.model_validate({**values, "error": supplied})
        assert backend._map(request, response).error == supplied


def test_controller_attachment_failure_boundary_preserves_plain_transport_error(tmp_path):
    case = _delivery_case(tmp_path, count=0, fail_ack=0, defer_execute=True)
    original_error = RuntimeError("ordinary text package transport failure")
    case.transport.invoke_error = original_error
    original_refresh = case.gateway._latest_attachment_record

    def unexpected_refresh(_record):
        raise AssertionError("ordinary transport errors must not enter attachment CAS recovery")

    case.gateway._latest_attachment_record = unexpected_refresh
    with pytest.raises(RuntimeError) as captured:
        case.gateway.execute(**case.call)
    assert captured.value is original_error
    current = case.ledger.read(case.attempt_ref)
    assert current.phase is GatewayAttemptPhase.EXECUTING
    assert current.attachment_delivery is None
    assert case.contexts.create(current.backend_request)._artifact_commit is not None
    case.gateway._latest_attachment_record = original_refresh

    case.transport.invoke_error = None
    attachment = case.attachment("attachment:bounded")
    case.transport.attachments = (attachment,)
    case.committer.artifact_limit = 1
    unknown_pair = case.gateway.execute(**case.call)
    current = case.ledger.read(case.attempt_ref)
    assert current.phase is GatewayAttemptPhase.OUTCOME_UNKNOWN
    assert current.attachment_delivery is None
    assert current.backend_outcome.error.code == "llm.tool_outcome_unknown"
    assert ("put", attachment.sha256) not in case.events
    assert not case.transport.acks

    case.committer.artifact_limit = 8 * 1024 * 1024
    case.transport.failures = 1
    assert case.reconcile() == unknown_pair
    current = case.ledger.read(case.attempt_ref)
    assert len(current.attachment_delivery.readbacks()) == 1
    assert current.attachment_delivery.acknowledgments[0].receipt is None
    case.transport.invoke_error = RuntimeError("query transport lost after durable delivery")
    assert case.reconcile() == unknown_pair
    case.transport.invoke_error = None
    final = case.reconcile()
    terminal = case.ledger.read(case.attempt_ref)
    assert terminal.phase is GatewayAttemptPhase.TERMINAL
    assert terminal.attachment_delivery.complete()
    assert final.reconciliation_of_pair_ref == unknown_pair.pair_ref
    assert case.transport.acks[0] == case.transport.acks[1]
    assert case.events.count(("put", attachment.sha256)) == 1
    assert case.transport.invocations.count("execute") == 1


def test_controller_attachment_delivery_replays_original_ack_and_reconciles_once(tmp_path):
    case = _delivery_case(tmp_path)
    original = case.pair
    record = case.ledger.read(case.attempt_ref)
    assert record.phase is GatewayAttemptPhase.OUTCOME_UNKNOWN
    first_ack = case.transport.acks[0]
    assert record.attachment_delivery.acknowledgments[0].receipt is None
    first_blob = record.attachment_delivery.readbacks()[0].artifact

    case.transport.outcome_unknown = True
    case.transport.attachments = (case.attachment("attachment:new", b"second canonical fixture"),)
    before = (record.record_sha256, tuple(case.events))
    assert case.reconcile() == original
    assert (case.ledger.read(case.attempt_ref).record_sha256, tuple(case.events)) == before

    case.transport.attachments = (case.attachment("attachment:00"),)
    assert case.reconcile() == original
    assert case.transport.acks[-1] == first_ack
    assert case.transport.acks[-1].transport_request_sha256 == first_ack.transport_request_sha256
    assert sum(event == ("put", first_blob.sha256) for event in case.events) == 1
    assert case.ledger.read(case.attempt_ref).attachment_delivery.complete()

    case.transport.outcome_unknown = False
    case.transport.attachments = (case.attachment("attachment:new", b"second canonical fixture"),)
    final = case.reconcile()
    terminal = case.ledger.read(case.attempt_ref)
    assert terminal.phase is GatewayAttemptPhase.TERMINAL
    assert final.reconciliation_of_pair_ref == original.pair_ref
    assert len(final.projected_result.canonical_artifact_commits) == 2
    assert terminal.attachment_delivery.final_evidence_artifact is None
    bundle = final.projected_result.artifact_bundle
    raw = case.store.read_artifact(EXECUTION_ID, bundle.descriptor.artifact)
    canonical = json.loads(raw)
    assert canonical["result"]["workbench_attachment_delivery"] == case.transport.business_result["workbench_attachment_delivery"]
    assert canonical == terminal.backend_outcome.model_dump(mode="json")["payload"]
    assert canonical["workbench_attachment_delivery"] != canonical["result"]["workbench_attachment_delivery"]
    for surface in (bundle.model, bundle.ui_diagnostic, bundle.ledger):
        assert surface.raw_artifact == bundle.descriptor.artifact
        assert case.store.read_artifact(EXECUTION_ID, surface.artifact) == canonical_json_bytes(surface.payload)
    assert {bundle.descriptor.artifact, *(proof.artifact for proof in terminal.attachment_delivery.readbacks())}.issubset(final.projected_result.context_artifact_refs())
    bundles = (original.projected_result.artifact_bundle, bundle)
    products = {
        "artifact_bytes": [item.descriptor.artifact for item in bundles] + [proof.artifact for proof in terminal.attachment_delivery.readbacks()],
        "model_projection_bytes": [item.model.artifact for item in bundles],
        "ui_projection_bytes": [item.ui_diagnostic.artifact for item in bundles],
        "database_write_bytes": [item.ledger.artifact for item in bundles],
    }
    for dimension, refs in products.items():
        actual_bytes = sum(len(case.store.read_artifact(EXECUTION_ID, ref)) for ref in {item.artifact_ref: item for item in refs}.values())
        assert getattr(final.measurement_binding.cumulative_usage, dimension).value == actual_bytes
    expected = tool_projection_logical_usage(
        final.projected_result.artifact_bundle,
        previous_bundle=original.projected_result.artifact_bundle,
        canonical_artifact_commits=final.projected_result.canonical_artifact_commits,
        previous_canonical_artifact_commits=original.projected_result.canonical_artifact_commits,
    )
    assert final.measurement_binding.cumulative_usage.artifact_bytes.value == expected["artifact_bytes"]
    assert _verify(case.ledger, terminal) is not None
    before = (terminal.record_sha256, tuple(case.events))
    assert case.reconcile() == final
    assert (case.ledger.read(case.attempt_ref).record_sha256, tuple(case.events)) == before


def test_controller_attachment_unknown_preserves_pending_and_final_evidence(tmp_path):
    from core.yichen_llm_workbench.v2.finalization import _final_tool_artifacts
    from core.yichen_llm_workbench.v2.store.final_records import FinalLedgerStore
    from tests.yichen_llm_workbench.v2.test_final_records import _final_record

    case = _delivery_case(tmp_path / "active")
    original = case.pair
    case.transport.outcome_unknown = True
    assert case.reconcile() == original
    case.transport.outcome_unknown = False
    second = case.attachment("attachment:second", b"second committed binary")
    case.transport.attachments = (second,)
    case.transport.failures = 1
    assert case.reconcile() == original
    assert len(case.ledger.read(case.attempt_ref).attachment_delivery.readbacks()) == 2
    case.transport.outcome_unknown = True
    assert case.reconcile() == original

    pending = case.attachment("attachment:pending", b"unconfirmed binary")
    case.transport.outcome_unknown = False
    case.transport.attachments = (pending,)
    case.transport.fail_put = pending.data
    assert case.reconcile() == original
    current = case.ledger.read(case.attempt_ref)
    delivery = current.attachment_delivery
    assert len(delivery.commitments) == 3 and len(delivery.readbacks()) == 2
    assert all(ref.sha256 != pending.sha256 for ref in delivery.artifact_refs())
    assert current.call_result_pair == original
    assert current.measurement_binding.cumulative_usage.artifact_bytes.value is None
    control = case.contexts.create(current.backend_request).execution_control()
    before = (current.record_sha256, tuple(case.events))
    case.committer.artifact_limit = 1
    with pytest.raises(ToolExecutionContextError, match="original reservation"):
        control.freeze_canonical_attachment_evidence()
    assert (case.ledger.read(case.attempt_ref).record_sha256, tuple(case.events)) == before
    case.committer.artifact_limit = 8 * 1024 * 1024
    _, snapshot = case.committer._scope(current.backend_request, control)

    assert case.gateway._terminalize_unknown_liability_record(current) == original
    terminal = case.ledger.read(case.attempt_ref)
    assert terminal.phase is GatewayAttemptPhase.TERMINAL
    assert terminal.call_result_pair == original
    evidence = terminal.attachment_delivery.final_evidence_artifact
    assert evidence is not None
    payload = json.loads(case.store.read_artifact(EXECUTION_ID, evidence))
    assert payload["source_pair_sha256"] == original.pair_sha256
    assert payload["confirmed_attachment_bytes"] == sum({item.artifact.sha256: item.artifact.size_bytes for item in delivery.readbacks()}.values())
    assert payload["unconfirmed_attachment_bytes_upper_bound"] == len(pending.data)
    assert next(item for item in payload["delivery"]["commitments"] if item["attachment_ref"] == pending.attachment_ref)["readback"] is None

    artifacts, _ = _final_tool_artifacts(task_store=case.store, attempt=terminal, budget_state=SimpleNamespace(reservations=(snapshot,)))
    assert evidence in artifacts
    assert {proof.artifact for proof in delivery.readbacks()}.issubset(artifacts)
    assert not any(artifact.sha256 == pending.sha256 for artifact in artifacts)
    # Exercise the existing artifact promotion writer, not a simulated terminal lifecycle.
    final_store = FinalLedgerStore(tmp_path / "retained")
    final_store._promote_final_artifacts(_final_record(EXECUTION_ID, artifacts=artifacts), task_store=case.store)
    for artifact in artifacts:
        assert (final_store._artifact_dir(EXECUTION_ID) / f"{artifact.sha256}.blob").read_bytes() == case.store.read_artifact(EXECUTION_ID, artifact)


def test_controller_attachment_cumulative_and_known_dimension_guards_precede_effects(tmp_path):
    case = _delivery_case(tmp_path, count=15, unknown=True, fail_ack=0)
    current = case.ledger.read(case.attempt_ref)
    assert current.phase is GatewayAttemptPhase.OUTCOME_UNKNOWN
    assert current.measurement_binding.cumulative_usage.artifact_bytes.value is not None
    original = current.call_result_pair
    before = (current.record_sha256, tuple(case.events))
    case.transport.outcome_unknown = False
    for attachments in (
        (case.attachment("attachment:16"), case.attachment("attachment:17")),
        (case.attachment("attachment:alias", media_type="image/png"),),
        (case.attachment("attachment:16"),),
    ):
        case.transport.attachments = attachments
        assert case.reconcile() == original
        assert (case.ledger.read(case.attempt_ref).record_sha256, tuple(case.events)) == before
    control = case.contexts.create(current.backend_request).execution_control()
    with pytest.raises(ToolExecutionContextError, match="known artifact settlement"):
        control.freeze_canonical_attachment_evidence()
    assert (case.ledger.read(case.attempt_ref).record_sha256, tuple(case.events)) == before
    assert len(case.transport.acks) == 1


def test_attachment_delivery_preserves_legacy_record_and_strict_durable_cas(tmp_path):
    # This is the existing B03 ledger fixture, not a production authorization gate.
    case = _case(tmp_path, unknown=True)
    record = case.ledger.read(case.attempt_ref)
    original_bytes = canonical_json_bytes(record.model_dump(mode="json"))
    assert b"attachment_delivery" not in original_bytes
    assert canonical_json_bytes(type(record).model_validate_json(original_bytes).model_dump(mode="json")) == original_bytes
    legacy = type(record).create(**{
        **record.model_dump(mode="python", exclude={"record_sha256"}), "attachment_delivery": None,
    })
    assert canonical_json_bytes(legacy.model_dump(mode="json")) == original_bytes

    def replacement(current, **updates):
        return type(current).create(**{
            **current.model_dump(mode="python", exclude={"record_sha256"}),
            "record_revision": current.record_revision + 1,
            "updated_at_unix_ms": current.updated_at_unix_ms + 1,
            **updates,
        })

    data = b"bounded B03 attachment protocol fixture"
    commitment = ToolAttachmentCommitment(
        attachment_ref="attachment:ledger-test", source_sha256=hashlib.sha256(data).hexdigest(),
        source_media_type="application/octet-stream", source_size_bytes=len(data),
    )
    pending = replacement(record, attachment_delivery=ToolAttachmentDelivery(commitments=(commitment,)))
    case.ledger.compare_and_swap(expected_sha256=record.record_sha256, replacement=pending)
    reopened = B03DurableToolAttemptLedger(store=case.store, execution_id=EXECUTION_ID)
    assert reopened.read(case.attempt_ref) == pending
    assert pending.attachment_delivery.artifact_refs() == ()
    assert pending.call_result_pair == record.call_result_pair

    for invalid in (
        replacement(pending, attachment_delivery=None),
        replacement(pending, attachment_delivery=ToolAttachmentDelivery(commitments=(commitment.model_copy(update={"source_sha256": "f" * 64}),))),
        replacement(pending, previous_unknown_pair_ref="foreign-pair"),
    ):
        with pytest.raises(ToolGatewayConflictError):
            reopened.compare_and_swap(expected_sha256=pending.record_sha256, replacement=invalid)
    assert reopened.read(case.attempt_ref) == pending

    artifact = case.store.put_artifact(EXECUTION_ID, data, media_type=commitment.source_media_type)
    assert case.store.read_artifact(EXECUTION_ID, artifact) == data
    proof = CanonicalArtifactCommitReadback.create(
        attempt_ref=case.attempt_ref, attachment_ref=commitment.attachment_ref,
        source_sha256=commitment.source_sha256, source_media_type=commitment.source_media_type,
        source_size_bytes=commitment.source_size_bytes, artifact=artifact,
        commit_receipt_ref="commit:ledger-test", committed=True, read_back_verified=True,
    )
    read_back = replacement(pending, attachment_delivery=ToolAttachmentDelivery(
        commitments=(commitment.model_copy(update={"readback": proof}),),
    ))
    reopened.compare_and_swap(expected_sha256=pending.record_sha256, replacement=read_back)
    assert reopened.read(case.attempt_ref) == read_back
    assert artifact in case.store.read_transactions(EXECUTION_ID)[-1].events[0].artifact_refs
    with pytest.raises(ToolGatewayConflictError, match="CAS lost"):
        case.ledger.compare_and_swap(expected_sha256=pending.record_sha256, replacement=replacement(pending, attachment_delivery=None))
    with pytest.raises(ToolGatewayConflictError, match="rewritten"):
        reopened.compare_and_swap(expected_sha256=read_back.record_sha256, replacement=replacement(read_back, attachment_delivery=pending.attachment_delivery))
    with pytest.raises(ValidationError, match="dropped"):
        replacement(read_back, phase=GatewayAttemptPhase.TERMINAL)

    ack = GenericPackageArtifactAck.create(
        package_id="package:test", package_version=1, package_digest="a" * 64,
        handler_ref="handler:test", attempt_ref=case.attempt_ref,
        idempotency_key=case.call["invocation"].idempotency_key,
        transport_request_sha256="b" * 64, commits=(proof,),
    )
    ack_receipt = GenericPackageArtifactAckReceipt.create(
        ack_sha256=ack.ack_sha256, attempt_ref=case.attempt_ref,
        receipt_ref="ack:ledger-test", acknowledged=True,
    )
    completed = ToolAttachmentDelivery(
        commitments=read_back.attachment_delivery.commitments,
        acknowledgments=(ToolAttachmentAcknowledgment(ack=ack, receipt=ack_receipt),),
    )
    assert completed.complete()
    with pytest.raises(ValidationError, match="another frozen package"):
        replacement(read_back, attachment_delivery=completed)
    with pytest.raises(ValidationError, match="precedes"):
        ToolAttachmentDelivery(commitments=(commitment,), acknowledgments=completed.acknowledgments)
    foreign_receipt = GenericPackageArtifactAckReceipt.create(
        ack_sha256="c" * 64, attempt_ref=case.attempt_ref,
        receipt_ref="ack:foreign", acknowledged=True,
    )
    with pytest.raises(ValidationError, match="another frozen ACK"):
        ToolAttachmentAcknowledgment(ack=ack, receipt=foreign_receipt)
    from core.yichen_llm_workbench.v2.tools.generic_package_host import GenericPackageArtifactAck as original_ack_type
    assert original_ack_type is GenericPackageArtifactAck


def test_tool_products_charge_exact_committed_logical_bytes_and_replay_once(
    tmp_path: Path,
) -> None:
    case = _case(tmp_path)
    bundle = case.pair.projected_result.artifact_bundle
    usage = case.pair.measurement_binding.cumulative_usage
    assert usage.artifact_bytes.value == len(
        case.store.read_artifact(EXECUTION_ID, bundle.descriptor.artifact)
    )
    assert usage.model_projection_bytes.value == len(
        canonical_json_bytes(bundle.model.payload)
    )
    assert usage.ui_projection_bytes.value == len(
        canonical_json_bytes(bundle.ui_diagnostic.payload)
    )
    assert usage.database_write_bytes.value == 17 + len(
        canonical_json_bytes(bundle.ledger.payload)
    )
    assert usage.step_working_set_bytes.value == 23
    assert (
        case.pair.measurement_binding.provenance[:-1]
        == case.backend.outcome.measurement_provenance
    )
    controller_source = case.pair.measurement_binding.provenance[-1]
    assert controller_source.source_kind is MeasurementSourceKind.TOOL_PROJECTION
    assert controller_source.source_receipt_ref == bundle.ledger.artifact.artifact_ref
    assert controller_source.source_receipt_sha256 == bundle.ledger.artifact.sha256
    before = case.store.read_transactions(EXECUTION_ID)[-1].sequence
    assert case.gateway.execute(**case.call) == case.pair
    assert case.store.read_transactions(EXECUTION_ID)[-1].sequence == before
    assert case.backend.execute_count == 1
    assert _verify(case.ledger, case.ledger.read(case.attempt_ref)) is not None


def test_unknown_reconciliation_retains_prior_products_from_durable_history(
    tmp_path: Path,
) -> None:
    case = _case(tmp_path, unknown=True)
    first = case.pair
    assert (
        first.measurement_binding.cumulative_usage == MeasuredBudgetVector.unknown_all()
    )
    reconcile_call = dict(
        attempt_ref=case.attempt_ref,
        envelope=case.call["envelope"],
        disclosure=case.call["disclosure"],
    )
    reconciled = case.gateway.reconcile(**reconcile_call)
    assert reconciled is not None
    assert reconciled.reconciliation_of_pair_ref == first.pair_ref
    increments = tool_projection_logical_usage(
        reconciled.projected_result.artifact_bundle,
        previous_bundle=first.projected_result.artifact_bundle,
    )
    assert reconciled.measurement_binding.cumulative_usage == add_known_usage(
        case.backend.reconciled.cumulative_usage, **increments
    )
    reopened = B03DurableToolAttemptLedger(store=case.store, execution_id=EXECUTION_ID)
    assert reopened.read_pair(first.pair_ref) == first
    final = reopened.read(case.attempt_ref)
    assert final.call_result_pair == reconciled
    assert _verify(reopened, final) is not None
    assert case.gateway.reconcile(**reconcile_call) == reconciled
    assert case.backend.execute_count == 1
    # Reusing an unchanged projection does not create another logical product.
    bundle = reconciled.projected_result.artifact_bundle
    assert tool_projection_logical_usage(
        bundle, previous_bundle=bundle
    ) == tool_projection_logical_usage(bundle)


def test_projection_verifier_recomputes_usage_and_preserves_legacy_method(
    tmp_path: Path,
) -> None:
    case = _case(tmp_path)
    record = case.ledger.read(case.attempt_ref)
    ledger = InMemoryToolAttemptLedger()
    forged_binding = _rebind_usage(
        record.measurement_binding,
        cumulative_usage=add_known_usage(
            record.measurement_binding.cumulative_usage, artifact_bytes=1
        ),
    )
    forged = type(record).model_construct(
        **{**record.__dict__, "measurement_binding": forged_binding}
    )
    ledger._records[case.attempt_ref] = forged
    assert _verify(ledger, forged) is None
    source = record.measurement_binding.provenance[-1]
    values = source.model_dump(mode="python", exclude={"provenance_sha256"})
    values["source_receipt_sha256"] = "0" * 64
    wrong_source = type(source)(**values, provenance_sha256=canonical_sha256(values))
    forged_binding = _rebind_usage(
        record.measurement_binding,
        provenance=(*record.measurement_binding.provenance[:-1], wrong_source),
    )
    forged = type(record).model_construct(
        **{**record.__dict__, "measurement_binding": forged_binding}
    )
    ledger._records[case.attempt_ref] = forged
    assert _verify(ledger, forged) is None

    # Historical backend-only evidence is interpreted by its original method.
    old_usage = record.backend_outcome.cumulative_usage
    projected = record.projected_result
    old_result = projected.result.model_copy(
        update={
            "measured_usage": old_usage,
            "measured_cost": BudgetVector(**old_usage.known_values()),
        }
    )
    values = projected.model_dump(mode="python", exclude={"projected_result_sha256"})
    values.update(result=old_result, lossless_measurement=old_usage)
    old_projected = ProjectedToolResult(
        **values, projected_result_sha256=canonical_sha256(values)
    )
    old_binding = _rebind_usage(
        record.measurement_binding,
        result_sha256=old_projected.projected_result_sha256,
        cumulative_usage=old_usage,
        provenance=record.backend_outcome.measurement_provenance,
    )
    old_record = type(record).model_construct(
        **{
            **record.__dict__,
            "measurement_binding": old_binding,
            "projected_result": old_projected,
        }
    )
    ledger._records[case.attempt_ref] = old_record
    assert _verify(ledger, old_record) is not None


def test_backend_sixteen_sources_leave_exactly_one_controller_slot(
    tmp_path: Path,
) -> None:
    case = _case(tmp_path, source_count=16)
    binding = case.pair.measurement_binding
    assert len(binding.provenance) == 17
    assert _verify(case.ledger, case.ledger.read(case.attempt_ref)) is not None
    with pytest.raises(ValidationError, match="16 backend and one projection"):
        _rebind_usage(
            binding, provenance=(*binding.provenance[:-1], binding.provenance[0])
        )
    values = case.backend.outcome.model_dump(mode="python", exclude={"outcome_sha256"})
    values["measurement_provenance"] = (
        *values["measurement_provenance"],
        values["measurement_provenance"][0],
    )
    with pytest.raises(ValidationError, match="at most 16"):
        ToolBackendOutcome.create(**values)


def test_tool_result_reservation_covers_both_reconciliation_products() -> None:
    policy = default_tool_output_projection_policy()
    assert tool_result_reservation_bytes(
        canonical_max_bytes=100,
        policy=policy,
        backend_artifact_max_bytes=7,
        backend_database_write_max_bytes=11,
    ) == {
        "artifact_bytes": 207,
        "model_projection_bytes": 2 * policy.model_max_bytes,
        "ui_projection_bytes": 2 * policy.ui_max_bytes,
        "database_write_bytes": 11 + 2 * policy.ledger_max_bytes,
    }
