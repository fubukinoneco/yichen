"""Read-only native byte-retention evidence from the existing Framework Run."""
from __future__ import annotations

import re

from .contracts import HubRunStatus, ResponseDeliveryStatus
from .contracts.common import response_id_for_emission
from .framework_content import content_attachments

_TERMINAL = {HubRunStatus.COMPLETED, HubRunStatus.FAILED, HubRunStatus.CANCELLED, HubRunStatus.TIMED_OUT}
_SESSION_ROOTS = ("pending", "pending_tool_deliveries", "model_result_recovery_required",
                  "pending_formal_delivery", "formal_material_checkpoint_required")
_MAXIMUM_SESSION_BYTES = 32 * 1024 * 1024


def _recovery_roots_clear(application, record) -> bool:
    # Reuse the same original owners as FormalArtifactRecoveryProbe. A terminal
    # Run alone does not close its session, continuation or recovery references.
    try:
        state = application.runtime_state
        run_id = record.state.run_id
        related = state.run_repository.formal_artifact_related_runs((run_id,))
        if not isinstance(related, tuple) or any(item != run_id for item in related):
            return False
        run = state.run_repository.formal_artifact_recovery_metadata(run_id)
        if (not isinstance(run, dict) or run.get("leased") is not False
                or run.get("status") != record.state.status.value):
            return False
        session = state.agent_sessions.formal_artifact_recovery_metadata(
            run_id, maximum_payload_bytes=_MAXIMUM_SESSION_BYTES)
        if (not isinstance(session, dict) or type(session.get("payload_bytes")) is not int
                or not 0 <= session["payload_bytes"] <= _MAXIMUM_SESSION_BYTES):
            return False
        if session.get("exists") is False:
            if session["payload_bytes"] != 0:
                return False
        elif (session.get("exists") is not True or session.get("leased") is not False
              or any(session.get(key) is not False for key in _SESSION_ROOTS)):
            return False
        if state.response_outbox.formal_artifact_recovery_metadata(run_id).get("protected") is not False:
            return False
        if application.runtime_evidence.trace_repository.formal_artifact_recovery_metadata(run_id).get("protected") is not False:
            return False
        return state.tool_executions.release_blockers_for_runs((run_id,)) == ()
    except Exception:
        return False


def _run_release_evidence(application, record) -> dict:
    responses = application.runtime.inspect_run_responses(record.state.run_id)
    settled = all(item.status == ResponseDeliveryStatus.DELIVERED for item in responses)
    intent = record.terminal_response_intent
    if intent is not None and response_id_for_emission(record.state.run_id, intent.emission_key) not in {
            item.response_id for item in responses}:
        settled = False
    return {"run_status": record.state.status.value, "responses_settled": settled,
            "releasable": record.state.status in _TERMINAL and settled
                          and _recovery_roots_clear(application, record)}


def maintain_chart_sources(service, payload: dict) -> dict:
    if not isinstance(payload, dict) or set(payload) != {"cursor"}:
        raise ValueError("framework.chart_maintenance_scope_invalid")

    def releasable(run_id: str) -> bool:
        try:
            record = service.application.runtime.get_run_record(run_id)
            return (record.state.run_id == run_id
                    and _run_release_evidence(service.application, record)["releasable"] is True)
        except Exception:
            return False

    return service.application.data_chart_service.maintain_sources(releasable, cursor=payload["cursor"])


def read_media_retention(service, payload: dict) -> dict:
    outgoing = isinstance(payload, dict) and payload.get("version") == 2
    chart = outgoing and payload.get("kind") == "generated_chart"
    expected = {"version", "run_id", "tool_execution_id", "request_id", "snapshot_id", "attachment_id", "sha256"} if outgoing else {"run_id", "attachment_id", "sha256"}
    if chart:
        expected.add("kind")
    if (not isinstance(payload, dict) or set(payload) != expected
            or not isinstance(payload["run_id"], str) or not 1 <= len(payload["run_id"]) <= 128
            or not isinstance(payload["attachment_id"], str)
            or re.fullmatch(r"att_[0-9a-f]{32}", payload["attachment_id"]) is None
            or not isinstance(payload["sha256"], str)
            or re.fullmatch(r"[0-9a-f]{64}", payload["sha256"]) is None):
        raise ValueError("framework.media_retention_scope_invalid")
    if outgoing and (type(payload["version"]) is not int
            or not isinstance(payload["request_id"], str) or re.fullmatch(r"[0-9a-f]{64}", payload["request_id"]) is None
            or not isinstance(payload["snapshot_id"], str) or re.fullmatch(r"[0-9a-f]{32}", payload["snapshot_id"]) is None
            or payload["tool_execution_id"] is not None and (not isinstance(payload["tool_execution_id"], str)
                or not 1 <= len(payload["tool_execution_id"]) <= 128)):
        raise ValueError("framework.media_retention_scope_invalid")
    runtime = service.application.runtime
    record = runtime.get_run_record(payload["run_id"])
    if record.state.run_id != payload["run_id"]:
        raise ValueError("framework.media_retention_scope_invalid")
    if outgoing:
        owner = service.application.data_chart_service if chart else service.application.meme_library
        owns = owner.owns_source_retention(payload) if chart else owner.owns_snapshot_retention(payload)
        if not owns:
            raise ValueError("framework.media_retention_scope_invalid")
    else:
        event = record.root_event
        descriptors = content_attachments(event.metadata.get("pdi_content_v1"))
        inputs = [part.attachment for part in event.payload.content if getattr(part, "attachment", None) is not None]
        if (len(inputs) != len(descriptors) or not any(
                item.attachment_id == payload["attachment_id"] and descriptor["media_ref"]["sha256"] == payload["sha256"]
                for item, descriptor in zip(inputs, descriptors))):
            raise ValueError("framework.media_retention_scope_invalid")
    return {"version": 1, **payload, **_run_release_evidence(service.application, record)}
