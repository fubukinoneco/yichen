from __future__ import annotations

from datetime import datetime, timezone
from pathlib import Path

import pytest

from core.yichen_llm_workbench.v2.standard_task_port import _final_public_task_ref
from core.yichen_llm_workbench.v2.store import (
    FinalLedgerConflictError,
    FinalLedgerCorruptionError,
    FinalLedgerStore,
    StoreUnavailableError,
)
from core.yichen_llm_workbench.v2.terminal_reports import (
    TerminalReportAckDisposition,
    derive_terminal_report,
    terminal_report_recipient_scope_sha256,
)
from tests.yichen_llm_workbench.v2.test_final_records import (
    _complete_non_name_targets,
    _prepared_task,
)


def _acknowledge(
    store: FinalLedgerStore,
    record,
    *,
    caller_idempotency_key: str = "terminal-report-ack-1",
    disposition: TerminalReportAckDisposition = TerminalReportAckDisposition.ACCEPTED,
    reason: str | None = None,
):
    report = derive_terminal_report(record)
    return store.terminal_reports.acknowledge(
        record,
        report.report_sha256,
        terminal_report_recipient_scope_sha256(record),
        disposition,
        reason,
        caller_idempotency_key,
        record.finalized_at_unix_ms + 1,
    )


def test_terminal_report_is_deterministic_final_ledger_projection(
    tmp_path: Path,
) -> None:
    _allocator, _reservation, _task_store, record = _prepared_task(
        tmp_path,
        with_artifact=True,
    )

    first = derive_terminal_report(record)
    second = derive_terminal_report(record)

    assert first == second
    assert first.execution_ref == _final_public_task_ref(record)
    assert first.external_task_ref == record.external_task_ref
    assert first.task_port_ref == record.task_port_ref
    assert first.result_summary == record.terminal_reason
    assert first.terminal_disposition is record.terminal_disposition
    assert first.artifact_count == 1
    assert first.artifacts_truncated is False
    assert record.artifacts[0].artifact_ref not in first.model_dump_json()
    assert first.report_ref.startswith("terminal-report:")


@pytest.mark.parametrize("control", ("\x00", "\x1b", "\x7f", "\x85"))
def test_delivery_text_still_rejects_nonformatting_controls(tmp_path: Path, control: str) -> None:
    from pydantic import ValidationError

    _, _, _, record = _prepared_task(tmp_path)
    with pytest.raises(ValidationError, match="control character"):
        record.model_copy(update={"terminal_reason": f"answer{control}body"})
    report = derive_terminal_report(record)
    with pytest.raises(ValidationError, match="control character"):
        report.model_copy(update={"result_summary": f"answer{control}body"})
    with pytest.raises(ValidationError, match="control character"):
        record.model_copy(update={"goal_summary": "identity-like summary\nnot delivery"})


def test_absent_receipt_is_pending_terminal_report_delivery(tmp_path: Path) -> None:
    _allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    store = FinalLedgerStore(tmp_path)
    store.commit_final_record(record, task_store=task_store)

    assert store.terminal_reports.receipt_for(record) is None
    assert store.terminal_reports.is_settled(record) is False


def test_ack_retry_after_atomic_replace_response_loss_is_idempotent(
    tmp_path: Path,
) -> None:
    class Fault:
        triggered = False

        def __call__(self, stage: str, _path: Path) -> None:
            if stage == "terminal_report_receipt.after_replace" and not self.triggered:
                self.triggered = True
                raise OSError("injected receipt response loss")

    _allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    crashing = FinalLedgerStore(tmp_path, fault_injector=Fault())
    crashing.commit_final_record(record, task_store=task_store)

    with pytest.raises(StoreUnavailableError):
        _acknowledge(crashing, record)

    recovered = FinalLedgerStore(tmp_path)
    receipt = _acknowledge(recovered, record)
    assert receipt.disposition is TerminalReportAckDisposition.ACCEPTED
    assert recovered.terminal_reports.receipt_for(record) == receipt


def test_terminal_report_ack_conflicts_fail_closed(tmp_path: Path) -> None:
    _allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    store = FinalLedgerStore(tmp_path)
    store.commit_final_record(record, task_store=task_store)
    _acknowledge(store, record)

    with pytest.raises(FinalLedgerConflictError):
        _acknowledge(store, record, caller_idempotency_key="terminal-report-ack-2")
    with pytest.raises(FinalLedgerConflictError):
        _acknowledge(
            store,
            record,
            disposition=TerminalReportAckDisposition.DROPPED,
            reason="caller rejected the terminal report",
        )


def test_corrupt_visible_receipt_fails_and_orphan_waits_for_maintenance(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    corrupt_root = tmp_path / "corrupt"
    _allocator, _reservation, task_store, record = _prepared_task(corrupt_root)
    corrupt_store = FinalLedgerStore(corrupt_root)
    corrupt_store.commit_final_record(record, task_store=task_store)
    corrupt_path = (
        corrupt_store.receipt_root
        / corrupt_store.execution_hash(record.task_execution_id)
        / "terminal_report"
        / "receipt.json"
    )
    corrupt_path.parent.mkdir(parents=True)
    corrupt_path.write_text("{not-json", encoding="utf-8")
    with pytest.raises(FinalLedgerCorruptionError):
        corrupt_store.recover_finalizations(task_store=task_store)

    orphan_root = tmp_path / "orphan"
    _allocator, _reservation, task_store, record = _prepared_task(orphan_root)
    orphan_store = FinalLedgerStore(orphan_root)
    orphan_store.commit_final_record(record, task_store=task_store)
    receipt = _acknowledge(orphan_store, record)
    orphan_path = (
        orphan_store.receipt_root / ("f" * 64) / "terminal_report" / "receipt.json"
    )
    orphan_path.parent.mkdir(parents=True)
    orphan_path.write_bytes(receipt.model_dump_json().encode("utf-8"))
    original_iterdir = Path.iterdir

    def reject_receipt_root_probe(path: Path):
        if path == orphan_store.receipt_root:
            raise AssertionError("startup must not scan retention orphans")
        return original_iterdir(path)

    monkeypatch.setattr(Path, "iterdir", reject_receipt_root_probe)
    orphan_store.terminal_reports.validate_records((record,))


def test_pending_blocks_weekly_prune_and_settled_report_allows_delete(
    tmp_path: Path,
) -> None:
    finalized_at = int(
        datetime(2026, 8, 23, 12, tzinfo=timezone.utc).timestamp() * 1_000
    )
    allocator, _reservation, task_store, record = _prepared_task(
        tmp_path,
        finalized_at_unix_ms=finalized_at,
    )
    store = FinalLedgerStore(tmp_path)
    store.commit_final_record(record, task_store=task_store)
    _complete_non_name_targets(store, record, committed_at_unix_ms=finalized_at)
    assert store.continue_live_cleanup(
        final_record_id=record.final_record_id,
        task_store=task_store,
    )
    store.complete_main_name_lease(
        final_record_id=record.final_record_id,
        identity_allocator=allocator,
    )
    sunday = datetime(2026, 8, 30, 12, tzinfo=timezone.utc)

    assert store.prune_previous_weeks(now_local=sunday, task_store=task_store) == ()
    assert store.load_record(record.task_execution_id) == record

    _acknowledge(store, record)
    after_boundary = datetime(2026, 8, 30, 12, 0, 0, 1000, tzinfo=timezone.utc)
    assert store.prune_previous_weeks(
        now_local=after_boundary,
        task_store=task_store,
    ) == (record.final_record_id,)
    assert store.load_record(record.task_execution_id) is None
