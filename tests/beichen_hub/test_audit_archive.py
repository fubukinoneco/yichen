from __future__ import annotations

import hashlib
import json
from pathlib import Path
import sqlite3
from types import SimpleNamespace
import zlib

import pytest
from pydantic import ValidationError

from core.beichen_hub.audit_archive.service import (
    AuditArchiveRequest, AuditArchiveService, MAX_FRAGMENT_BYTES, _decode,
)
from core.beichen_hub.bootstrap_contracts import BootstrapEffectsGate
from core.beichen_hub.experience_journal import ExperienceJournalConfig, ExperienceJournalService
from core.beichen_hub.information_control import InformationControlService
from core.beichen_hub.information_control.contracts import canonical_json_hash
from core.beichen_hub.runtime_evidence import RuntimeEvidenceService
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime
from core.beichen_hub.sidecar_protocol import SidecarRequest
from core.beichen_hub.state_store import RuntimeStateConfig, RuntimeStateService
from core.beichen_hub.xingshi_graph.config import XingshiConfig
from core.beichen_hub.xingshi_graph.schema import (
    AUDIT_ARCHIVE_SCHEMA, TRACE_MIGRATIONS, TRACE_SCHEMA, TRACE_SCHEMA_VERSION,
)
from core.beichen_hub.xingshi_graph.sqlite_database import SQLiteDatabase
from tests.beichen_hub.test_formal_audit_boundary import _formal_event, _register_and_prepare


@pytest.fixture
def owners(tmp_path: Path, request):
    threshold, text = getattr(request, "param", (4096, "private reasoning \u6d4b\u8bd5 " * 10))
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "state"), compression_threshold_bytes=threshold))
    journal = ExperienceJournalService(config=ExperienceJournalConfig(data_directory=str(tmp_path / "journal"), compression_threshold_bytes=threshold))
    evidence = RuntimeEvidenceService(config=XingshiConfig(data_directory=str(tmp_path / "evidence")))
    state.start()
    journal.start()
    evidence.start()
    info = InformationControlService(state.information_control, journal)
    info.start()
    event = _formal_event(source_metadata={"formal_job_id": "xjob_" + "a" * 32}, session_external_id="xjob_" + "a" * 32)
    submitted, prepared = _register_and_prepare(info, state, event, "archive-isolated-fixture")
    thought = info.record_model_thought(event=event, run_id=submitted.run_id, invocation_id="archive-thought-1",
                                       reasoning=text, provider_channel_id="fixture-channel", provider_model_id="fixture-model")
    assert thought is not None
    service = AuditArchiveService(evidence.trace_database, state.information_control, journal,
                                  owner_id="person-archive", workspace_id="workspace-archive")
    value = SimpleNamespace(state=state, journal=journal, evidence=evidence, info=info, service=service,
                            thought=thought, first=prepared.final_information, event=event, run_id=submitted.run_id)
    try:
        yield value
    finally:
        info.stop()
        evidence.stop()
        journal.stop()
        state.stop()


def native_receipt_fixture(owners) -> dict:
    """Only a fixture: the real native consumption query is covered by the PG gate."""
    entry = owners.service.describe(owners.thought.information_id)["entry"]
    receipt = {"receipt_schema_version": 1, "workspace_id": "workspace-archive",
               **{field: entry[field] for field in ("information_id", "origin_m01_seq", "final_hash", "journal_content_hash")},
               "audit_job_id": "xjob_" + "a" * 32, "ingested_at_unix_ms": 100,
               "highest_contiguous_origin_m01_seq": entry["origin_m01_seq"]}
    receipt["readback_sha256"] = canonical_json_hash(receipt)
    return receipt


def command(owners, action="copy", **changes) -> AuditArchiveRequest:
    body = {"schema_version": 1, "action": action, "current_owner_person_id": "person-archive",
            "current_workspace_id": "workspace-archive", "current_worker_generation": 7,
            "information_id": owners.thought.information_id,
            "consumption_receipt": native_receipt_fixture(owners), "completion_receipt_id": "completion-archive-fixture"}
    body.update(changes)
    return AuditArchiveRequest.model_validate(body)


def test_real_owners_roundtrip_and_old_receipt_replay_have_one_copy(owners) -> None:
    before = owners.state.information_control.audit_archive_source(owners.thought.information_id)
    receipt = native_receipt_fixture(owners)
    first = owners.service.handle(command(owners, consumption_receipt=receipt))
    second = owners.service.handle(command(owners, consumption_receipt=receipt))
    assert first["readback_verified"] and not first["duplicate"] and second["duplicate"]
    assert first["archive_id"] == second["archive_id"]
    assert first["delete_permission"] is False and first["copy_only"] is True
    receipt["highest_contiguous_origin_m01_seq"] += 10
    receipt["readback_sha256"] = canonical_json_hash({key: value for key, value in receipt.items() if key != "readback_sha256"})
    assert owners.service.handle(command(owners, consumption_receipt=receipt))["duplicate"]
    db = owners.evidence.trace_database
    assert db.read_one("SELECT count(*) AS n FROM audit_archive_copies")["n"] == 1
    assert db.read_one("SELECT count(*) AS n FROM audit_archive_payloads")["n"] == 4
    assert owners.state.information_control.audit_archive_source(owners.thought.information_id) == before


def test_archive_copy_survives_the_real_full_trace_owner_restart(owners) -> None:
    copied = owners.service.handle(command(owners))
    owners.evidence.stop()
    owners.evidence.start()
    page = owners.service.handle(command(owners, "read"))
    assert page["archive_id"] == copied["archive_id"] and page["eof"]
    assert hashlib.sha256(page["text"].encode("utf-8")).hexdigest() == copied["payloads"]["final"]["sha256"]
    assert json.loads(page["text"])["information_id"] == owners.thought.information_id


@pytest.mark.parametrize("owners", [(0, "reasoning \u6d4b\u8bd5 " * 30), (1, "reasoning \u6d4b\u8bd5 " * 30),
                                    (0, "reasoning \u6d4b\u8bd5 " * 25000)], indirect=True)
def test_each_payload_complete_fragment_readback_uses_raw_utf8_hash_domain(owners) -> None:
    result = owners.service.handle(command(owners))
    for kind, metadata in result["payloads"].items():
        offset, chunks = 0, []
        while True:
            page = owners.service.handle(command(owners, "read", payload_kind=kind, offset=offset, max_bytes=65536))
            raw = page["text"].encode("utf-8")
            assert len(raw) <= MAX_FRAGMENT_BYTES
            assert hashlib.sha256(raw).hexdigest() == page["fragment_sha256"]
            chunks.append(raw)
            offset = page["next_offset"]
            if page["eof"]:
                break
        complete = b"".join(chunks)
        assert len(complete) == metadata["bytes"]
        assert hashlib.sha256(complete).hexdigest() == metadata["sha256"]
        json.loads(complete)


@pytest.mark.parametrize("field", ["origin_m01_seq", "final_hash", "journal_content_hash", "audit_job_id"])
def test_receipt_must_bind_the_exact_original_source(owners, field: str) -> None:
    receipt = native_receipt_fixture(owners)
    receipt[field] = receipt[field] + 1 if field == "origin_m01_seq" else ("xjob_" if field == "audit_job_id" else "") + "f" * (32 if field == "audit_job_id" else 64)
    receipt["highest_contiguous_origin_m01_seq"] = max(receipt["highest_contiguous_origin_m01_seq"], receipt["origin_m01_seq"])
    receipt["readback_sha256"] = canonical_json_hash({key: value for key, value in receipt.items() if key != "readback_sha256"})
    with pytest.raises(ValueError, match="receipt_binding"):
        owners.service.handle(command(owners, consumption_receipt=receipt))
    assert owners.evidence.trace_database.read_one("SELECT count(*) AS n FROM audit_archive_copies")["n"] == 0


def test_non_reasoning_first_and_lifecycle_objects_are_not_candidates(owners) -> None:
    with pytest.raises(ValueError):
        owners.service.describe(owners.first.information_id)
    lifecycle = owners.info.record_lifecycle_information(event=owners.event, run_id=owners.run_id,
        event_name="error_or_effect_is_never_an_archive_candidate", observed_at=owners.thought.observed_at,
        data={"retryable": True}, idempotency_key="archive-lifecycle-negative", step_id="archive-negative")
    with pytest.raises(ValueError, match="not_allowlisted"):
        owners.service.describe(lifecycle.information_id)


@pytest.mark.parametrize("column", ["channel_payload_sha256", "final_payload_sha256", "journal_receipt_sha256"])
def test_corrupt_legacy_payload_is_rejected_without_isolating_or_rewriting_source(owners, column: str) -> None:
    request = command(owners)
    with owners.state._database.transaction() as connection:
        connection.execute(f"UPDATE information_records SET {column}=? WHERE information_id=?",
                           ("f" * 64, owners.thought.information_id))
    before = dict(owners.state._database.read_one("SELECT * FROM information_records WHERE information_id=?", (owners.thought.information_id,)))
    with pytest.raises(ValueError, match="source_corrupt"):
        owners.service.handle(request)
    assert dict(owners.state._database.read_one("SELECT * FROM information_records WHERE information_id=?", (owners.thought.information_id,))) == before


def test_m01_payload_and_content_hash_domains_are_independently_checked(owners) -> None:
    request = command(owners)
    with owners.journal._database.transaction() as connection:
        connection.execute("UPDATE experience_entries SET payload_sha256=? WHERE sequence=?",
                           ("f" * 64, request.consumption_receipt.origin_m01_seq))
    with pytest.raises(ValueError, match="M01 payload hash"):
        owners.service.handle(request)


def test_archive_rows_are_immutable_and_corrupt_copy_cannot_pass_readback(owners) -> None:
    owners.service.handle(command(owners))
    for table in ("audit_archive_copies", "audit_archive_payloads"):
        with pytest.raises(sqlite3.IntegrityError, match="immutable"):
            with owners.evidence.trace_database.transaction() as connection:
                connection.execute(f"DELETE FROM {table}")
    with pytest.raises(ValueError, match="offset_invalid"):
        owners.service.handle(command(owners, "read", offset=2**40))
    with owners.evidence.trace_database.transaction() as connection:
        connection.execute("DROP TRIGGER audit_archive_payload_no_update")
        connection.execute("UPDATE audit_archive_payloads SET payload=? WHERE source_kind='final'", (b'{"damaged":true}',))
    with pytest.raises(ValueError, match="copy_corrupt"):
        owners.service.handle(command(owners, "read"))


def test_archive_scope_and_request_bounds_fail_closed(owners) -> None:
    owners.service.handle(command(owners))
    other = AuditArchiveService(owners.evidence.trace_database, owners.state.information_control, owners.journal,
                                owner_id="other-person", workspace_id="workspace-archive")
    with pytest.raises(ValueError, match="scope_mismatch"):
        other.handle(command(owners, "read"))
    for action in ("copy", "read"):
        direct = command(owners, action).model_copy(update={"current_owner_person_id": "other-person"})
        with pytest.raises(ValueError, match="scope_mismatch"):
            getattr(owners.service, action)(direct)
    assert owners.evidence.trace_database.read_one("SELECT count(*) AS n FROM audit_archive_copies")["n"] == 1
    for changes in ({"current_workspace_id": "other-workspace"}, {"max_bytes": MAX_FRAGMENT_BYTES + 1},
                    {"path": "other.sqlite"}, {"consumption_receipt": None}, {"delete_permission": True}):
        with pytest.raises(ValidationError):
            command(owners, **changes)


def test_existing_copy_conflicts_are_checked_inside_the_append_transaction(owners) -> None:
    owners.service.handle(command(owners))
    before = dict(owners.evidence.trace_database.read_one("SELECT * FROM audit_archive_copies"))
    with pytest.raises(ValueError, match="copy_conflict"):
        owners.service.handle(command(owners, completion_receipt_id="different-completion"))
    with owners.state._database.transaction() as connection:
        row = connection.execute("SELECT channel_payload FROM information_records WHERE information_id=?", (owners.thought.information_id,)).fetchone()
        connection.execute("UPDATE information_records SET channel_payload_codec='json+zlib',channel_payload=? WHERE information_id=?",
                           (zlib.compress(bytes(row[0])), owners.thought.information_id))
    with pytest.raises(ValueError, match="copy_conflict"):
        owners.service.handle(command(owners))
    assert dict(owners.evidence.trace_database.read_one("SELECT * FROM audit_archive_copies")) == before
    assert owners.evidence.trace_database.read_one("SELECT count(*) AS n FROM audit_archive_payloads")["n"] == 4


def test_partial_archive_append_failure_rolls_back_every_payload_and_header(owners) -> None:
    request = command(owners)
    with owners.evidence.trace_database.transaction() as connection:
        connection.execute("""CREATE TRIGGER fail_archive_fixture BEFORE INSERT ON audit_archive_payloads
            WHEN NEW.source_kind='m01' BEGIN SELECT RAISE(ABORT, 'isolated append failure'); END""")
    with pytest.raises(sqlite3.IntegrityError, match="isolated append failure"):
        owners.service.handle(request)
    assert owners.evidence.trace_database.read_one("SELECT count(*) AS n FROM audit_archive_copies")["n"] == 0
    assert owners.evidence.trace_database.read_one("SELECT count(*) AS n FROM audit_archive_payloads")["n"] == 0


def test_sidecar_hook_requires_bootstrap_owner_and_generation(owners) -> None:
    runtime = object.__new__(SidecarApplicationRuntime)
    runtime.application = SimpleNamespace(runtime_evidence=owners.evidence, runtime_state=owners.state, experience_journal=owners.journal)
    runtime._native_conversation_reset_owner_id = "person-archive"
    runtime._bootstrap_effects_gate = BootstrapEffectsGate(7)
    runtime._bootstrap_effects_gate.grant("a" * 64)
    class Responder:
        result = None
        error = None
        def complete(self, result): self.result = result
        def fail(self, code, **kwargs): self.error = code
    for owner, generation, permitted in (("person-archive", 7, True), ("other", 7, False), ("person-archive", 8, False)):
        body = command(owners).model_dump()
        body.update(current_owner_person_id=owner, current_worker_generation=generation)
        responder = Responder()
        runtime._handle_audit_archive(SidecarRequest("archive-request", "xingshi.formal.audit_archive", {}, body, 1_000_000), responder)
        assert (responder.result is not None) is permitted
        if not permitted:
            assert responder.error == "audit_archive.scope_mismatch"


def test_decode_is_bounded_and_rejects_trailing_compression_bad_utf8_and_hash() -> None:
    raw = b'{"x":"ok"}'
    base = {"codec": "json", "payload": raw, "sha256": hashlib.sha256(raw).hexdigest(), "bytes": len(raw)}
    assert _decode(base)[0] == raw
    for changed in ({"sha256": "f" * 64}, {"codec": "json+zlib", "payload": zlib.compress(raw) + b"trailing"},
                    {"codec": "json+zlib", "payload": zlib.compress(b"x" * 10000), "bytes": 10},
                    {"payload": b"\xff", "bytes": 1, "sha256": hashlib.sha256(b"\xff").hexdigest()}):
        with pytest.raises((ValueError, UnicodeError)):
            _decode({**base, **changed})


def test_three_to_four_migration_preserves_trace_cursor_key_and_retention_gaps(tmp_path: Path) -> None:
    path = tmp_path / "full_trace.sqlite3"
    old = SQLiteDatabase(path, schema_name="full_trace", supported_schema_version=3,
        schema_sql=TRACE_SCHEMA.removesuffix(AUDIT_ARCHIVE_SCHEMA), busy_timeout_ms=1000,
        migrations={key: value for key, value in TRACE_MIGRATIONS.items() if key < 3})
    old.start()
    key = old.read_one("SELECT value FROM schema_meta WHERE key='trace_diagnostic_cursor_key'")["value"]
    with old.transaction() as connection:
        connection.execute("INSERT INTO trace_diagnostic_runs(run_id, started_row) VALUES('preserved-run',1)")
        connection.execute("INSERT INTO trace_record_gaps(row_number,run_id,category) VALUES(5,'preserved-run','tool_call')")
    old.stop()
    current = SQLiteDatabase(path, schema_name="full_trace", supported_schema_version=TRACE_SCHEMA_VERSION,
        schema_sql=TRACE_SCHEMA, busy_timeout_ms=1000, migrations=TRACE_MIGRATIONS)
    current.start()
    try:
        assert current.read_one("SELECT value FROM schema_meta WHERE key='trace_diagnostic_cursor_key'")["value"] == key
        assert current.read_one("SELECT count(*) AS n FROM trace_record_gaps")["n"] == 1
        assert current.read_one("SELECT count(*) AS n FROM trace_diagnostic_runs")["n"] == 1
        assert current.read_one("SELECT count(*) AS n FROM audit_archive_copies")["n"] == 0
    finally:
        current.stop()
