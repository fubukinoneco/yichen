from types import SimpleNamespace

import pytest

from core.beichen_hub.contracts import HubRunStatus, ResponseDeliveryStatus
from core.beichen_hub.contracts.common import response_id_for_emission
from core.beichen_hub.framework_media_retention import read_media_retention


def fixture(status=HubRunStatus.RUNNING, responses=(), intent=None):
    attachment_id = "att_" + "a" * 32
    ref = {"version": 1, "media_id": "b" * 32, "sha256": "c" * 64, "byte_length": 128,
           "mime_type": "image/png", "width": 2, "height": 3, "animated": False}
    content = {"version": 1, "parts": [{"kind": "attachment", "part_id": "image", "attachment": {
        "media_ref": ref, "display_name": "image.png", "metadata": {}}}]}
    record = SimpleNamespace(state=SimpleNamespace(run_id="run-original", status=status),
        root_event=SimpleNamespace(metadata={"pdi_content_v1": content}, payload=SimpleNamespace(content=[
            SimpleNamespace(attachment=SimpleNamespace(attachment_id=attachment_id))])), terminal_response_intent=intent)
    runtime = SimpleNamespace(get_run_record=lambda run: record if run == "run-original" else (_ for _ in ()).throw(KeyError(run)),
                              inspect_run_responses=lambda run: responses)
    state = SimpleNamespace(
        run_repository=SimpleNamespace(formal_artifact_related_runs=lambda runs: tuple(runs),
            formal_artifact_recovery_metadata=lambda run: {"status": status.value, "leased": False}),
        agent_sessions=SimpleNamespace(formal_artifact_recovery_metadata=lambda run, **kwargs: {"exists": False, "payload_bytes": 0}),
        response_outbox=SimpleNamespace(formal_artifact_recovery_metadata=lambda run: {"protected": False}),
        tool_executions=SimpleNamespace(release_blockers_for_runs=lambda runs: ()),
    )
    service = SimpleNamespace(application=SimpleNamespace(runtime=runtime, runtime_state=state,
        runtime_evidence=SimpleNamespace(trace_repository=SimpleNamespace(
            formal_artifact_recovery_metadata=lambda run: {"protected": False}))))
    return service, {"run_id": "run-original", "attachment_id": attachment_id, "sha256": ref["sha256"]}


@pytest.mark.parametrize("status", list(HubRunStatus))
def test_only_original_run_terminal_states_can_release_media(status):
    service, request = fixture(status)
    result = read_media_retention(service, request)
    assert result["releasable"] is (status in {HubRunStatus.COMPLETED, HubRunStatus.FAILED,
                                             HubRunStatus.CANCELLED, HubRunStatus.TIMED_OUT})
    assert result["run_status"] == status.value


@pytest.mark.parametrize("status", list(ResponseDeliveryStatus))
def test_pending_or_unknown_publication_keeps_even_completed_input(status):
    response = SimpleNamespace(response_id="response", status=status)
    service, request = fixture(HubRunStatus.COMPLETED, [response])
    result = read_media_retention(service, request)
    assert result["releasable"] is (status == ResponseDeliveryStatus.DELIVERED)


def test_terminal_intent_without_original_outbox_commit_is_not_released():
    intent = SimpleNamespace(emission_key="terminal")
    service, request = fixture(HubRunStatus.FAILED, intent=intent)
    assert read_media_retention(service, request)["releasable"] is False
    service.application.runtime.inspect_run_responses = lambda run: [SimpleNamespace(
        response_id=response_id_for_emission(run, "terminal"), status=ResponseDeliveryStatus.DELIVERED)]
    assert read_media_retention(service, request)["releasable"] is True


@pytest.mark.parametrize("patch", [{"run_id": "missing"}, {"attachment_id": "att_" + "d" * 32}, {"sha256": "e" * 64}, {"unknown": True}])
def test_missing_or_mismatched_owner_evidence_is_never_terminal(patch):
    service, request = fixture(HubRunStatus.COMPLETED)
    with pytest.raises((ValueError, KeyError)):
        read_media_retention(service, {**request, **patch})


def test_owner_read_failure_is_not_a_successful_release_receipt():
    service, request = fixture(HubRunStatus.COMPLETED)
    def unavailable(run):
        raise OSError("synthetic owner offline")
    service.application.runtime.inspect_run_responses = unavailable
    with pytest.raises(OSError):
        read_media_retention(service, request)


def test_a_different_original_run_cannot_issue_this_attachments_release_evidence():
    service, request = fixture(HubRunStatus.COMPLETED)
    service.application.runtime.get_run_record(request["run_id"]).state.run_id = "another-run"
    with pytest.raises(ValueError, match="framework.media_retention_scope_invalid"):
        read_media_retention(service, request)


@pytest.mark.parametrize("owner", ["run_repository", "agent_sessions", "response_outbox", "tool_executions", "trace_repository"])
@pytest.mark.parametrize("failure", ["missing", "unavailable", "unknown"])
def test_original_recovery_owner_failure_holds_even_delivered_terminal_media(owner, failure):
    service, request = fixture(HubRunStatus.COMPLETED)
    parent = service.application.runtime_evidence if owner == "trace_repository" else service.application.runtime_state
    if failure == "missing":
        delattr(parent, owner)
    else:
        repository = getattr(parent, owner)
        name = "release_blockers_for_runs" if owner == "tool_executions" else "formal_artifact_recovery_metadata"
        def unavailable(*args, **kwargs):
            raise OSError("synthetic recovery owner unavailable")
        setattr(repository, name, unavailable if failure == "unavailable" else lambda *args, **kwargs: None)
    result = read_media_retention(service, request)
    assert result["responses_settled"] is True
    assert result["releasable"] is False


@pytest.mark.parametrize("root", ["leased", "pending", "pending_tool_deliveries", "model_result_recovery_required",
                                  "pending_formal_delivery", "formal_material_checkpoint_required"])
def test_original_session_recovery_roots_hold_terminal_media(root):
    service, request = fixture(HubRunStatus.COMPLETED)
    session = {"exists": True, "leased": False, "pending": False, "pending_tool_deliveries": False,
               "model_result_recovery_required": False, "pending_formal_delivery": False,
               "formal_material_checkpoint_required": False, "payload_bytes": 10}
    service.application.runtime_state.agent_sessions.formal_artifact_recovery_metadata = lambda run, **kwargs: session
    assert read_media_retention(service, request)["releasable"] is True
    session[root] = True
    assert read_media_retention(service, request)["releasable"] is False


@pytest.mark.parametrize("root", ["continuation", "run_lease", "run_changed", "outbox", "model_result", "tool_effect"])
def test_other_original_holders_are_not_replaced_by_media_cache_ttl(root):
    service, request = fixture(HubRunStatus.COMPLETED)
    state = service.application.runtime_state
    if root == "continuation":
        state.run_repository.formal_artifact_related_runs = lambda runs: (*runs, "unknown-continuation")
    elif root in {"run_lease", "run_changed"}:
        state.run_repository.formal_artifact_recovery_metadata = lambda run: {
            "status": "running" if root == "run_changed" else "completed", "leased": root == "run_lease"}
    elif root == "outbox":
        state.response_outbox.formal_artifact_recovery_metadata = lambda run: {"protected": True}
    elif root == "model_result":
        service.application.runtime_evidence.trace_repository.formal_artifact_recovery_metadata = lambda run: {"protected": True}
    else:
        state.tool_executions.release_blockers_for_runs = lambda runs: ("unresolved-effect",)
    assert read_media_retention(service, request)["releasable"] is False
