from __future__ import annotations

from datetime import timedelta
import importlib.util
import json
import os
from pathlib import Path
import sqlite3

import pytest

from core.beichen_hub.contracts import new_run_id, utc_now
from core.beichen_hub.runtime_evidence import RuntimeEvidenceService
from core.beichen_hub.xingshi_graph.config import XingshiConfig
from tests.beichen_hub.test_prompt_snapshot_retention import SnapshotFactory


SPEC = importlib.util.spec_from_file_location(
    "isolated_prompt_audit_20261104", Path(__file__).with_name("isolated-prompt-audit-20261104.py")
)
AUDIT = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(AUDIT)


@pytest.fixture
def owned_scope(tmp_path, monkeypatch):
    monkeypatch.setattr(AUDIT, "WORKSPACE", tmp_path)
    root = tmp_path / ".validation" / "beichen-live-20261104-offline"
    person = "a" * 64
    directory = root / "data" / "sidecars" / "beichen" / person / "runtime_state" / "beichen_hub" / "xingshi_graph"
    directory.mkdir(parents=True)
    started = utc_now() - timedelta(seconds=1)
    run = new_run_id()
    request = "conversation-isolated-20261104-offline"
    text = "SYNTHETIC_INPUT_ONLY_20261104"
    report = {"kind": AUDIT.KIND, "schema_version": 1, "initial_data_empty": True,
              "started_at_utc": started.isoformat(), "paths": {"root": str(root), "data": str(root / "data")},
              "identity": {"person_id": person, "personal_workspace_id": "b" * 32, "session_kind": "formal_device"},
              "native_location": {"data_root": str(root / "data")},
              "configuration": {"channel_id": "offline-only", "model_id": "offline-only"},
              "tasks": [{"request_id": request, "run_id": run, "started_at_utc": started.isoformat(), "input_sha256": AUDIT.digest(text)}]}
    (root / "report.json").write_text(json.dumps(report), encoding="utf-8")
    evidence = RuntimeEvidenceService(config=XingshiConfig(data_directory=str(directory)))
    evidence.start()
    try:
        factory = SnapshotFactory(evidence, root / "offline-persona")
        first = factory.make(created_at=utc_now(), run_id=run, text=text)
        evidence.prompt_snapshots.save(first)
        second = factory.make(created_at=utc_now(), run_id=run, text=text)
        evidence.prompt_snapshots.save(second)
        yield root, request, text, evidence, first, second
    finally:
        evidence.stop()


def test_readonly_audit_restores_real_v3_references_without_exporting_bodies(owned_scope):
    root, request, text, evidence, first, second = owned_scope
    row = evidence.trace_database.read_one("SELECT * FROM prompt_snapshots WHERE snapshot_id = ?", (second.snapshot_id,))
    stored = evidence.prompt_snapshots._codec.decode(codec=row["payload_codec"], payload=bytes(row["payload"]), sha256=row["payload_sha256"])
    assert any(stored["message_references"])
    result = AUDIT.audit(root, request, text)
    assert result["source"]["sqlite_mode"] == "ro"
    assert result["source"]["private_bodies_exported"] is False
    assert len(result["snapshots"]) == 2
    assert {row["snapshot_id"] for row in result["snapshots"]} == {first.snapshot_id, second.snapshot_id}
    assert all(row["checks"]["messages_hash_valid"] for row in result["snapshots"])
    assert all(row["checks"]["current_input_in_separate_user_message"] for row in result["snapshots"])
    assert all(row["checks"]["framework_matches_source_template"] for row in result["snapshots"])
    assert result["status"] == "explicit_check_gaps"
    assert text not in json.dumps(result)


def test_scope_rejects_unrecorded_request_and_other_root(owned_scope, tmp_path):
    root, request, text, *_ = owned_scope
    with pytest.raises(ValueError, match="original_diagnostic_run_required"):
        AUDIT.audit(root, "conversation-isolated-20261104-not-recorded", text)
    with pytest.raises(ValueError, match="new_run_root_required"):
        AUDIT.load_scope(tmp_path, request)


def test_exact_input_digest_is_required_before_private_snapshot_decode(owned_scope):
    root, request, *_ = owned_scope
    with pytest.raises(ValueError, match="synthetic_input_digest_mismatch"):
        AUDIT.audit(root, request, "different synthetic input")


@pytest.mark.skipif(os.name != "nt", reason="Windows native extended path projection")
def test_native_extended_path_binds_same_owned_directory(owned_scope):
    root, request, *_ = owned_scope
    path = root / "report.json"
    report = json.loads(path.read_text(encoding="utf-8"))
    report["native_location"]["data_root"] = "\\\\?\\" + str(root / "data")
    path.write_text(json.dumps(report), encoding="utf-8")
    assert AUDIT.load_scope(root, request)[2].is_relative_to(root / "data")


@pytest.mark.parametrize("replacement", ["missing", "other"])
def test_native_data_binding_still_rejects_other_or_missing_directory(owned_scope, replacement):
    root, request, *_ = owned_scope
    other = root / replacement
    if replacement == "other":
        other.mkdir()
    path = root / "report.json"
    report = json.loads(path.read_text(encoding="utf-8"))
    report["native_location"]["data_root"] = str(other)
    path.write_text(json.dumps(report), encoding="utf-8")
    with pytest.raises(ValueError, match="native_data_binding_required"):
        AUDIT.load_scope(root, request)


def test_database_adapter_rejects_any_write_and_cross_run_reference(owned_scope):
    root, _, _, evidence, first, _ = owned_scope
    database = evidence.trace_database.path
    with sqlite3.connect(database.as_uri() + "?mode=ro", uri=True) as connection:
        connection.row_factory = sqlite3.Row
        connection.execute("PRAGMA query_only=ON")
        with pytest.raises(sqlite3.OperationalError, match="readonly"):
            connection.execute("DELETE FROM prompt_snapshots")
        adapter = AUDIT.ReadOnlySnapshotDatabase(connection, "different-run", utc_now() - timedelta(seconds=10), {})
        with pytest.raises(ValueError, match="snapshot_reference_outside_current_run"):
            adapter.read_one("SELECT * FROM prompt_snapshots WHERE snapshot_id = ?", (first.snapshot_id,))
        with pytest.raises(ValueError, match="repository_read_contract_changed"):
            adapter.read_one("DELETE FROM prompt_snapshots", ())
