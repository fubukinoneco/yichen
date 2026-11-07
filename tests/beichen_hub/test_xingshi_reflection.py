from __future__ import annotations

import hashlib
import json
import sqlite3
import threading
from datetime import datetime, timedelta, timezone
from types import SimpleNamespace

import pytest
from pydantic import ValidationError

from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub.sidecar_application import (
    XINGSHI_FORMAL_REFLECTION_PREPARE_OPERATION,
    XINGSHI_FORMAL_REFLECTION_SUBMIT_DRAFT_OPERATION,
    XINGSHI_FORMAL_REFLECTION_TASK_PREVIEW_OPERATION,
    XINGSHI_FORMAL_REFLECTION_TARGET_OPERATION,
    SidecarApplicationRuntime,
)
from core.beichen_hub.sidecar_protocol import SidecarRequest
from core.beichen_hub.xingshi_graph.notebook_v3 import (
    NOTEBOOK_V3_SCHEMA_VERSION,
    NotebookIncrementalBackupService,
    NotebookIncrementalRestoreService,
    SQLiteNotebookV3Repository,
)
from core.beichen_hub.xingshi_graph.formal_task_capabilities import (
    XingshiFormalTaskCapabilityProvider,
)
from core.beichen_hub.xingshi_graph.formal_analysis import (
    ImmutablePromptChangeDocumentV1,
    XingshiFormalProposalEnvelope,
    XingshiReflectionEvidenceBundle,
    XingshiReflectionPrepareReceipt,
    XingshiReflectionTargetReceipt,
    XingshiReflectionTaskPreviewReceipt,
    XingshiTargetJournalBinding,
    proposal_payload,
)
import core.beichen_hub.xingshi_graph.formal_analysis as formal_analysis_module

from .test_sidecar_application import CaptureResponder, resource_fixture


def _canonical(value: object) -> str:
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"))


def _sha(value: object) -> str:
    return hashlib.sha256(_canonical(value).encode()).hexdigest()


def _prepare(
    repository: SQLiteNotebookV3Repository,
    *,
    run: str,
    checked_at: datetime,
    evidence: dict[str, object] | None,
) -> dict[str, object]:
    request = {
        "schema_version": 1,
        "formal_run_id": run,
        "formal_step_id": "07-self-reflection",
        "daily_commit_receipt_sha256": "a" * 64,
        "daily_source_manifest_sha256": "b" * 64,
        "checked_at": checked_at.isoformat(),
        "daily_cutoff": checked_at.isoformat(),
    }
    target_receipt = repository.inspect_reflection_target(request)
    return repository.prepare_reflection(
        {**request, "target_receipt": target_receipt},
        evidence_bundle=evidence,
    )


def _preview(
    repository: SQLiteNotebookV3Repository,
    *,
    run: str,
    checked_at: datetime,
) -> dict[str, object]:
    return repository.inspect_reflection_task_preview(
        {
            "schema_version": 1,
            "formal_run_id": run,
            "formal_step_id": "02-daily-cognition",
            "daily_source_manifest_sha256": "b" * 64,
            "checked_at": checked_at.isoformat(),
            "daily_cutoff": checked_at.isoformat(),
        }
    )


def _evidence(target: dict[str, object], cutoff: datetime) -> dict[str, object]:
    content = "P0 evidence for the complete reflection window."
    batch_ref = "xingshi-formal-batch:" + "d" * 64
    body: dict[str, object] = {
        "schema_version": 1,
        "field_key": "self_reflection_reference",
        "target_revision": target["revision"],
        "window_start": target["modified_at"],
        "window_end_exclusive": cutoff.isoformat(),
        "record_count": 1,
        "source_fingerprint_sha256": "c" * 64,
        "p0_batch_refs": [batch_ref],
        "p0_batches": [
            {
                "batch_ref": batch_ref,
                "record_refs": ["memory-record-1"],
                "content": content,
                "batch_sha256": hashlib.sha256(content.encode()).hexdigest(),
            }
        ],
        "coverage_complete": True,
    }
    return {**body, "coverage_sha256": _sha(body)}


def test_reflection_receipts_and_target_binding_do_not_rehash(monkeypatch) -> None:
    target = {
        "field_key": "self_reflection_reference",
        "revision": 0,
        "content": "",
        "modified_at": None,
        "content_sha256": "a" * 64,
    }
    checked_at = "2026-09-20T13:00:00+00:00"
    daily_cutoff = "2026-09-20T12:00:00+00:00"
    evidence = _evidence(
        {"revision": 0, "modified_at": "2026-09-20T11:00:00+00:00"},
        datetime.fromisoformat(daily_cutoff),
    )

    def unexpected_hash(*_args, **_kwargs):
        raise AssertionError("trusted reflection data must not be rehashed")

    monkeypatch.setattr(formal_analysis_module.hashlib, "sha256", unexpected_hash)
    XingshiReflectionEvidenceBundle.model_validate(evidence)
    preview = XingshiReflectionTaskPreviewReceipt.model_validate(
        {
            "schema_version": 1,
            "formal_run_id": "formal-run-1",
            "formal_step_id": "07-self-reflection",
            "daily_source_manifest_sha256": "b" * 64,
            "checked_at": checked_at,
            "daily_cutoff": daily_cutoff,
            "target": target,
            "blank": True,
            "mature_strictly_over_7d": False,
            "already_reviewed": False,
            "input_sha256": "c" * 64,
            "preview_receipt_sha256": "d" * 64,
        }
    )
    target_receipt = XingshiReflectionTargetReceipt.model_validate(
        {
            "schema_version": 1,
            "formal_run_id": "formal-run-1",
            "formal_step_id": "07-self-reflection",
            "daily_commit_receipt_sha256": "e" * 64,
            "daily_source_manifest_sha256": "b" * 64,
            "checked_at": checked_at,
            "daily_cutoff": daily_cutoff,
            "target": target,
            "blank": True,
            "mature_strictly_over_7d": False,
            "input_sha256": "c" * 64,
            "target_receipt_sha256": "d" * 64,
        }
    )
    XingshiReflectionPrepareReceipt.model_validate(
        {
            "schema_version": 1,
            "execution_id": "execution-1",
            "formal_run_id": "formal-run-1",
            "formal_step_id": "07-self-reflection",
            "daily_commit_receipt_sha256": "e" * 64,
            "daily_source_manifest_sha256": "b" * 64,
            "checked_at": checked_at,
            "daily_cutoff": daily_cutoff,
            "eligibility": "empty",
            "score_allowed": False,
            "target": target,
            "evidence_window": None,
            "review_id": None,
            "input_sha256": "c" * 64,
            "receipt_sha256": "d" * 64,
        }
    )
    ImmutablePromptChangeDocumentV1.model_validate(
        {
            "schema_version": 1,
            "document_kind": "immutable_prompt_change",
            "operation": "replace",
            "target_kind": "persona_prompt",
            "target_id": "persona-1",
            "expected_prompt_sha256": "e" * 64,
            "replacement_utf8": "replacement",
            "document_sha256": "f" * 64,
        }
    )
    binding = XingshiTargetJournalBinding.model_validate(
        {
            "journal_id": "daily:daily_event:2026-09-20",
            "expected_revision": None,
            "snapshot_sha256": "a" * 64,
            "snapshot": None,
            "absence_proof_sha256": "b" * 64,
        }
    )
    formal_analysis_module._validate_target_journal_binding(
        binding,
        workspace_id="workspace-1",
        task_kind=formal_analysis_module.XingshiFormalTaskKind.DAILY_EVENT,
        period_key="2026-09-20",
    )
    assert preview.formal_run_id == target_receipt.formal_run_id


def _result(
    prepared: dict[str, object],
    *,
    score: int | None,
    update: dict[str, object] | None = None,
    document: dict[str, object] | None = None,
) -> dict[str, object]:
    return {
        "schema_version": 1,
        "execution_id": prepared["execution_id"],
        "prepare_receipt_sha256": prepared["receipt_sha256"],
        "score": score,
        "rationale": "Bounded review result.",
        "active_note_update": update,
        "prompt_change_document": document,
    }


def _document() -> dict[str, object]:
    body: dict[str, object] = {
        "schema_version": 1,
        "document_kind": "immutable_prompt_change",
        "operation": "replace",
        "target_kind": "work_mode_prompt",
        "target_id": "research",
        "expected_prompt_sha256": "e" * 64,
        "replacement_utf8": "Use a more careful research mode.",
    }
    return {**body, "document_sha256": _sha(body)}


@pytest.fixture
def repository(tmp_path):
    value = SQLiteNotebookV3Repository(tmp_path / "notebook.sqlite3")
    value.start()
    try:
        yield value
    finally:
        value.stop()


def test_schema_v1_migrates_to_current(tmp_path) -> None:
    path = tmp_path / "migrate.sqlite3"
    connection = sqlite3.connect(path)
    connection.execute("CREATE TABLE schema_meta(key TEXT PRIMARY KEY, value TEXT NOT NULL)")
    connection.execute("INSERT INTO schema_meta VALUES('schema_version', '1')")
    # A v1 database already owned the ledger tombstone table; v3 adds the two
    # host-proof columns. A schema_meta-only file is corruption, not a v1
    # migration fixture, and must not be silently accepted as one.
    connection.execute(
        """
        CREATE TABLE thread_ledger_tombstones (
            logical_work_thread_id TEXT NOT NULL,
            thread_work_generation INTEGER NOT NULL,
            destroy_outbox_id TEXT NOT NULL UNIQUE,
            destroy_idempotency_key TEXT NOT NULL UNIQUE,
            fencing_token TEXT NOT NULL,
            terminal_kind TEXT NOT NULL,
            container_revision INTEGER NOT NULL,
            destroyed_at TEXT NOT NULL,
            receipt_sha256 TEXT NOT NULL,
            PRIMARY KEY(logical_work_thread_id, thread_work_generation)
        )
        """
    )
    connection.commit()
    connection.close()

    repository = SQLiteNotebookV3Repository(path)
    repository.start()
    repository.stop()
    connection = sqlite3.connect(path)
    try:
        assert connection.execute(
            "SELECT value FROM schema_meta WHERE key='schema_version'"
        ).fetchone()[0] == str(NOTEBOOK_V3_SCHEMA_VERSION)
        tables = {
            row[0]
            for row in connection.execute(
                "SELECT name FROM sqlite_master WHERE type='table'"
            )
        }
        assert {
            "active_note_reflection_executions",
            "active_note_reflection_reviews",
            "active_note_reflection_governance",
        } <= tables
    finally:
        connection.close()


def test_empty_and_exactly_seven_days_are_observed_without_score(repository) -> None:
    now = datetime(2026, 8, 27, tzinfo=timezone.utc)
    empty = _prepare(repository, run="run-empty", checked_at=now, evidence=None)
    assert empty["eligibility"] == "empty"
    assert empty["score_allowed"] is False
    committed = repository.commit_reflection(
        _result(empty, score=None),
        result_artifact_ref="xingshi-formal-transfer:reflection_result:" + "1" * 64,
        result_artifact_sha256="1" * 64,
    )
    assert committed["decision"] == "observed_without_score"

    field = repository.set_active_note(
        "self_reflection_reference",
        content="Review how I verify claims.",
        expected_revision=0,
        modified_by="test",
    ).to_dict()
    modified = datetime(2026, 8, 20, tzinfo=timezone.utc)
    with repository.database.transaction() as connection:
        connection.execute(
            "UPDATE active_note_fields SET modified_at=? WHERE field_key=?",
            (modified.isoformat(), "self_reflection_reference"),
        )
    field["modified_at"] = modified.isoformat()
    exact = _prepare(
        repository,
        run="run-exact-seven",
        checked_at=modified + timedelta(days=7),
        evidence=_evidence(field, modified + timedelta(days=7)),
    )
    assert exact["eligibility"] == "not_mature"
    assert exact["score_allowed"] is False
    with pytest.raises(ValueError, match="notebook.reflection_score_not_allowed"):
        repository.commit_reflection(
            _result(
                exact,
                score=None,
                update={
                    "expected_revision": exact["target"]["revision"],
                    "content": "Do not write this before the seven-day review.",
                    "reason": None,
                },
            ),
            result_artifact_ref="xingshi-formal-transfer:reflection_result:" + "7" * 64,
            result_artifact_sha256="7" * 64,
        )


def test_task_preview_is_read_only_and_uses_strictly_over_seven_days(
    repository,
) -> None:
    field = repository.set_active_note(
        "self_reflection_reference",
        content="Review only after the complete observation window.",
        expected_revision=0,
        modified_by="test",
    ).to_dict()
    modified = datetime(2026, 8, 20, tzinfo=timezone.utc)
    with repository.database.transaction() as connection:
        connection.execute(
            "UPDATE active_note_fields SET modified_at=? WHERE field_key=?",
            (modified.isoformat(), "self_reflection_reference"),
        )

    def row_count(table: str) -> int:
        row = repository.database.read_one(f"SELECT COUNT(*) AS count FROM {table}")
        assert row is not None
        return int(row["count"])

    before = (
        row_count("active_note_reflection_executions"),
        row_count("active_note_reflection_reviews"),
    )
    exact = _preview(
        repository,
        run="run-preview-exact-seven",
        checked_at=modified + timedelta(days=7),
    )
    due = _preview(
        repository,
        run="run-preview-due",
        checked_at=modified + timedelta(days=7, microseconds=1),
    )
    assert exact["target"]["revision"] == field["revision"]
    assert exact["mature_strictly_over_7d"] is False
    assert due["mature_strictly_over_7d"] is True
    assert _preview(
        repository,
        run="run-preview-due",
        checked_at=modified + timedelta(days=7, microseconds=1),
    ) == due
    assert (
        row_count("active_note_reflection_executions"),
        row_count("active_note_reflection_reviews"),
    ) == before


def test_task_preview_reports_review_reserved_by_another_execution(repository) -> None:
    field = repository.set_active_note(
        "self_reflection_reference",
        content="A mature observation.",
        expected_revision=0,
        modified_by="test",
    ).to_dict()
    modified = datetime.fromisoformat(str(field["modified_at"]))
    checked_at = modified + timedelta(days=8)
    prepared = _prepare(
        repository,
        run="run-first-review",
        checked_at=checked_at,
        evidence=_evidence(field, checked_at),
    )
    assert prepared["eligibility"] == "due"

    preview = _preview(
        repository,
        run="run-later-daily-cognition",
        checked_at=checked_at,
    )
    assert preview["mature_strictly_over_7d"] is True
    assert preview["already_reviewed"] is True


def test_current_proposal_hash_includes_explicit_null_reflection() -> None:
    current = {
        "schema_version": 1,
        "run_id": "formal-run-current",
        "step_id": "03-daily-event",
        "source_manifest_sha256": "a" * 64,
        "proposal_mode": "task_bound_direct",
        "events": [],
        "cognitions": [],
        "cognition_revisions": [],
        "relationships": [],
        "temporary_knowledge": [],
        "organizations": [],
        "organization_memberships": [],
        "journals": [],
        "self_reflection": None,
    }
    envelope = XingshiFormalProposalEnvelope.model_validate(current)
    payload, output_sha256 = proposal_payload(envelope)
    assert payload == current
    assert output_sha256 == _sha(current)


def test_empty_reflection_can_optionally_seed_one_note_without_scoring(repository) -> None:
    now = datetime(2026, 8, 27, tzinfo=timezone.utc)
    prepared = _prepare(repository, run="run-empty-initial-note", checked_at=now, evidence=None)
    assert prepared["eligibility"] == "empty"
    assert prepared["score_allowed"] is False

    result = _result(
        prepared,
        score=None,
        update={
            "expected_revision": prepared["target"]["revision"],
            "content": "Check whether observations improve claim verification.",
            "reason": "A cautious initial reminder is warranted.",
        },
    )
    assert result["score"] is None
    assert result["active_note_update"]["expected_revision"] == prepared["target"]["revision"]
    receipt = repository.commit_reflection(
        result,
        result_artifact_ref="xingshi-formal-transfer:reflection_result:" + "8" * 64,
        result_artifact_sha256="8" * 64,
    )
    assert receipt["decision"] == "observed_without_score"
    assert receipt["review_id"] is None
    assert receipt["state"] == "active_note_updated"
    field = repository.read_active_notes()[3]
    assert field.content == "Check whether observations improve claim verification."
    assert field.modified_at is not None

def test_target_preflight_hashes_are_stable_and_drift_does_not_consume_review(
    repository,
) -> None:
    field = repository.set_active_note(
        "self_reflection_reference",
        content="Original target",
        expected_revision=0,
        modified_by="test",
    ).to_dict()
    modified = datetime.fromisoformat(str(field["modified_at"]))
    cutoff = modified + timedelta(days=8)
    request = {
        "schema_version": 1,
        "formal_run_id": "run-target-drift",
        "formal_step_id": "07-self-reflection",
        "daily_commit_receipt_sha256": "a" * 64,
        "daily_source_manifest_sha256": "b" * 64,
        "checked_at": cutoff.isoformat(),
        "daily_cutoff": cutoff.isoformat(),
    }
    target = repository.inspect_reflection_target(request)
    assert repository.inspect_reflection_target(request) == target
    assert target["input_sha256"] == _sha(request)
    assert target["target"]["content_sha256"] == hashlib.sha256(
        str(target["target"]["content"]).encode("utf-8")
    ).hexdigest()
    assert target["target_receipt_sha256"] == _sha(
        {key: value for key, value in target.items() if key != "target_receipt_sha256"}
    )

    repository.set_active_note(
        "self_reflection_reference",
        content="Concurrent human update",
        expected_revision=1,
        modified_by="human",
    )
    with pytest.raises(RuntimeError, match="notebook.reflection_target_drift"):
        repository.prepare_reflection(
            {**request, "target_receipt": target},
            evidence_bundle=_evidence(field, cutoff),
        )

    current_target = repository.inspect_reflection_target(request)
    prepared = repository.prepare_reflection(
        {**request, "target_receipt": current_target},
        evidence_bundle=_evidence(current_target["target"], cutoff),
    )
    assert prepared["eligibility"] == "due"


@pytest.mark.parametrize(
    ("score", "decision"),
    [(1, "rethink"), (3, "rethink"), (4, "optimize"), (5, "optimize"),
     (6, "refine_and_test"), (8, "refine_and_test")],
)
def test_due_revision_is_exactly_once_and_score_bands_are_code_mapped(
    tmp_path, score: int, decision: str
) -> None:
    repository = SQLiteNotebookV3Repository(tmp_path / f"score-{score}.sqlite3")
    repository.start()
    try:
        field = repository.set_active_note(
            "self_reflection_reference", content="A", expected_revision=0, modified_by="test"
        ).to_dict()
        modified = datetime.fromisoformat(str(field["modified_at"]))
        cutoff = modified + timedelta(days=7, microseconds=1)
        prepared = _prepare(
            repository, run=f"run-score-{score}", checked_at=cutoff,
            evidence=_evidence(field, cutoff),
        )
        assert prepared["eligibility"] == "due"
        receipt = repository.commit_reflection(
            _result(prepared, score=score),
            result_artifact_ref="xingshi-formal-transfer:reflection_result:" + f"{score:x}" * 64,
            result_artifact_sha256=f"{score:x}" * 64,
        )
        assert receipt["decision"] == decision
        duplicate_revision = _prepare(
            repository, run=f"run-duplicate-{score}", checked_at=cutoff,
            evidence=_evidence(field, cutoff),
        )
        assert duplicate_revision["eligibility"] == "already_reviewed"
        assert duplicate_revision["score_allowed"] is False
    finally:
        repository.stop()


def test_optional_update_uses_cas_and_never_overwrites_conflict(repository) -> None:
    field = repository.set_active_note(
        "self_reflection_reference", content="Original", expected_revision=0, modified_by="test"
    ).to_dict()
    modified = datetime.fromisoformat(str(field["modified_at"]))
    cutoff = modified + timedelta(days=8)
    prepared = _prepare(repository, run="run-conflict", checked_at=cutoff, evidence=_evidence(field, cutoff))
    repository.set_active_note(
        "self_reflection_reference", content="Human changed it", expected_revision=1, modified_by="human"
    )
    receipt = repository.commit_reflection(
        _result(
            prepared,
            score=4,
            update={"expected_revision": 1, "content": "Model suggestion", "reason": None},
        ),
        result_artifact_ref="xingshi-formal-transfer:reflection_result:" + "2" * 64,
        result_artifact_sha256="2" * 64,
    )
    assert receipt["state"] == "active_note_revision_conflict"
    assert repository.read_active_notes()[3].content == "Human changed it"


def test_scores_nine_and_ten_only_create_immutable_governance_outbox(repository) -> None:
    field = repository.set_active_note(
        "self_reflection_reference", content="Prompt concern", expected_revision=0, modified_by="test"
    ).to_dict()
    modified = datetime.fromisoformat(str(field["modified_at"]))
    cutoff = modified + timedelta(days=8)
    prepared = _prepare(repository, run="run-governance", checked_at=cutoff, evidence=_evidence(field, cutoff))
    document = _document()
    receipt = repository.commit_reflection(
        _result(prepared, score=9, document=document),
        result_artifact_ref="xingshi-formal-transfer:reflection_result:" + "3" * 64,
        result_artifact_sha256="3" * 64,
    )
    assert receipt["state"] == "governance_outbox_pending"
    assert repository.read_active_notes()[3].content == "Prompt concern"
    replay = repository.replay_reflection(str(prepared["execution_id"]))
    assert replay["governance"]["document_sha256"] == document["document_sha256"]
    with pytest.raises(ValidationError, match="reflection prompt hash is invalid"):
        ImmutablePromptChangeDocumentV1.model_validate(
            {**document, "document_sha256": "not-a-digest"}
        )
    with pytest.raises(ValidationError):
        ImmutablePromptChangeDocumentV1.model_validate(
            {**document, "path": "/permission_group"}
        )


def _reconcile_request(receipt: dict[str, object], document: dict[str, object]) -> dict[str, object]:
    approval_sha = "f" * 64
    application = {
        "schema_version": 1,
        "governance_request_id": receipt["governance_request_id"],
        "document_sha256": document["document_sha256"],
        "approved": True,
        "applied": True,
        "approval_receipt_sha256": approval_sha,
    }
    return {
        "schema_version": 1,
        "governance_request_id": receipt["governance_request_id"],
        "document_sha256": document["document_sha256"],
        "approval_receipt_sha256": approval_sha,
        "application_receipt": application,
        "application_receipt_sha256": _sha(application),
    }


@pytest.mark.parametrize("stale", [False, True])
def test_reconcile_clears_only_exact_target_revision(tmp_path, stale: bool) -> None:
    repository = SQLiteNotebookV3Repository(tmp_path / f"reconcile-{stale}.sqlite3")
    repository.start()
    try:
        field = repository.set_active_note(
            "self_reflection_reference", content="Concern", expected_revision=0, modified_by="test"
        ).to_dict()
        modified = datetime.fromisoformat(str(field["modified_at"]))
        cutoff = modified + timedelta(days=8)
        prepared = _prepare(repository, run=f"run-reconcile-{stale}", checked_at=cutoff, evidence=_evidence(field, cutoff))
        document = _document()
        pending = repository.commit_reflection(
            _result(prepared, score=10, document=document),
            result_artifact_ref="xingshi-formal-transfer:reflection_result:" + "5" * 64,
            result_artifact_sha256="5" * 64,
        )
        if stale:
            repository.set_active_note(
                "self_reflection_reference", content="New revision", expected_revision=1, modified_by="human"
            )
        applied = repository.reconcile_reflection_governance(
            _reconcile_request(pending, document)
        )
        assert applied["state"] == (
            "applied_stale_note_not_cleared" if stale else "applied"
        )
        assert repository.read_active_notes()[3].content == ("New revision" if stale else "")
    finally:
        repository.stop()


def test_reflection_tables_round_trip_incremental_backup_restore(tmp_path) -> None:
    source = SQLiteNotebookV3Repository(tmp_path / "source.sqlite3")
    source.start()
    field = source.set_active_note(
        "self_reflection_reference", content="Backup review", expected_revision=0, modified_by="test"
    ).to_dict()
    modified = datetime.fromisoformat(str(field["modified_at"]))
    cutoff = modified + timedelta(days=8)
    prepared = _prepare(source, run="run-backup", checked_at=cutoff, evidence=_evidence(field, cutoff))
    source.commit_reflection(
        _result(prepared, score=6),
        result_artifact_ref="xingshi-formal-transfer:reflection_result:" + "6" * 64,
        result_artifact_sha256="6" * 64,
    )
    backup_dir = tmp_path / "backup"
    backup = NotebookIncrementalBackupService(source, backup_dir, target_id="monthly").run()
    source.stop()
    target = SQLiteNotebookV3Repository(tmp_path / "target.sqlite3")
    restored = NotebookIncrementalRestoreService(backup_dir).restore(
        target, mode="empty", expected_chain_sha256=backup["chain_sha256"], expected_target_id="monthly"
    )
    assert restored["entry_count"] > 0
    target.start()
    try:
        replay = target.replay_reflection(str(prepared["execution_id"]))
        assert replay["result_receipt"]["decision"] == "refine_and_test"
    finally:
        target.stop()


def test_prepared_reflection_does_not_depend_on_expired_active_note_history(
    repository,
) -> None:
    field = repository.set_active_note(
        "self_reflection_reference",
        content="Retain frozen evidence in the execution row.",
        expected_revision=0,
        modified_by="test",
    ).to_dict()
    checked_at = datetime.fromisoformat(str(field["modified_at"])) + timedelta(days=8)
    prepared = _prepare(
        repository,
        run="history-prune",
        checked_at=checked_at,
        evidence=_evidence(field, checked_at),
    )

    cleanup = repository.cleanup_active_note_revisions(
        now=checked_at + timedelta(seconds=1),
    )
    assert cleanup["deleted_count"] == 1
    assert repository.read_active_note_revisions("self_reflection_reference") == ()

    result = _result(prepared, score=6)
    receipt = repository.commit_reflection(
        result,
        result_artifact_ref="test:history-prune",
        result_artifact_sha256=_sha(result),
    )
    assert receipt["state"] == "committed"
    assert repository.replay_reflection(str(prepared["execution_id"]))[
        "result_receipt"
    ]["decision"] == "refine_and_test"


def _sidecar_request(
    runtime,
    operation: str,
    payload: dict[str, object],
    *,
    request_id: str | None = None,
) -> CaptureResponder:
    responder = CaptureResponder()
    runtime.handle(
        SidecarRequest(
            request_id=request_id
            or "reflection-" + hashlib.sha256(operation.encode()).hexdigest()[:12],
            operation=operation,
            trace={"trace_id": "0" * 32, "span_id": "1" * 16},
            payload=payload,
            max_output_bytes=1_048_576,
        ),
        responder,  # type: ignore[arg-type]
        threading.Event(),
    )
    return responder


def test_task_bound_reflection_submit_draft_is_bound_and_idempotent(tmp_path, monkeypatch) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources"))
    )
    runtime = SidecarApplicationRuntime(roots)
    runtime.start()
    try:
        repository = runtime.application.xingshi_graph.notebook_v3_repository
        artifacts = runtime.xingshi_formal_artifacts
        assert artifacts is not None
        field = repository.set_active_note(
            "self_reflection_reference",
            content="A mature task-bound observation.",
            expected_revision=0,
            modified_by="test",
        ).to_dict()
        checked_at = datetime.fromisoformat(str(field["modified_at"])) + timedelta(
            days=8
        )
        preview_request = {
            "schema_version": 1,
            "formal_run_id": "formal-run-task-reflection",
            "formal_step_id": "03-daily-cognition-and-temporary-knowledge",
            "daily_source_manifest_sha256": "b" * 64,
            "checked_at": checked_at.isoformat(),
            "daily_cutoff": checked_at.isoformat(),
        }
        preview_response = _sidecar_request(
            runtime,
            XINGSHI_FORMAL_REFLECTION_TASK_PREVIEW_OPERATION,
            preview_request,
        )
        assert preview_response.failure is None
        preview = preview_response.result
        assert preview is not None
        assert preview["mature_strictly_over_7d"] is True
        evidence = _evidence(preview["target"], checked_at)
        evidence_artifact = artifacts.save_transfer_json(
            "reflection_evidence_bundle", evidence
        )
        target_request = {
            **preview_request,
            "daily_commit_receipt_sha256": "a" * 64,
        }
        target_response = _sidecar_request(
            runtime,
            XINGSHI_FORMAL_REFLECTION_TARGET_OPERATION,
            target_request,
        )
        assert target_response.failure is None
        prepare_response = _sidecar_request(
            runtime,
            XINGSHI_FORMAL_REFLECTION_PREPARE_OPERATION,
            {
                **target_request,
                "target_receipt": target_response.result,
                "evidence_artifact": evidence_artifact.model_dump(mode="json"),
            },
        )
        assert prepare_response.failure is None
        prepare = prepare_response.result
        assert prepare is not None
        assert prepare["eligibility"] == "due"
        reflection_context = {
            "schema_version": 1,
            "eligibility": "due",
            "preview": preview,
            "evidence_available": True,
            "evidence_coverage_sha256": evidence["coverage_sha256"],
        }
        view_body = {
            "version": "xingshi.reading.v1",
            "source_kind": "prepared_formal_memory",
            "selected_evidence_batches": [],
            "allowed_source_refs": [],
            "available_evidence_refs": [],
            "reflection_task_context": reflection_context,
            "reflection_evidence_bundle": evidence,
        }
        reading_view = {**view_body, "view_sha256": _sha(view_body)}
        artifacts.save_reading_view(reading_view)
        provider = XingshiFormalTaskCapabilityProvider(lambda: artifacts)
        tools = {item.definition.llm_name: item.handler for item in provider.load()}

        def finish_task(
            beichen_run_id: str,
            *,
            task_kind: str = "daily_cognition_and_temporary_knowledge",
            source_manifest_sha256: str = "b" * 64,
        ) -> dict[str, object]:
            metadata = {
                "tool_policy": "formal_long_task",
                "formal_job_id": "job-task-reflection",
                "formal_run_id": preview_request["formal_run_id"],
                "formal_step_id": preview_request["formal_step_id"],
                "formal_step_kind": task_kind,
                "formal_task_kind": task_kind,
                "formal_period_key": "2026-09-03",
                "formal_attempt": 1,
                "formal_input_sha256": "1" * 64,
                "formal_reading_view_sha256": reading_view["view_sha256"],
                "formal_source_manifest_sha256": source_manifest_sha256,
            }
            tool_context = SimpleNamespace(
                run_id=beichen_run_id,
                root_event=SimpleNamespace(
                    source=SimpleNamespace(
                        adapter="xingshi_formal",
                        metadata=metadata,
                    )
                ),
            )
            tools["xingshi_formal_reflection"].execute(
                {
                    "action": "submit",
                    "disposition": "no_change",
                    "score": 6,
                    "rationale": "The evidence supports retaining the current reference.",
                },
                tool_context,
            )
            tools["xingshi_formal_finish"].execute({}, tool_context)
            state = artifacts.load_formal_task_state(beichen_run_id)
            assert state is not None
            return state["finish"]["proposal"]["self_reflection"]

        draft = finish_task("beichen-run-task-reflection")
        submit_payload = {
            "schema_version": 1,
            "beichen_run_id": "beichen-run-task-reflection",
            "prepare_receipt": prepare,
            "draft": draft,
        }
        tampered_prepare = dict(prepare)
        tampered_prepare["daily_commit_receipt_sha256"] = "8" * 64
        tampered_prepare["receipt_sha256"] = _sha(
            {
                key: value
                for key, value in tampered_prepare.items()
                if key != "receipt_sha256"
            }
        )
        tampered = _sidecar_request(
            runtime,
            XINGSHI_FORMAL_REFLECTION_SUBMIT_DRAFT_OPERATION,
            {**submit_payload, "prepare_receipt": tampered_prepare},
            request_id="reflection-task-tampered-prepare",
        )
        assert tampered.failure == (
            "xingshi.formal.self_reflection_binding_mismatch",
            False,
        )
        assert repository.replay_reflection(str(prepare["execution_id"]))[
            "result_receipt"
        ] is None

        for beichen_run_id, task_kind, source_sha in (
            ("beichen-run-wrong-task", "daily_event", "b" * 64),
            (
                "beichen-run-wrong-source",
                "daily_cognition_and_temporary_knowledge",
                "9" * 64,
            ),
        ):
            invalid_draft = finish_task(
                beichen_run_id,
                task_kind=task_kind,
                source_manifest_sha256=source_sha,
            )
            rejected = _sidecar_request(
                runtime,
                XINGSHI_FORMAL_REFLECTION_SUBMIT_DRAFT_OPERATION,
                {
                    **submit_payload,
                    "beichen_run_id": beichen_run_id,
                    "draft": invalid_draft,
                },
                request_id=f"reflection-task-rejected-{beichen_run_id}",
            )
            assert rejected.failure == (
                "xingshi.formal.self_reflection_binding_mismatch",
                False,
            )

        monkeypatch.setattr(artifacts, "load_reading_view", lambda *_args: pytest.fail("reflection commit reloaded the complete frozen view"))
        first = _sidecar_request(
            runtime,
            XINGSHI_FORMAL_REFLECTION_SUBMIT_DRAFT_OPERATION,
            submit_payload,
            request_id="reflection-task-submit-first",
        )
        second = _sidecar_request(
            runtime,
            XINGSHI_FORMAL_REFLECTION_SUBMIT_DRAFT_OPERATION,
            submit_payload,
            request_id="reflection-task-submit-replay",
        )
        assert first.failure is None
        assert second.failure is None
        assert second.result == first.result
        assert first.result is not None
        assert first.result["score"] == 6
        assert first.result["decision"] == "refine_and_test"
        assert first.result["state"] == "committed"
        result_path = (
            artifacts.directory
            / "transfers"
            / "sealed"
            / "reflection_result"
            / f"{first.result['result_artifact_sha256']}.json"
        )
        saved_result = json.loads(result_path.read_text(encoding="utf-8"))
        assert saved_result["execution_id"] == prepare["execution_id"]
        assert saved_result["prepare_receipt_sha256"] == prepare["receipt_sha256"]
        assert repository.replay_reflection(str(prepare["execution_id"]))[
            "result_receipt"
        ] == first.result

        later_preview = _sidecar_request(
            runtime,
            XINGSHI_FORMAL_REFLECTION_TASK_PREVIEW_OPERATION,
            {
                **preview_request,
                "formal_run_id": "formal-run-later-reflection",
            },
            request_id="reflection-task-later-preview",
        )
        assert later_preview.failure is None
        assert later_preview.result is not None
        assert later_preview.result["already_reviewed"] is True
    finally:
        runtime.stop()
