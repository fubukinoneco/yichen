from __future__ import annotations

import hashlib
import json
import os
import sqlite3
import subprocess
import sys
import threading
from contextlib import contextmanager
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.beichen_hub.confirmation_policy import SameActorConfirmationPolicy
from core.beichen_hub.contracts import TraceRecord, ToolExecutionStatus, new_invocation_id
from core.beichen_hub.conversation_history import ConversationHistoryStore
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime
from core.beichen_hub.sidecar_protocol import SidecarRequest
from core.beichen_hub.state_store.agent_session_repository import SQLiteAgentSessionRepository
from core.beichen_hub.state_store.response_outbox import SQLiteResponseOutboxRepository
from core.beichen_hub.state_store.run_repository import SQLiteRunRepository
from core.beichen_hub.state_store.schema import RUNTIME_STATE_SCHEMA, RUNTIME_STATE_SCHEMA_VERSION
from core.beichen_hub.state_store.tool_execution_repository import SQLiteToolExecutionRepository
from core.beichen_hub.xingshi_boundary_pending import TaskBoundaryPendingRepository
from core.beichen_hub.xingshi_graph.codec import PayloadCodec
from core.beichen_hub.xingshi_graph.formal_artifact_lifecycle import (
    ArtifactRecoveryProtection, FormalArtifactLifecycle, FormalArtifactLifecycleError, _TRUSTED_KEYS, _digest, _json,
)
from core.beichen_hub.xingshi_graph.formal_artifact_maintenance import (
    FormalArtifactMaintenance, FormalArtifactRecoveryProbe,
)
from core.beichen_hub.xingshi_graph.schema import TRACE_SCHEMA, TRACE_SCHEMA_VERSION
from core.beichen_hub.xingshi_graph.sqlite_database import SQLiteDatabase
from core.beichen_hub.xingshi_graph.trace_repository import SQLiteTraceRepository, _result_index_sha256
from core.beichen_hub.xingshi_notice_policy import XINGSHI_NOTICE_OPERATION, XingshiNotice, task_boundary_notice_text

from .runtime_factories import message_event
from .test_sidecar_application import CaptureResponder
from .test_tool_execution_evidence import _request_and_result
from .test_xingshi_task_boundary import boundary_notice


def _metadata(*, owner="owner", formal_run_id=None):
    notice = boundary_notice()
    return {"formal_artifact_owner_id": owner, "workspace_id": "database-workspace",
        "formal_run_id": formal_run_id or notice.data["formal_run_id"], "formal_job_id": notice.data["queue_job_id"],
        "formal_step_id": "weekly-journal-analysis", "formal_step_kind": "journal_analysis",
        "formal_task_kind": "weekly_journal", "formal_period_key": "2026-W40", "formal_attempt": 1,
        "formal_generation": 1, "formal_timezone_name": "Asia/Hong_Kong", "formal_window_start_unix_ms": 1,
        "formal_window_end_exclusive_unix_ms": 2, "formal_supersedes_run_id": None,
        "formal_supersession_kind": None, "formal_source_fingerprint_sha256": "a" * 64,
        "formal_target_journal_binding_sha256": "b" * 64, "formal_input_sha256": "c" * 64,
        "formal_reading_view_sha256": "d" * 64, "formal_source_manifest_sha256": "e" * 64,
        "formal_continuation_binding_sha256": "f" * 64}


def _binding(run_id="run_" + "1" * 32, metadata=None):
    metadata = metadata or _metadata()
    fields = ("formal_job_id", "formal_run_id", "formal_step_id", "formal_step_kind", "formal_task_kind",
        "formal_period_key", "formal_attempt", "formal_input_sha256", "formal_reading_view_sha256",
        "formal_source_manifest_sha256")
    return {"beichen_run_id": run_id, **{key: metadata[key] for key in fields}}


def _completion():
    notice = boundary_notice("end")
    return {"kind": notice.kind, "owner_id": notice.actor_id, "history_ready": True,
        **{key: notice.data[key] for key in ("database_workspace_id", "formal_run_id", "generation", "state",
            "commit_observation", "receipt_id", "result_sha256", "outcome_id")}}


def _publish_blob(lifecycle, binding, body=b'{"complete":"result"}'):
    digest = hashlib.sha256(body).hexdigest()
    key = f"content:{digest}"
    path = lifecycle.directory / "tool_results" / "blobs" / f"{digest}.json"
    with lifecycle.publish(binding, key, "tool_result_blob", (path,), len(body), False):
        path.parent.mkdir(parents=True, exist_ok=True)
        if not path.exists():
            path.write_bytes(body)
    return key, path


def _publish_manifest(lifecycle, binding, blob_key):
    body = json.dumps({"schema_version": 2, "beichen_run_id": binding["beichen_run_id"], "content": blob_key},
        sort_keys=True, separators=(",", ":")).encode()
    digest = hashlib.sha256(body).hexdigest()
    key = f"manifest:{digest}"
    path = lifecycle.directory / "tool_results" / "manifests" / f"{digest}.json"
    with lifecycle.publish(binding, key, "tool_result_manifest", (path,), len(body), False, (blob_key,)):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(body)
    return key, path


def _safe(_bindings):
    return ArtifactRecoveryProtection(False)


@pytest.fixture
def recovery(tmp_path):
    state = SQLiteDatabase(tmp_path / "state.sqlite3", schema_name="runtime_state",
        supported_schema_version=RUNTIME_STATE_SCHEMA_VERSION, schema_sql=RUNTIME_STATE_SCHEMA, busy_timeout_ms=200)
    trace = SQLiteDatabase(tmp_path / "trace.sqlite3", schema_name="full_trace",
        supported_schema_version=TRACE_SCHEMA_VERSION, schema_sql=TRACE_SCHEMA, busy_timeout_ms=200)
    state.start()
    trace.start()
    codec = PayloadCodec()
    runs = SQLiteRunRepository(state, codec)
    sessions = SQLiteAgentSessionRepository(state, codec)
    outbox = SQLiteResponseOutboxRepository(state, codec)
    tools = SQLiteToolExecutionRepository(state, codec)
    traces = SQLiteTraceRepository(trace, codec)
    event = message_event("formal-artifact-root")
    submission = runs.register_event(event, scheduling_key="formal-artifact-root", confirmation_policy=SameActorConfirmationPolicy())
    run_id = str(submission.run_id)
    with state.transaction() as connection:
        connection.execute("UPDATE runs SET status='completed' WHERE run_id=?", (run_id,))
    metadata = _metadata()
    binding = _binding(run_id, metadata)
    lifecycle = FormalArtifactLifecycle(tmp_path / "formal")
    lifecycle.register_binding(binding, metadata)
    probe = FormalArtifactRecoveryProbe(lifecycle=lifecycle, run_repository=runs, session_repository=sessions,
        response_outbox=outbox, tool_executions=tools, trace_repository=traces)
    fixture = SimpleNamespace(state=state, trace=trace, codec=codec, runs=runs, sessions=sessions, outbox=outbox,
        tools=tools, traces=traces, event=event, run_id=run_id, metadata=metadata, binding=binding,
        lifecycle=lifecycle, probe=probe)
    try:
        yield fixture
    finally:
        lifecycle.close()
        state.stop()
        trace.stop()


def _set_session(fixture, **updates):
    lease = fixture.sessions.acquire(run_id=fixture.run_id, root_event_id=fixture.event.event_id, generation=1)
    payload = lease.session.model_dump(mode="json")
    payload.update(updates)
    fixture.sessions.release(lease)
    encoded = fixture.codec.encode(payload)
    with fixture.state.transaction() as connection:
        connection.execute("UPDATE agent_sessions SET payload_codec=?,payload=?,payload_sha256=?,payload_bytes=? WHERE run_id=?",
            (encoded.codec, encoded.payload, encoded.sha256, encoded.uncompressed_bytes, fixture.run_id))


def _set_outbox(fixture, status):
    now = "2026-10-14T00:00:00+00:00"
    with fixture.state.transaction() as connection:
        connection.execute("""INSERT INTO response_outbox (response_id,run_id,sequence,adapter,instance_id,emission_key,
            content_hash,status,next_attempt_at,payload_codec,payload,payload_sha256,payload_bytes,created_at,updated_at,
            prepared_delivery) VALUES (?,?,1,'xingshi_formal','formal','terminal',?,?,?,'json',?, ?,2,?,?,?)""",
            ("response-fixture", fixture.run_id, "a" * 64, status, now, b"{}", hashlib.sha256(b"{}").hexdigest(),
             now, now, '{"prepared":true}'))


def _set_tool(fixture, status=ToolExecutionStatus.SUCCEEDED):
    request, result = _request_and_result({"formal_result_ref": "locator"})
    request = request.model_copy(update={"run_id": fixture.run_id})
    result = result.model_copy(update={"run_id": fixture.run_id, "status": status})
    fixture.tools.reserve(request)
    fixture.tools.complete(request, result)
    return request


def _set_trace(fixture, *, corrupt=False):
    record = TraceRecord(category="llm_event", name="fixture.model_result", source_component="fixture",
        run_id=fixture.run_id, invocation_id=new_invocation_id(), event_id=fixture.event.event_id, payload={"result": "complete"})
    index = {"run_id": fixture.run_id, "invocation_id": record.invocation_id, "event_id": record.event_id,
        "terminal_trace_id": record.trace_record_id, "terminal_sha256": "a" * 64, "terminal_bytes": 10,
        "snapshot_id": "snapshot-fixture", "snapshot_sha256": "b" * 64, "snapshot_bindings_json": "[]",
        "output_trace_id": None, "output_sha256": None, "completed_children_json": "[]", "status": "pending"}
    with fixture.trace.transaction() as connection:
        fixture.traces.insert(connection, record)
        connection.execute("""INSERT INTO model_result_pending (
            run_id,invocation_id,event_id,terminal_trace_id,terminal_sha256,terminal_bytes,snapshot_id,
            snapshot_sha256,snapshot_bindings_json,state_sha256) VALUES (?,?,?,?,?,?,?,?,?,?)""",
            tuple(index[key] for key in ("run_id", "invocation_id", "event_id", "terminal_trace_id", "terminal_sha256",
                "terminal_bytes", "snapshot_id", "snapshot_sha256", "snapshot_bindings_json"))
            + (("0" * 64) if corrupt else _result_index_sha256(index),))


@pytest.mark.skipif(os.name != "nt", reason="Windows extended paths only")
def test_extended_path_catalog_reopens_exact_existing_authority_and_preserves_usage(tmp_path):
    root = Path("\\\\?\\" + str(tmp_path / "formal # % \u96ea"))
    lifecycle = FormalArtifactLifecycle(root)
    try:
        lifecycle.register_binding(_binding(), _metadata())
        key, path = _publish_blob(lifecycle, _binding())
    finally:
        lifecycle.close()
    restarted = FormalArtifactLifecycle(root)
    try:
        restarted.register_binding(_binding(), _metadata())
        with restarted.pin(_binding(), key):
            assert path.read_bytes() == b'{"complete":"result"}'
        assert restarted.diagnostics() == ()
        with pytest.raises(FormalArtifactLifecycleError, match="binding_unregistered"):
            with restarted.pin(_binding("different-run"), key):
                pass
    finally:
        restarted.close()


def test_completed_last_tool_without_provider_receipt_is_collectible_and_ledgers_are_irrelevant(recovery):
    request = _set_tool(recovery)
    row = recovery.state.read_one("SELECT delivery_receipt_payload FROM tool_executions WHERE run_id=? AND tool_call_id=?",
        (recovery.run_id, request.tool_call_id))
    assert row[0] is None
    retained = []
    for directory in ("inputs", "source_manifests", "proposals", "prepared_outcomes", "outcomes", "backup", "ledger"):
        path = recovery.lifecycle.directory / directory / "retained-business.json"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text('{"ledger_is_nonempty":true}')
        retained.append(path)
    key, blob = _publish_blob(recovery.lifecycle, recovery.binding)
    _, manifest = _publish_manifest(recovery.lifecycle, recovery.binding, key)
    assert recovery.lifecycle.record_completion({"kind": "HubCompleted"}) is False
    assert recovery.lifecycle.record_completion({"kind": "sidecar_ack", "status": "delivered"}) is False
    assert recovery.lifecycle.collect(recovery.probe)["retired_families"] == 0
    assert blob.is_file() and manifest.is_file()
    recovery.lifecycle.record_completion(_completion())
    assert recovery.lifecycle.collect(recovery.probe)["retired_families"] == 1
    recovery.lifecycle.collect(recovery.probe)
    assert not blob.exists() and not manifest.exists()
    assert all(path.is_file() for path in retained)


@pytest.mark.parametrize("root", ["leased_session", "pending_session", "tool_deliveries", "model_recovery",
    "formal_delivery", "pending_outbox", "uncertain_outbox", "dead_letter_outbox", "uncertain_effect",
    "pending_trace", "corrupt_trace", "corrupt_session", "prepared_outcome", "same_run_queued_safe_yield"])
def test_pending_and_unknown_recovery_roots_prevent_retirement(root, recovery, monkeypatch):
    key, path = _publish_blob(recovery.lifecycle, recovery.binding)
    if root == "leased_session":
        lease = recovery.sessions.acquire(run_id=recovery.run_id, root_event_id=recovery.event.event_id, generation=1)
    elif root == "pending_session":
        _set_session(recovery, pending={"kind": "input"})
    elif root == "tool_deliveries":
        _set_session(recovery, pending_tool_result_deliveries=[{"execution_id": "last-tool"}])
    elif root == "model_recovery":
        _set_session(recovery, model_result_recovery_required=True)
    elif root == "formal_delivery":
        _set_session(recovery, formal_seal_ready_invocation_id=str(new_invocation_id()))
    elif root.endswith("outbox"):
        status = {"pending_outbox": "pending", "uncertain_outbox": "publication_uncertain", "dead_letter_outbox": "dead_letter"}[root]
        _set_outbox(recovery, status)
        monkeypatch.setattr(recovery.outbox, "_decode_response", lambda _row: pytest.fail("GC must not decode a response"))
    elif root == "uncertain_effect":
        _set_tool(recovery, ToolExecutionStatus.UNCERTAIN)
    elif root in {"pending_trace", "corrupt_trace"}:
        _set_trace(recovery, corrupt=root == "corrupt_trace")
        monkeypatch.setattr(recovery.traces, "_verified_payload", lambda _row: pytest.fail("GC must not decode terminal text"))
    elif root == "corrupt_session":
        _set_session(recovery)
        with recovery.state.transaction() as connection:
            connection.execute("UPDATE agent_sessions SET payload_sha256=? WHERE run_id=?", ("0" * 64, recovery.run_id))
    elif root == "prepared_outcome":
        item = {"binding": recovery.binding, "trusted_metadata": recovery.metadata}
        ticket = _digest(recovery.probe._job_ref(item))
        path_prepared = recovery.lifecycle.directory / "prepared_outcomes" / f"{ticket}.json"
        path_prepared.parent.mkdir(parents=True, exist_ok=True)
        path_prepared.write_text('{"phase":"prepared"}')
    elif root == "same_run_queued_safe_yield":
        with recovery.state.transaction() as connection:
            connection.execute("UPDATE runs SET status='queued',lease_id=NULL WHERE run_id=?", (recovery.run_id,))
    recovery.lifecycle.record_completion(_completion())
    result = recovery.lifecycle.collect(recovery.probe)
    assert result["retired_families"] == 0 and result["protected_families"] == 1
    assert path.is_file()
    if root == "leased_session":
        recovery.sessions.release(lease)


def test_queued_continuation_is_registered_before_first_tool_and_family_closes(recovery):
    _, path = _publish_blob(recovery.lifecycle, recovery.binding)
    child_event = message_event("queued-continuation")
    child = recovery.runs.register_event(child_event, scheduling_key="continuation", confirmation_policy=SameActorConfirmationPolicy())
    metadata = {**recovery.metadata, "formal_attempt": 2, "formal_input_sha256": "1" * 64,
        "formal_continuation_source_beichen_run_id": recovery.run_id}
    binding = _binding(str(child.run_id), metadata)
    recovery.lifecycle.register_binding(binding, metadata)
    recovery.lifecycle.record_completion(_completion())
    assert recovery.lifecycle.collect(recovery.probe)["protected_families"] == 1
    assert path.is_file()
    later_metadata = {**metadata, "formal_attempt": 3, "formal_input_sha256": "2" * 64,
        "formal_continuation_source_beichen_run_id": str(child.run_id)}
    with pytest.raises(FormalArtifactLifecycleError, match="artifact_family_closed"):
        recovery.lifecycle.register_binding(_binding("run_" + "3" * 32, later_metadata), later_metadata)


def test_shared_content_survives_until_last_family_usage(tmp_path):
    lifecycle = FormalArtifactLifecycle(tmp_path / "formal")
    first = _binding()
    second_metadata = _metadata(owner="other-owner", formal_run_id="xrun_" + "9" * 32)
    second = _binding("run_" + "2" * 32, second_metadata)
    try:
        lifecycle.register_binding(first, _metadata())
        lifecycle.register_binding(second, second_metadata)
        key, path = _publish_blob(lifecycle, first)
        _publish_blob(lifecycle, second)
        _publish_manifest(lifecycle, first, key)
        _publish_manifest(lifecycle, second, key)
        lifecycle.record_completion(_completion())
        lifecycle.collect(_safe)
        lifecycle.collect(_safe)
        assert path.is_file()
        with lifecycle.pin(second, key):
            assert path.read_bytes()
        other = {**_completion(), "owner_id": "other-owner", "formal_run_id": second_metadata["formal_run_id"]}
        lifecycle.record_completion(other)
        lifecycle.collect(_safe)
        lifecycle.collect(_safe)
        assert not path.exists()
    finally:
        lifecycle.close()


def test_reader_pin_and_lock_free_probe_epoch_recheck(tmp_path):
    lifecycle = FormalArtifactLifecycle(tmp_path / "formal")
    binding = _binding()
    try:
        lifecycle.register_binding(binding, _metadata())
        key, path = _publish_blob(lifecycle, binding)
        lifecycle.record_completion(_completion())
        with lifecycle.pin(binding, key):
            assert lifecycle.collect(_safe)["retired_families"] == 0
        def probe(_bindings):
            # A read admitted and released while the root query ran invalidates
            # its epoch, even though no pin remains at transaction recheck.
            with lifecycle.pin(binding, key):
                assert path.is_file()
            return ArtifactRecoveryProtection(False)
        assert lifecycle.collect(probe)["retired_families"] == 0
        assert path.is_file()
        assert lifecycle.collect(_safe)["retired_families"] == 1
        with pytest.raises(FormalArtifactLifecycleError, match="artifact_family_closed"):
            with lifecycle.pin(binding, key):
                pass
    finally:
        lifecycle.close()


def test_publication_is_durable_before_usage_and_inflight_write_protects_completion(tmp_path):
    lifecycle = FormalArtifactLifecycle(tmp_path / "formal")
    binding = _binding()
    body = b'{"new":"complete"}'
    digest = hashlib.sha256(body).hexdigest()
    path = lifecycle.directory / "tool_results" / "blobs" / f"{digest}.json"
    try:
        lifecycle.register_binding(binding, _metadata())
        with lifecycle.publish(binding, f"content:{digest}", "tool_result_blob", (path,), len(body), False):
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(body)
            assert lifecycle._owner.database.read_one("SELECT count(*) FROM usages")[0] == 0
            lifecycle.record_completion(_completion())
            assert lifecycle.collect(_safe)["retired_families"] == 0
        assert lifecycle._owner.database.read_one("SELECT count(*) FROM publications")[0] == 0
        assert lifecycle._owner.database.read_one("SELECT count(*) FROM usages")[0] == 1
        assert path.read_bytes() == body
        assert lifecycle.collect(_safe)["retired_families"] == 1
    finally:
        lifecycle.close()


def test_growth_reservation_allows_reader_pin_and_records_actual_size(tmp_path):
    lifecycle = FormalArtifactLifecycle(tmp_path / "formal", max_bytes=128)
    binding = _binding()
    key = "view:" + "d" * 64
    path = lifecycle.directory / "reading_indexes" / ("d" * 64 + ".sqlite3")
    try:
        lifecycle.register_binding(binding, _metadata())
        with lifecycle.publish(binding, key, "reading_index", (path,), 64, True):
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"index" * 8)
        with lifecycle.publish(binding, key, "reading_index", (path,), 96, True):
            with lifecycle.pin(binding, key):
                assert lifecycle.evict_derived() == 0
                path.write_bytes(b"index" * 16)
        assert lifecycle._owner.database.read_one("SELECT byte_count FROM artifacts WHERE artifact_key=?", (key,))[0] == 80
    finally:
        lifecycle.close()


def test_same_process_reopen_shares_owner_and_closing_waits_for_readers(tmp_path):
    first = FormalArtifactLifecycle(tmp_path / "formal")
    second = FormalArtifactLifecycle(tmp_path / "formal")
    binding = _binding()
    first.register_binding(binding, _metadata())
    key, _ = _publish_blob(first, binding)
    assert first._owner is second._owner
    first.close()
    entered = threading.Event()
    release = threading.Event()
    closed = threading.Event()
    def read():
        with second.pin(binding, key):
            entered.set()
            assert release.wait(5)
    reader = threading.Thread(target=read)
    reader.start()
    assert entered.wait(5)
    closer = threading.Thread(target=lambda: (second.close(), closed.set()))
    closer.start()
    assert not closed.wait(0.1)
    release.set()
    reader.join(5)
    closer.join(5)
    assert closed.is_set()
    reopened = FormalArtifactLifecycle(tmp_path / "formal")
    try:
        with reopened.pin(binding, key):
            pass
    finally:
        reopened.close()


def test_second_process_cannot_open_catalog_owner(tmp_path):
    lifecycle = FormalArtifactLifecycle(tmp_path / "formal")
    script = """import sys
from core.beichen_hub.xingshi_graph.formal_artifact_lifecycle import FormalArtifactLifecycle, FormalArtifactLifecycleError
try:
    owner = FormalArtifactLifecycle(sys.argv[1])
except FormalArtifactLifecycleError as error:
    print(error.code)
else:
    owner.close()
    print('opened')
"""
    try:
        child = subprocess.run([sys.executable, "-c", script, str(lifecycle.directory)], cwd=Path(__file__).resolve().parents[2],
            capture_output=True, text=True, timeout=10, check=True)
        assert child.stdout.strip() == "xingshi.formal.artifact_catalog_owned"
    finally:
        lifecycle.close()


def test_crashed_publication_is_resumed_only_after_os_owner_release(tmp_path):
    directory = tmp_path / "formal"
    script = """import hashlib,json,os,sys
from pathlib import Path
from core.beichen_hub.xingshi_graph.formal_artifact_lifecycle import FormalArtifactLifecycle
owner=FormalArtifactLifecycle(sys.argv[1])
binding=json.loads(sys.argv[2]); metadata=json.loads(sys.argv[3]); owner.register_binding(binding,metadata)
body=b'{"crash":"publication"}'; digest=hashlib.sha256(body).hexdigest()
path=owner.directory/'tool_results'/'blobs'/(digest+'.json')
with owner.publish(binding,'content:'+digest,'tool_result_blob',(path,),len(body),False):
    path.parent.mkdir(parents=True,exist_ok=True); path.write_bytes(body)
    os._exit(0)
"""
    subprocess.run([sys.executable, "-c", script, str(directory), json.dumps(_binding()), json.dumps(_metadata())],
        cwd=Path(__file__).resolve().parents[2], timeout=10, check=True)
    lifecycle = FormalArtifactLifecycle(directory)
    try:
        assert lifecycle._owner.database.read_one("SELECT count(*) FROM publications")[0] == 0
        assert lifecycle._owner.database.read_one("SELECT state FROM artifacts")[0] == "orphan"
        assert lifecycle.collect(_safe)["deleted_files"] == 1
        assert lifecycle._owner.database.read_one("SELECT count(*) FROM artifacts")[0] == 0
    finally:
        lifecycle.close()


@pytest.mark.parametrize("stage", ["after_rename", "after_unlink"])
def test_recorded_delete_crash_resumes_after_restart(stage, tmp_path, monkeypatch):
    import core.beichen_hub.xingshi_graph.formal_artifact_lifecycle as module

    lifecycle = FormalArtifactLifecycle(tmp_path / "formal")
    binding = _binding()
    lifecycle.register_binding(binding, _metadata())
    _, path = _publish_blob(lifecycle, binding)
    lifecycle.record_completion(_completion())
    original = module._sync_directory
    trash_calls = 0
    def fail(directory):
        nonlocal trash_calls
        if directory.name == "lifecycle_trash":
            trash_calls += 1
            if trash_calls == (1 if stage == "after_rename" else 2):
                raise OSError("injected crash step")
        original(directory)
    with monkeypatch.context() as patch:
        patch.setattr(module, "_sync_directory", fail)
        assert lifecycle.collect(_safe)["deleted_files"] == 0
    assert lifecycle._owner.database.read_one("SELECT count(*) FROM deletions")[0] == 1
    assert not path.exists()
    lifecycle.close()
    reopened = FormalArtifactLifecycle(tmp_path / "formal")
    try:
        assert reopened.resume_deletions() == 1
        assert reopened._owner.database.read_one("SELECT count(*) FROM deletions")[0] == 0
        assert reopened._owner.database.read_one("SELECT count(*) FROM artifacts")[0] == 0
    finally:
        reopened.close()


def test_corrupt_catalog_stops_gc_and_new_spills_without_rebuilding(tmp_path):
    directory = tmp_path / "formal"
    directory.mkdir()
    path = directory / "lifecycle.sqlite3"
    damaged = b"not a sqlite catalog; never guess ownership from files"
    path.write_bytes(damaged)
    lifecycle = FormalArtifactLifecycle(directory)
    try:
        with pytest.raises(FormalArtifactLifecycleError, match="artifact_catalog_unavailable"):
            lifecycle.register_binding(_binding(), _metadata())
        with pytest.raises(FormalArtifactLifecycleError, match="artifact_catalog_unavailable"):
            lifecycle.collect(_safe)
        assert path.read_bytes() == damaged
    finally:
        lifecycle.close()


def test_capacity_evicts_only_rebuildable_cache_and_protects_pending_blob(tmp_path):
    lifecycle = FormalArtifactLifecycle(tmp_path / "formal", max_bytes=100)
    binding = _binding()
    lifecycle.register_binding(binding, _metadata())
    view = lifecycle.directory / "reading_indexes" / ("d" * 64 + ".sqlite3")
    key_view = "view:" + "d" * 64
    try:
        with lifecycle.publish(binding, key_view, "reading_index", (view,), 70, True):
            view.parent.mkdir(parents=True, exist_ok=True)
            view.write_bytes(b"x" * 70)
        _, blob = _publish_blob(lifecycle, binding, b"b" * 80)
        assert blob.is_file() and not view.exists()
        with pytest.raises(FormalArtifactLifecycleError, match="artifact_evicted"):
            with lifecycle.pin(binding, key_view):
                pass
        with pytest.raises(FormalArtifactLifecycleError, match="artifact_capacity_backpressure"):
            _publish_blob(lifecycle, binding, b"c" * 30)
        assert blob.read_bytes() == b"b" * 80
        assert lifecycle._owner.database.read_one("SELECT count(*) FROM publications")[0] == 0
    finally:
        lifecycle.close()


def test_catalog_commit_failure_does_not_publish_usage_or_lose_staged_content(tmp_path, monkeypatch):
    lifecycle = FormalArtifactLifecycle(tmp_path / "formal")
    lifecycle.register_binding(_binding(), _metadata())
    original = lifecycle._owner.database.transaction
    class FaultConnection:
        def __init__(self, connection):
            self.connection = connection
        def execute(self, sql, parameters=()):
            if "UPDATE artifacts SET state='ready',byte_count=" in sql:
                raise sqlite3.DatabaseError("injected catalog commit failure")
            return self.connection.execute(sql, parameters)
        def __getattr__(self, name):
            return getattr(self.connection, name)
    @contextmanager
    def transaction():
        with original() as connection:
            yield FaultConnection(connection)
    with monkeypatch.context() as patch:
        patch.setattr(lifecycle._owner.database, "transaction", transaction)
        with pytest.raises(FormalArtifactLifecycleError, match="artifact_catalog_unavailable"):
            _publish_blob(lifecycle, _binding())
    assert lifecycle._owner.database.read_one("SELECT count(*) FROM usages")[0] == 0
    assert lifecycle._owner.database.read_one("SELECT count(*) FROM publications")[0] == 1
    assert list((lifecycle.directory / "tool_results" / "blobs").glob("*.json"))
    lifecycle.close()
    reopened = FormalArtifactLifecycle(tmp_path / "formal")
    try:
        assert reopened.collect(_safe)["deleted_files"] == 1
    finally:
        reopened.close()


def test_no_health_or_status_path_runs_collection(tmp_path, monkeypatch):
    lifecycle = FormalArtifactLifecycle(tmp_path / "formal")
    try:
        monkeypatch.setattr(lifecycle, "collect", lambda *_args, **_kwargs: pytest.fail("status cannot collect"))
        assert lifecycle.diagnostics() == ()
    finally:
        lifecycle.close()


def test_more_than_1024_bindings_are_probed_in_pages_and_retired_metadata_is_compacted(tmp_path):
    lifecycle = FormalArtifactLifecycle(tmp_path / "formal")
    binding = _binding()
    metadata = _metadata()
    try:
        lifecycle.register_binding(binding, metadata)
        _, path = _publish_blob(lifecycle, binding)
        family = lifecycle._owner.database.read_one("SELECT family_id FROM bindings WHERE binding_id=?", (binding["beichen_run_id"],))[0]
        rows = []
        for index in range(2, 1102):
            run_id = "run_" + f"{index:032x}"
            item_metadata = {**metadata, "formal_step_id": f"step-{index}"}
            item_binding = _binding(run_id, item_metadata)
            binding_json = _json(item_binding)
            trusted_json = _json({key: item_metadata[key] for key in _TRUSTED_KEYS if key in item_metadata})
            rows.append((run_id, family, run_id, binding_json, trusted_json, None, 1, _digest([binding_json, trusted_json])))
        with lifecycle._owner.database.transaction() as connection:
            connection.executemany("INSERT INTO bindings VALUES (?,?,?,?,?,?,?,?)", rows)
            connection.execute("UPDATE families SET epoch=epoch+1 WHERE family_id=?", (family,))
        lifecycle.record_completion(_completion())
        batches = []
        def probe(bindings):
            assert len(bindings) <= 128
            batches.append(tuple(item["binding_id"] for item in bindings))
            return ArtifactRecoveryProtection(False)
        assert lifecycle.collect(probe)["deferred_families"] == 1
        first_batch = batches[-1]
        with lifecycle.pin(binding, "content:" + hashlib.sha256(b'{"complete":"result"}').hexdigest()):
            assert lifecycle.collect(probe)["retired_families"] == 0
        assert batches[-1] == first_batch
        assert lifecycle.collect(probe)["deferred_families"] == 1
        assert batches[-1] == first_batch
        for _ in range(10):
            result = lifecycle.collect(probe)
            if result["retired_families"]:
                break
        assert result["retired_families"] == 1
        assert not path.exists()
        assert lifecycle._owner.database.read_one("SELECT count(*) FROM family_probes")[0] == 0
        assert lifecycle._owner.database.read_one("SELECT count(*) FROM bindings WHERE binding_json!='{}' OR trusted_json!='{}'")[0] == 0
        compact = json.loads(lifecycle._owner.database.read_one("SELECT completion_json FROM families")[0])
        assert set(compact) == {"receipt_id", "result_sha256", "outcome_id"}
        # Minimal digests still recognize an exact old host duplicate, while
        # material reads and new continuation registrations remain fenced.
        lifecycle.register_binding(binding, metadata)
        assert lifecycle.record_completion(_completion()) is False
        with pytest.raises(FormalArtifactLifecycleError, match="artifact_family_closed"):
            with lifecycle.admit_read(binding):
                pass
    finally:
        lifecycle.close()


@pytest.mark.parametrize("compact_proof", [True, False])
def test_prepared_finalized_outcome_proof_is_metadata_only_after_one_bounded_repair(compact_proof, recovery, monkeypatch):
    key, path = _publish_blob(recovery.lifecycle, recovery.binding)
    job_ref = recovery.probe._job_ref({"binding": recovery.binding, "trusted_metadata": recovery.metadata})
    ticket = _digest(job_ref)
    prepared = recovery.lifecycle.directory / "prepared_outcomes" / f"{ticket}.json"
    prepared.parent.mkdir(parents=True, exist_ok=True)
    prepared.write_text('{"phase":"prepared"}')
    outcome_path = recovery.lifecycle.directory / "outcomes" / f"{ticket}.json"
    outcome_path.parent.mkdir(parents=True, exist_ok=True)
    outcome = {**{key: job_ref[key] for key in ("job_id", "step_id", "attempt", "beichen_run_id", "input_sha256")},
        "response_id": "response-fixture", "response_outbox": {"response_id": "response-fixture", "status": "delivered"}}
    outcome_path.write_text(json.dumps(outcome), encoding="utf-8")
    _set_outbox(recovery, "delivered")
    if compact_proof:
        recovery.lifecycle.record_finalized_outcome(job_ref, outcome, outcome_path)
    else:
        assert recovery.lifecycle.finalized_outcome_is_valid(job_ref, repair_budget_bytes=4096)
    recovery.lifecycle.record_completion(_completion())
    with monkeypatch.context() as patch:
        patch.setattr(json, "load", lambda *_args, **_kwargs: pytest.fail("proved outcome must not be decoded during GC"))
        assert recovery.lifecycle.collect(recovery.probe)["retired_families"] == 1
    assert not path.exists() and prepared.is_file() and outcome_path.is_file()
    assert recovery.lifecycle._owner.database.read_one("SELECT count(*) FROM finalized_outcomes")[0] == 0


def test_changed_finalized_outcome_file_remains_protected(recovery):
    _, path = _publish_blob(recovery.lifecycle, recovery.binding)
    job_ref = recovery.probe._job_ref({"binding": recovery.binding, "trusted_metadata": recovery.metadata})
    ticket = _digest(job_ref)
    prepared = recovery.lifecycle.directory / "prepared_outcomes" / f"{ticket}.json"
    prepared.parent.mkdir(parents=True, exist_ok=True)
    prepared.write_text("{}")
    outcome_path = recovery.lifecycle.directory / "outcomes" / f"{ticket}.json"
    outcome_path.parent.mkdir(parents=True, exist_ok=True)
    outcome = {**{key: job_ref[key] for key in ("job_id", "step_id", "attempt", "beichen_run_id", "input_sha256")},
        "response_id": "response-fixture", "response_outbox": {"response_id": "response-fixture", "status": "delivered"}}
    outcome_path.write_text(json.dumps(outcome))
    recovery.lifecycle.record_finalized_outcome(job_ref, outcome, outcome_path)
    outcome_path.write_text("{}");
    recovery.lifecycle.record_completion(_completion())
    assert recovery.lifecycle.collect(recovery.probe)["protected_families"] == 1
    assert path.is_file()


def test_unowned_legacy_results_and_paths_outside_new_directories_are_retained(tmp_path):
    lifecycle = FormalArtifactLifecycle(tmp_path / "formal")
    metadata = _metadata()
    metadata.pop("formal_artifact_owner_id")
    binding = _binding(metadata=metadata)
    try:
        lifecycle.register_binding(binding, metadata)
        _, path = _publish_blob(lifecycle, binding)
        lifecycle.note_legacy_unowned()
        lifecycle.record_completion(_completion())
        lifecycle.collect(_safe)
        assert path.is_file()
        assert "xingshi.formal.artifact_legacy_dependencies_unknown" in lifecycle.diagnostics()
        with pytest.raises(FormalArtifactLifecycleError, match="artifact_path_invalid"):
            with lifecycle.publish(binding, "content:" + "a" * 64, "tool_result_blob", ("inputs/authority.json",), 4, False):
                pass
    finally:
        lifecycle.close()


def test_admitted_boundary_catalog_failure_does_not_fail_notice_and_replays_after_restart(tmp_path, monkeypatch):
    lifecycle = FormalArtifactLifecycle(tmp_path / "formal")
    lifecycle.register_binding(_binding(), _metadata())
    _, path = _publish_blob(lifecycle, _binding())
    repository = TaskBoundaryPendingRepository(tmp_path / "data")
    history = ConversationHistoryStore(tmp_path / "data")
    maintenance = FormalArtifactMaintenance(lifecycle, repository, _safe)
    class Bridge:
        def submit_connector_event(self, event, callback):
            trusted = event.model_copy(update={"source": event.source.model_copy(update={"metadata": {
                **event.source.metadata, "beichen_trusted_host_scope": {"owner_id": "owner", "principal_id": "native-owner",
                    "workspace_id": "workspace", "desktop_session_id": "desktop", "desktop_worker_generation": 1},
            }})})
            return callback(trusted, object())
    application = SimpleNamespace(task_boundary_pending=repository,
        runtime=SimpleNamespace(submit_event_with_acceptance=lambda _event, _acceptance:
            SimpleNamespace(accepted=True, duplicate=False, run_id="run_" + "7" * 32, current_status="completed")))
    sidecar = SimpleNamespace(application=application, yichen_bridge=Bridge(), conversation_history=history,
        _formal_artifact_maintenance=maintenance, xingshi_formal_artifacts=SimpleNamespace(artifact_lifecycle=lifecycle),
        self_repair_dispatcher=None)
    for phase in ("start", "end"):
        notice = boundary_notice(phase)
        request = SidecarRequest(request_id=f"boundary-{phase}", operation=XINGSHI_NOTICE_OPERATION,
            trace={}, payload=notice.model_dump(mode="json"), max_output_bytes=4096)
        responder = CaptureResponder()
        with monkeypatch.context() as patch:
            patch.setattr(lifecycle, "record_completion", lambda _evidence: (_ for _ in ()).throw(OSError("catalog down")))
            SidecarApplicationRuntime._handle_xingshi_notice(sidecar, request, responder)
        assert responder.failure is None and responder.result["accepted"] is True
    assert repository.completion_candidates()[0]["receipt_id"] == "receipt-one"
    assert path.is_file()
    lifecycle.close()
    reopened = FormalArtifactLifecycle(tmp_path / "formal")
    try:
        replay = FormalArtifactMaintenance(reopened, TaskBoundaryPendingRepository(tmp_path / "data"), _safe)
        assert replay.run_once()["retired_families"] == 1
        assert not path.exists()
    finally:
        reopened.close()


def test_completion_evidence_requires_trusted_admission_and_survives_consumption(tmp_path):
    repository = TaskBoundaryPendingRepository(tmp_path)
    start, end = boundary_notice(), boundary_notice("end")
    repository.prepare(start, task_boundary_notice_text(start), trusted_scope_validated=True)
    repository.mark_ready(start)
    repository.prepare(end, task_boundary_notice_text(end), trusted_scope_validated=True)
    assert repository.completion_candidates() == []
    repository.mark_ready(end)
    fragments = repository.pending_fragments("owner", "workspace", max_fragments=8, max_characters=32768)
    repository.acknowledge_fragments(fragments, str(new_invocation_id()))
    reopened = TaskBoundaryPendingRepository(tmp_path)
    assert reopened.completion_candidates()[0]["database_workspace_id"] == "database-workspace"
    assert reopened.pending_fragments("owner", "workspace", max_fragments=8, max_characters=32768) == []


@pytest.mark.parametrize("state", ["failed", "cancelled"])
def test_failed_cancelled_and_unproved_legacy_ends_are_not_completion_candidates(state, tmp_path):
    repository = TaskBoundaryPendingRepository(tmp_path)
    start, end = boundary_notice(), boundary_notice("end", state=state)
    repository.prepare(start, task_boundary_notice_text(start), trusted_scope_validated=True)
    repository.mark_ready(start)
    repository.prepare(end, task_boundary_notice_text(end), trusted_scope_validated=True)
    repository.mark_ready(end)
    success = boundary_notice("end")
    repository.prepare(success, task_boundary_notice_text(success))
    repository.mark_ready(success)
    assert repository.completion_candidates() == []
    # The exact validated host replay can fill nullable legacy evidence. Phase
    # 'end' alone never proves that business effects committed successfully.
    repository.prepare(success, task_boundary_notice_text(success), trusted_scope_validated=True)
    repository.mark_ready(success)
    assert repository.completion_candidates()[0]["state"] == "completed"


def _other_boundary(phase):
    value = boundary_notice(phase).model_dump(mode="json")
    value["data"]["formal_run_id"] = "xrun_" + "8" * 32
    suffix = "1" if phase == "start" else value["data"]["outcome_id"]
    value["source_id"] = f"{value['data']['formal_run_id']}:1:{phase}:{suffix}"
    identity = "\0".join((value["kind"], value["actor_id"], value["workspace_id"], value["source_id"]))
    value["notice_id"] = hashlib.sha256(identity.encode()).hexdigest()
    return XingshiNotice.model_validate(value)


@pytest.mark.parametrize("late_kind", ["late_mark_ready", "late_trusted_replay"])
def test_completion_cursor_does_not_skip_late_admission_or_legacy_evidence(late_kind, tmp_path):
    repository = TaskBoundaryPendingRepository(tmp_path)
    first_start, first_end = boundary_notice(), boundary_notice("end")
    repository.prepare(first_start, task_boundary_notice_text(first_start), trusted_scope_validated=True)
    repository.mark_ready(first_start)
    repository.prepare(first_end, task_boundary_notice_text(first_end), trusted_scope_validated=late_kind == "late_mark_ready")
    if late_kind == "late_trusted_replay":
        repository.mark_ready(first_end)
    second_start, second_end = _other_boundary("start"), _other_boundary("end")
    for notice in (second_start, second_end):
        repository.prepare(notice, task_boundary_notice_text(notice), trusted_scope_validated=True)
        repository.mark_ready(notice)
    earlier_cursor = repository.completion_candidates()[-1]["sequence"]
    if late_kind == "late_mark_ready":
        repository.mark_ready(first_end)
    else:
        repository.prepare(first_end, task_boundary_notice_text(first_end), trusted_scope_validated=True)
        repository = TaskBoundaryPendingRepository(tmp_path)
        repository.index_unsequenced_completions(limit=8)
    late = repository.completion_candidates(after_sequence=earlier_cursor)
    assert len(late) == 1 and late[0]["notice_id"] == first_end.notice_id
    repository.mark_ready(first_end)
    repository.index_unsequenced_completions(limit=8)
    assert repository.completion_candidates(after_sequence=earlier_cursor) == late
