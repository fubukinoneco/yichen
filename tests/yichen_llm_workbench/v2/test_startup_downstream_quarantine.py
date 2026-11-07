from __future__ import annotations

from pathlib import Path

import pytest

from core.yichen_llm_workbench.v2 import admission as admission_module
from core.yichen_llm_workbench.v2.contracts import TaskLifecycleState, canonical_sha256
from core.yichen_llm_workbench.v2.leases import MainSessionLeaseManager
from tests.yichen_llm_workbench.v2.test_admission import (
    _complete_store_startup_handoff, _controller, _request,
    _startup_coordinator_for_store, _startup_downstream,
)
from tests.yichen_llm_workbench.v2.test_scheduler import _origin


@pytest.mark.parametrize("failure", (None, "existing_cancel", "inventory", "storage", "uncancelled", "foreign"))
def test_official_restart_quarantines_only_trusted_retired_obligations(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, failure: str | None,
) -> None:
    admission, store, _allocator, scheduler = _controller(tmp_path)
    old = admission.submit(_request(key="quarantined-old"), origin=_origin("owner"))
    assert old.execution_id is not None
    if failure == "existing_cancel":
        _complete_store_startup_handoff(store)
        scheduler.lifecycle.request_cancel(
            old.execution_id, command_id="existing-cancel", reason="Original cancellation.",
            requested_by="original-owner", occurred_at_unix_ms=1_777_000_000_000,
        )
    coordinator = _startup_coordinator_for_store(store)
    observed_runners = []

    def unresolved(adapter, execution_ids):
        if failure == "storage":
            raise OSError("unreadable prior responsibility")
        assert execution_ids == (old.execution_id,)
        head = store.load_head(old.execution_id).transaction_sha256
        return (admission_module._B04DownstreamObligation(
            data_root=adapter._root,
            task_execution_id="foreign-task" if failure == "foreign" else old.execution_id,
            obligation_ref="provider:unresolved-prior-attempt",
            source_head_transaction_sha256="0" * 64 if failure == "inventory" else head,
            authority_sha256=canonical_sha256([old.execution_id, "unknown-usage"]),
        ),)

    monkeypatch.setattr(admission_module._B04ProviderAttemptRecoveryAdapter, "read", unresolved)
    for adapter_type in (
        admission_module._B04OpenEffectRecoveryAdapter,
        admission_module._B04ProviderAttemptRecoveryAdapter,
        admission_module._B04B09AttemptRecoveryAdapter,
        admission_module._B04B08RecoveryAdapter,
    ):
        def recover(adapter, _execution_ids):
            observed_runners.append(adapter.phase)
            raise RuntimeError("old business runner must not gate a one-shot restart")

        monkeypatch.setattr(adapter_type, "recover", recover)
    if failure == "uncancelled":
        monkeypatch.setattr(
            coordinator.lease_manager.lifecycle, "_abort_previous_task_for_startup",
            lambda execution_id, **_kwargs: coordinator.lease_manager.lifecycle.read_lifecycle_view(execution_id),
        )
    with coordinator.startup_authority() as authority:
        result = coordinator.recover(
            startup_authority=authority,
            downstream_port=_startup_downstream(coordinator, authority),
            _close_previous_tasks=True,
        )
    assert observed_runners == []
    if failure not in {None, "existing_cancel"}:
        assert result.startup_state == "blocked"
        assert result.startup_blockers
        return

    assert result.startup_state == "handoff_complete", result.startup_blockers
    [obligation] = result.quarantined_obligations
    assert obligation.phase == "provider_attempts"
    assert obligation.task_execution_id == old.execution_id
    assert obligation.obligation_ref == "provider:unresolved-prior-attempt"
    view = scheduler.lifecycle.read_lifecycle_view(old.execution_id)
    assert obligation.source_head_transaction_sha256 == view.head_transaction_sha256
    assert view.task_execution.lifecycle_state is TaskLifecycleState.CANCELLING
    assert view.cancel_requested_by == ("original-owner" if failure == "existing_cancel" else "workbench:v2:startup:restart_aborted")
    if failure == "existing_cancel":
        assert view.cancel_reason == "Original cancellation."
    snapshot = scheduler.snapshot()
    assert not snapshot.queued_execution_ids and not snapshot.active_execution_ids
    assert not snapshot.closing_execution_ids
    new = admission.submit(_request(key="after-quarantine"), origin=_origin("owner"))
    assert new.execution_id is not None
    lease = scheduler.dispatch_next(
        MainSessionLeaseManager(store, wall_clock=lambda: 1_777_000_000_000),
        lease_owner_ref="new-worker",
    )
    assert lease is not None and lease.task_execution_id == new.execution_id
    assert store.has_live_task(old.execution_id)
