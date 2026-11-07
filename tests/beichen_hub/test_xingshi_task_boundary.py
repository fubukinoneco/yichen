from __future__ import annotations

import hashlib
import json
import sqlite3
import threading
from dataclasses import replace
from types import SimpleNamespace

import pytest
from pydantic import ValidationError

from core.beichen_hub.command_router import CommandRoutingProcessor
from core.beichen_hub.contracts import HubRunStatus, new_invocation_id, new_run_id
from core.beichen_hub.conversation_history import ConversationHistoryStore
from core.beichen_hub.information_control import (
    GovernanceProjection, IdentityProjection, LegacyInboundEventAdapter,
    ProjectionEvidence, ProjectionStatus, build_final_inbound,
)
from core.beichen_hub.prompting import JsonPersonaStateStore, PromptManager, PromptingConfig
from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub.sidecar_application import (
    CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION,
    CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION,
    CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION,
    CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION,
    CONNECTOR_INGRESS_HOST_INSTALL_OPERATION,
    SidecarApplicationRuntime,
)
from core.beichen_hub.sidecar_protocol import SidecarRequest
from core.beichen_hub.xingshi_boundary_pending import (
    DESKTOP_HISTORY_WORKSPACE, TASK_BOUNDARY_PROVIDER,
    TaskBoundaryPendingError, TaskBoundaryPendingRepository, task_boundary_history_session,
)
from core.beichen_hub.xingshi_notice_policy import (
    XINGSHI_NOTICE_OPERATION, XingshiNotice, build_xingshi_notice_event,
    is_trusted_xingshi_task_boundary, task_boundary_notice_text,
)
from core.beichen_hub.xingshi_graph.formal_analysis import formal_task_boundary_requirements

from .runtime_factories import message_event
from .test_self_repair_dispatch import _NotebookDialogueScript, _scripted_final
from .test_sidecar_application import (
    CaptureResponder, _TrustedActivityHostGateway, _pin_test_primary_chat, resource_fixture,
)

_RUN_ID = "xrun_" + "d" * 32
_JOB_ID = "xjob_" + "e" * 32


def boundary_notice(phase="start", *, state="completed", queue_revision=9, task_kind="weekly_journal", user_closed_failed_attempt=False):
    data = {
        "schema_version": 1, "database_workspace_id": "database-workspace",
        "formal_run_id": _RUN_ID, "queue_job_id": _JOB_ID, "generation": 1,
        "phase": phase, "phase_version": 1, "task_kind": task_kind, "period_key": "2026-W40",
        "trigger_kind": "manual", "timezone_name": "Asia/Hong_Kong",
        "window_start_unix_ms": 1, "window_end_exclusive_unix_ms": 2,
        "graph_id": "graph", "graph_hash": "a" * 64, "prompt_bundle_hash": "b" * 64,
        "source_selection": None,
    }
    suffix = "1"
    if phase == "end":
        success = state in {"completed", "completed_noop"}
        error = None if success or (state == "cancelled" and not user_closed_failed_attempt) else "xingshi.formal.model_failed"
        receipt_id, result_hash = ("receipt-one", "c" * 64) if success else (None, None)
        identity = (
            f"receipt\0{receipt_id}\0{result_hash}" if success
            else f"terminal\0{_JOB_ID}\0{queue_revision}\0{state}\0{error or ''}"
        )
        if user_closed_failed_attempt:
            cancellation_identity = "\0".join(("formal_cancel", _RUN_ID, "1", "9", "xingshi.formal.cancel.user"))
            cancellation_hash = hashlib.sha256(cancellation_identity.encode()).hexdigest()
            data.update({
                "formal_state": "cancelled", "queue_state": "failed",
                "formal_cancellation_reason": "xingshi.formal.cancel.user",
                "formal_cancellation_revision": 9, "formal_cancellation_sha256": cancellation_hash,
            })
            identity = f"failed_queue_formal_cancel\0{_JOB_ID}\0{queue_revision}\0{error}\0{cancellation_hash}"
        suffix = hashlib.sha256(identity.encode()).hexdigest()
        data.update({
            "terminal_revision": 9, "terminal_queue_revision": None if success else queue_revision,
            "outcome_id": suffix, "state": state, "receipt_id": receipt_id,
            "result_sha256": result_hash, "commit_ids": ["commit-one"] if success else [],
            "commit_observation": "completion_receipt" if success else "unknown_without_completion_receipt",
            "receipt_summary": {"commit_count": 1, "completed_at_unix_ms": 2} if success else None,
            "summary": "真实完成" if success else "真实失败或取消",
            "failure_stage": "model" if state == "failed" or user_closed_failed_attempt else None,
            "error_code": error,
            "watermark": {"state": "available", "current_source_ingest_cursor": "42"},
        })
    source_id = f"{_RUN_ID}:1:{phase}:{suffix}"
    kind = f"task_boundary_{phase}"
    identity = "\0".join((kind, "owner", "workspace", source_id))
    return XingshiNotice.model_validate({
        "schema_version": 1, "kind": kind, "source_id": source_id,
        "notice_id": hashlib.sha256(identity.encode()).hexdigest(),
        "actor_id": "owner", "workspace_id": "workspace",
        "recorded_at_unix_ms": 1_789_300_000_000, "data": data,
    })


def trusted_boundary_event(notice):
    event = build_xingshi_notice_event(notice)
    return event.model_copy(update={"source": event.source.model_copy(update={"metadata": {
        **event.source.metadata,
        "beichen_trusted_host_scope": {"owner_id": "owner", "principal_id": "native-owner",
            "workspace_id": "workspace", "desktop_session_id": "desktop", "desktop_worker_generation": 1},
    }})})


@pytest.mark.parametrize("queue_state", ["failed", "cancelled"])
def test_committed_cognition_tail_keeps_receipt_and_has_distinct_idempotent_end(queue_state, tmp_path):
    original = boundary_notice("end", task_kind="daily_cognition_and_temporary_knowledge")
    body = original.model_dump(mode="json")
    data = body["data"]
    data.update({"task_outcome": queue_state, "queue_state": queue_state,
        "terminal_queue_revision": 13,
        "tail_failure_stage": "05-finalize" if queue_state == "failed" else None,
        "tail_error_code": "notebook.reflection_failed" if queue_state == "failed" else None})
    identity = f"committed_tail\0{data['receipt_id']}\0{data['result_sha256']}\0{_JOB_ID}\0{13}\0{queue_state}"
    data["outcome_id"] = hashlib.sha256(identity.encode()).hexdigest()
    body["source_id"] = f"{_RUN_ID}:1:end:{data['outcome_id']}"
    body["notice_id"] = hashlib.sha256("\0".join((body["kind"], "owner", "workspace", body["source_id"])).encode()).hexdigest()
    notice = XingshiNotice.model_validate(body)
    assert notice.data["state"] == "completed"
    assert notice.data["receipt_id"] == original.data["receipt_id"]
    assert notice.data["commit_ids"] == original.data["commit_ids"]
    assert notice.notice_id != original.notice_id
    assert XingshiNotice.model_validate(notice.model_dump(mode="json")) == notice
    for field, bad in [("task_kind", "monthly_backup"), ("queue_state", "cancelled" if queue_state == "failed" else "failed"),
            ("terminal_queue_revision", None), ("receipt_id", None)]:
        forged = {**body, "data": {**data, field: bad}}
        with pytest.raises(ValidationError):
            XingshiNotice.model_validate(forged)
    repository = TaskBoundaryPendingRepository(tmp_path)
    start = boundary_notice(task_kind="daily_cognition_and_temporary_knowledge")
    repository.prepare(start, task_boundary_notice_text(start), trusted_scope_validated=True)
    repository.mark_ready(start)
    repository.prepare(notice, task_boundary_notice_text(notice), trusted_scope_validated=True)
    repository.mark_ready(notice)
    assert repository.completion_candidates() == [], "tail failure/cancellation never expands success-only artifact GC"
    assert len(repository.pending_fragments("owner", "workspace", max_fragments=8, max_characters=32_768)) == 2


def boundary_final_standard_fixture():
    """Pure synthetic cross-language source contract, with no application data."""
    event = trusted_boundary_event(boundary_notice())
    normalized = LegacyInboundEventAdapter().adapt(event)
    evidence = (ProjectionEvidence(provider="boundary-test", evidence_id="synthetic-source"),)
    return build_final_inbound(
        normalized, received_at=event.occurred_at, standardized_at=event.occurred_at,
        experience_order=1, source_revision="boundary-test-v1",
        identity=IdentityProjection(status=ProjectionStatus.NOT_REQUESTED, revision="1", evidence=evidence),
        governance=GovernanceProjection(status=ProjectionStatus.NOT_REQUESTED, revision="1", evidence=evidence),
    )


def test_only_authenticated_canonical_boundary_gets_non_formal_source_marker():
    event = trusted_boundary_event(boundary_notice())
    final = boundary_final_standard_fixture()
    marker = next(item for item in final.extensions if item.type_name == "task_boundary_audit")
    assert final.category == "system_notification" and final.direction == "inbound"
    assert final.path.stable_endpoint == "module:beichen.xingshi.notice"
    assert final.path.activity_scope == "activity:xingshi-notice:owner:workspace"
    assert final.actor.kind == "service" and final.actor.channel_account_id == "beichen.xingshi.notice"
    assert final.source_proof.normalization_version == "legacy-inbound-event-v1"
    assert final.content[0].text == event.payload.data["frozen_boundary_text"]
    assert hashlib.sha256(final.content[0].text.encode("utf-8")).hexdigest() == marker.value["frozen_boundary_text_sha256"]
    assert marker.value["notice_id"] == boundary_notice().notice_id
    for forged in [
        build_xingshi_notice_event(boundary_notice()),
        event.model_copy(update={"source": event.source.model_copy(update={"adapter": "external"})}),
        event.model_copy(update={"metadata": {**event.metadata, "another_flag": True}}),
    ]:
        assert not is_trusted_xingshi_task_boundary(forged)
        assert all(item.type_name != "task_boundary_audit" for item in LegacyInboundEventAdapter().adapt(forged).extensions)


@pytest.mark.parametrize("task_kind", [
    "daily_event", "daily_cognition_and_temporary_knowledge",
    "daily_relationship_and_organization", "weekly_journal", "monthly_journal", "yearly_journal",
])
def test_complete_boundary_requirements_reuse_the_authoritative_task_rules(task_kind):
    notice = boundary_notice(task_kind=task_kind)
    text = task_boundary_notice_text(notice)
    assert formal_task_boundary_requirements(task_kind) in text
    assert "requirements_sha256" in text and "requirements_version" in text
    assert len(text.encode("utf-8")) <= 32_768
    event = trusted_boundary_event(notice)
    assert is_trusted_xingshi_task_boundary(event)
    assert CommandRoutingProcessor._is_silent_event(SimpleNamespace(trigger_event=event))
    assert event.reply_target is None
    assert event.metadata["audit_only"] is True and event.metadata["non_formal"] is True


def _selection_notice(count):
    original = {"source_ids": [f"source-{index}" for index in range(count)]}
    payload = boundary_notice().model_dump(mode="json")
    payload["data"]["source_selection"] = {
        "schema_version": 1, "selection_mode": "source_ids",
        "start_at": None, "end_before": None, "source_id_count": count,
        "selection_sha256": hashlib.sha256(json.dumps(original, sort_keys=True, ensure_ascii=False, separators=(",", ":")).encode()).hexdigest(),
        "full_selection_run_id": _RUN_ID, "selection_read_operation": "xingshi.formal.get",
        "selection_read_path": "run.source_selection", "source_ids": original["source_ids"] if count <= 16 else None,
        "source_ids_omitted": count > 16, "identifiers_are_not_read_evidence": True,
    }
    return XingshiNotice.model_validate(payload)


@pytest.mark.parametrize("count", [16, 17, 100_000])
def test_source_selection_projection_keeps_full_requirements_without_copying_large_id_sets(count):
    notice = _selection_notice(count)
    text = task_boundary_notice_text(notice)
    assert formal_task_boundary_requirements("weekly_journal") in text
    assert "现有本地受身份保护" in text and "不是完整材料" in text
    assert "这不表示当前普通模型的工具目录暴露该入口" in text
    assert "已绑定的formal.read" in text
    assert len(text.encode()) <= 32_768
    event = trusted_boundary_event(notice)
    assert is_trusted_xingshi_task_boundary(event)
    marker = next(item for item in LegacyInboundEventAdapter().adapt(event).extensions if item.type_name == "task_boundary_audit")
    assert marker.value["notice_id"] == notice.notice_id
    assert notice.data["source_selection"]["source_id_count"] == count


@pytest.mark.parametrize("updates", [
    {"full_selection_run_id": "another-run"}, {"source_id_count": 17},
    {"source_ids_omitted": True}, {"selection_sha256": "0" * 64},
    {"identifiers_are_not_read_evidence": False}, {"selection_read_operation": "formal.read"},
])
def test_source_selection_projection_rejects_false_scope_precision_or_read_claims(updates):
    payload = _selection_notice(16).model_dump(mode="json")
    payload["data"]["source_selection"].update(updates)
    with pytest.raises(ValidationError):
        XingshiNotice.model_validate(payload)


@pytest.mark.parametrize("updates", [
    {"receipt_id": None}, {"receipt_summary": None}, {"error_code": "xingshi.false_success"},
    {"watermark": None}, {"outcome_id": "0" * 64}, {"phase": "start"}, {"commit_observation": "unknown_without_completion_receipt"},
])
def test_boundary_rejects_missing_or_contradictory_terminal_evidence(updates):
    payload = boundary_notice("end").model_dump(mode="json")
    payload["data"].update(updates)
    with pytest.raises(ValidationError):
        XingshiNotice.model_validate(payload)


def test_failure_retry_and_success_have_distinct_identities_but_revision_drift_does_not():
    failed = boundary_notice("end", state="failed")
    retried = boundary_notice("end", state="failed", queue_revision=13)
    success = boundary_notice("end")
    assert len({failed.notice_id, retried.notice_id, success.notice_id}) == 3
    payload = success.model_dump(mode="json")
    payload["data"]["terminal_revision"] += 1
    assert XingshiNotice.model_validate(payload).notice_id == success.notice_id
    payload = failed.model_dump(mode="json")
    payload["data"]["terminal_queue_revision"] = None
    with pytest.raises(ValidationError):
        XingshiNotice.model_validate(payload)


def test_user_closed_failed_period_keeps_the_actual_failed_attempt_and_separate_cancellation_proof(tmp_path):
    start = boundary_notice()
    failed = boundary_notice("end", state="failed")
    closed = boundary_notice("end", state="cancelled", user_closed_failed_attempt=True)
    cancelled = boundary_notice("end", state="cancelled")
    assert len({failed.notice_id, closed.notice_id, cancelled.notice_id}) == 3
    assert closed.data["state"] == closed.data["formal_state"] == "cancelled"
    assert closed.data["queue_state"] == "failed"
    assert closed.data["error_code"] == failed.data["error_code"]
    assert closed.data["commit_observation"] == "unknown_without_completion_receipt"
    event = trusted_boundary_event(closed)
    assert is_trusted_xingshi_task_boundary(event)
    assert CommandRoutingProcessor._is_silent_event(SimpleNamespace(trigger_event=event))
    marker = next(item for item in LegacyInboundEventAdapter().adapt(event).extensions if item.type_name == "task_boundary_audit")
    assert marker.value["outcome_id"] == closed.data["outcome_id"]
    repository = TaskBoundaryPendingRepository(tmp_path)
    for notice in (start, failed, closed):
        repository.prepare(notice, task_boundary_notice_text(notice))
        repository.mark_ready(notice)
    fragments = repository.pending_fragments("owner", "workspace", max_fragments=8, max_characters=32_768)
    assert [item.metadata["notice_id"] for item in fragments] == [start.notice_id, failed.notice_id, closed.notice_id]


@pytest.mark.parametrize("updates", [
    {"formal_state": None}, {"queue_state": "cancelled"}, {"formal_cancellation_reason": "another.reason"},
    {"formal_cancellation_revision": 10}, {"formal_cancellation_sha256": "0" * 64},
    {"error_code": None}, {"failure_stage": None}, {"state": "failed"},
])
def test_user_closed_failed_period_rejects_unproved_or_contradictory_cancellation(updates):
    payload = boundary_notice("end", state="cancelled", user_closed_failed_attempt=True).model_dump(mode="json")
    payload["data"].update(updates)
    with pytest.raises(ValidationError):
        XingshiNotice.model_validate(payload)


def test_pending_query_is_read_only_ordered_scoped_and_restart_safe(tmp_path):
    repository = TaskBoundaryPendingRepository(tmp_path)
    start, end = boundary_notice(), boundary_notice("end")
    with pytest.raises(TaskBoundaryPendingError, match="boundary_start_missing"):
        repository.prepare(end, "end full facts")
    assert repository.prepare(start, "start full requirements") is False
    assert repository.pending_fragments("owner", "workspace", max_fragments=8, max_characters=1000) == []
    repository.mark_ready(start)
    repository.prepare(end, "end full facts")
    repository.mark_ready(end)
    assert repository.prepare(start, "different code-version render") is True
    assert repository.pending_fragments("other", "workspace", max_fragments=8, max_characters=1000) == []
    assert repository.pending_fragments("owner", "workspace", max_fragments=8, max_characters=1) == []
    repository = TaskBoundaryPendingRepository(tmp_path)
    fragments = repository.pending_fragments("owner", "workspace", max_fragments=8, max_characters=1000)
    assert [item.metadata["phase"] for item in fragments] == ["start", "end"]
    assert all(item.metadata["audit_only"] and item.metadata["non_formal"] for item in fragments)
    assert repository.acknowledge_fragments(fragments[:1], str(new_invocation_id())) == 1
    assert repository.acknowledge_fragments(fragments[:1], str(new_invocation_id())) == 0
    assert repository.prepare(start, "retry cannot resurrect consumed text") is True
    remaining = repository.pending_fragments("owner", "workspace", max_fragments=8, max_characters=1000)
    assert [item.metadata["phase"] for item in remaining] == ["end"]
    failed = boundary_notice("end", state="failed")
    repository.prepare(failed, "another real terminal outcome")
    repository.mark_ready(failed)
    assert len(repository.pending_fragments("owner", "workspace", max_fragments=8, max_characters=1000)) == 2


def _scoped_event():
    event = message_event("boundary-normal-input", text="normal user input")
    return event.model_copy(update={"source": event.source.model_copy(update={"metadata": {
        **event.source.metadata,
        "beichen_trusted_host_scope": {"owner_id": "owner", "workspace_id": "workspace"},
    }})})


def test_only_final_retained_normal_model_context_consumes_pending_notices(tmp_path):
    repository = TaskBoundaryPendingRepository(tmp_path)
    for notice, text in [(boundary_notice(), "START_COMPLETE_REQUIREMENTS"), (boundary_notice("end"), "END_REAL_FACTS")]:
        repository.prepare(notice, text)
        repository.mark_ready(notice)
    manager = PromptManager(
        config=PromptingConfig(), persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
        task_boundary_repository=repository,
    )
    event = _scoped_event()
    frozen = manager.freeze(root_event=event, trigger_event=event, run_id=new_run_id(), invocation_id=new_invocation_id())
    assert len(frozen.context.selected) == 2
    assert all(item.fragment.provider_id == TASK_BOUNDARY_PROVIDER for item in frozen.context.selected)
    trimmed = manager.drop_lowest_priority_context_fragment(frozen)
    assembly = manager.assemble_frozen(trimmed, persist_snapshot=False)
    assert "START_COMPLETE_REQUIREMENTS" in assembly.snapshot.system_prompt
    assert "END_REAL_FACTS" not in assembly.snapshot.system_prompt
    assert len(repository.pending_fragments("owner", "workspace", max_fragments=8, max_characters=1000)) == 2
    assert manager.acknowledge_model_context(assembly, []) == 0
    assert manager.acknowledge_model_context(assembly, assembly.messages) == 1
    remaining = repository.pending_fragments("owner", "workspace", max_fragments=8, max_characters=1000)
    assert len(remaining) == 1 and remaining[0].metadata["phase"] == "end"
    formal = event.model_copy(update={"source": event.source.model_copy(update={"metadata": {
        **event.source.metadata, "context_policy": "formal_input_only",
    }})})
    for current, auxiliary in [(formal, False), (event, True)]:
        assembly = manager.assemble(root_event=current, trigger_event=current, run_id=new_run_id(),
            invocation_id=new_invocation_id(), auxiliary_attention=auxiliary, persist_snapshot=False)
        assert "END_REAL_FACTS" not in assembly.snapshot.system_prompt
        assert manager.acknowledge_model_context(assembly, assembly.messages) == 0


def test_old_native_history_migrates_system_role_without_losing_payload_sequence_or_cursors(tmp_path):
    store = ConversationHistoryStore(tmp_path)
    store.record_message(workspace_id="workspace", actor_id="owner", session_id="session",
        message_id="old-user", request_id="old-request", role="user", text="existing user text",
        attachments=[], created_at_unix_ms=1)
    with sqlite3.connect(store._path) as connection:
        definition = connection.execute("SELECT sql FROM sqlite_master WHERE name='conversation_messages'").fetchone()[0]
        connection.execute("PRAGMA writable_schema=ON")
        connection.execute("UPDATE sqlite_master SET sql=? WHERE name='conversation_messages'", (
            definition.replace("'user', 'assistant', 'system'", "'user', 'assistant'"),
        ))
        connection.execute("PRAGMA writable_schema=OFF")
        connection.execute("UPDATE sqlite_sequence SET seq=42 WHERE name='conversation_messages'")
    store = ConversationHistoryStore(tmp_path)
    store.record_message(workspace_id="workspace", actor_id="owner", session_id="session",
        message_id="new-system", request_id="new-request", role="system", text="real task notification",
        attachments=[], created_at_unix_ms=2)
    with sqlite3.connect(store._path) as connection:
        rows = connection.execute("SELECT sequence, role, text FROM conversation_messages ORDER BY sequence").fetchall()
    assert rows == [(1, "user", "existing user text"), (43, "system", "real task notification")]
    messages = store.list_messages(workspace_id="workspace", actor_id="owner", session_id="session")
    assert [item["role"] for item in messages["messages"]] == ["user", "system"]


def test_real_hub_boundary_delivery_is_silent_idempotent_and_next_normal_input_consumes_it(tmp_path, monkeypatch):
    roots = SidecarRoots.resolve(str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources")))
    _pin_test_primary_chat(roots)
    terminal = threading.Event()
    terminal_runs: set[str] = set()

    class Gateway(_TrustedActivityHostGateway):
        def request(self, **values):
            operation, payload = values["operation"], values["payload"]
            if operation == CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION:
                return {"authority_token": "boundary-authority", "expires_in_seconds": 30,
                    "host_scope": {"owner_id": "owner", "principal_id": "native-owner", "workspace_id": "workspace",
                        "desktop_session_id": "desktop", "desktop_worker_generation": 1}}
            if operation == CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION:
                return {"bound": True}
            if operation == CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION:
                if payload["run_id"] is not None:
                    terminal_runs.add(payload["run_id"])
                    terminal.set()
                return {"released": True}
            if operation == CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION:
                return super().request(parent_request_id=values["parent_request_id"],
                    operation=payload["operation"], payload=payload["payload"])
            return super().request(**values)

    sidecar = SidecarApplicationRuntime(roots)
    sidecar.start(host_gateway=Gateway())
    script = _NotebookDialogueScript()
    script.replace([_scripted_final("ordinary reply")])
    try:
        application = sidecar.application
        adapter = application.llm_core_runtime.manager._adapters["local_test"]
        monkeypatch.setattr(adapter, "execute", lambda request, progress=None, resume_state=None: script.execute(request))
        installed = CaptureResponder()
        sidecar.handle(SidecarRequest(request_id="boundary-install", operation=CONNECTOR_INGRESS_HOST_INSTALL_OPERATION,
            trace={}, payload={"parent_request_id": "boundary-parent"}, max_output_bytes=4096), installed, threading.Event())
        assert installed.failure is None
        first_request = None
        first_run = None
        for phase in ["start", "end"]:
            responder = CaptureResponder()
            request = SidecarRequest(request_id=f"boundary-{phase}", operation=XINGSHI_NOTICE_OPERATION,
                trace={}, payload=boundary_notice(phase).model_dump(mode="json"), max_output_bytes=4096)
            terminal.clear()
            if phase == "start":
                original_ready = application.task_boundary_pending.mark_ready
                def fail_ready(notice):
                    raise TaskBoundaryPendingError("beichen.xingshi.boundary_store_write_failed")
                with monkeypatch.context() as fault:
                    fault.setattr(application.task_boundary_pending, "mark_ready", fail_ready)
                    sidecar.handle(request, responder, threading.Event())
                assert responder.failure is not None
                assert terminal.wait(10)
                admitted_run = next(iter(terminal_runs))
                assert application.task_boundary_pending.pending_fragments("owner", "workspace", max_fragments=8, max_characters=32_768) == []
                with monkeypatch.context() as upgrade:
                    upgrade.setattr("core.beichen_hub.xingshi_graph.formal_analysis.formal_task_boundary_requirements",
                        lambda task_kind: "UPGRADED_RULES_AFTER_HISTORY_BEFORE_READY")
                    responder = CaptureResponder()
                    sidecar.handle(replace(request, request_id="boundary-start-after-history-retry"), responder, threading.Event())
                assert responder.result["duplicate"] is True and responder.result["notification_run_id"] == admitted_run
                assert application.task_boundary_pending.mark_ready == original_ready
            else:
                sidecar.handle(request, responder, threading.Event())
            assert responder.failure is None, responder.failure
            assert terminal.wait(10)
            record = application.runtime.get_run_record(responder.result["notification_run_id"])
            assert record.state.status == HubRunStatus.COMPLETED and record.state.current_invocation_id is None
            if phase == "start":
                first_request, first_run = request, responder.result["notification_run_id"]
        assert script.requests == []
        duplicate = CaptureResponder()
        sidecar.handle(replace(first_request, request_id="boundary-start-lost-ack"), duplicate, threading.Event())
        assert duplicate.failure is None and duplicate.result["duplicate"] is True
        assert duplicate.result["notification_run_id"] == first_run
        history = sidecar.conversation_history.list_messages(workspace_id=DESKTOP_HISTORY_WORKSPACE,
            actor_id="owner", session_id=task_boundary_history_session("owner", "workspace"))
        assert [item["role"] for item in history["messages"]] == ["system", "system"]
        assert formal_task_boundary_requirements("weekly_journal") in history["messages"][0]["text"]
        terminal.clear()
        submission = application.native_connector.submit_text(
            application, text="normal user input", channel_id="local_test", model_id="local_all",
            session_id="boundary-normal", workspace_id="workspace", actor_id="owner", control_mode="workspace",
            event_submitter=lambda event: sidecar.yichen_bridge.submit_connector_event(
                event, application.runtime.submit_event_with_acceptance,
            ),
        )
        assert terminal.wait(10)
        assert submission["run_id"] in terminal_runs
        assert len(script.requests) == 1
        serialized = json.dumps(script.requests[0].model_dump(mode="json"), ensure_ascii=False)
        assert "xingshi.task_boundary.requirements.v1" in serialized and "receipt-one" in serialized
        assert "不是当前普通对话的新执行请求，不重建、不复跑，不额外授权" in serialized
        assert application.task_boundary_pending.pending_fragments("owner", "workspace", max_fragments=8, max_characters=32_768) == []
        monkeypatch.setattr("core.beichen_hub.xingshi_graph.formal_analysis.formal_task_boundary_requirements",
            lambda task_kind: "UPGRADED_RULES_MUST_NOT_REWRITE_A_DELIVERED_NOTICE")
        upgraded_retry = CaptureResponder()
        sidecar.handle(replace(first_request, request_id="boundary-old-version-consumed-retry"), upgraded_retry, threading.Event())
        assert upgraded_retry.failure is None and upgraded_retry.result["duplicate"] is True
        assert upgraded_retry.result["notification_run_id"] == first_run
        assert len(script.requests) == 1
        frozen_record = application.runtime.get_run_record(first_run)
        assert is_trusted_xingshi_task_boundary(frozen_record.root_event)
        assert "UPGRADED_RULES_MUST_NOT_REWRITE" not in frozen_record.root_event.payload.data["frozen_boundary_text"]
    finally:
        sidecar.stop()
