from __future__ import annotations

import time
from pathlib import Path

import pytest

from core.yichen_llm_workbench.search import (
    _v2_web_search_service_owner_is_releasable,
)
from core.yichen_llm_workbench.web_open import (
    _v2_web_open_service_owner_is_releasable,
)
from core.yichen_llm_workbench.v2.kernel import KernelConflictError
from core.yichen_llm_workbench.v2.store.final_records import FinalLedgerRecord
from tests.yichen_llm_workbench.v2.test_kernel import _graph
from tests.yichen_llm_workbench.v2.legacy_kernel_fixture import (
    _capture_kernel,
)
from tests.yichen_llm_workbench.v2.test_planning import NOW


def _wait_for_terminal_cleanup(kernel: object, execution_id: str) -> FinalLedgerRecord:
    deadline = time.monotonic() + 30
    record = kernel.final_store.load_record(execution_id)
    while (
        (record is None or kernel.task_store.has_live_task(execution_id))
        and time.monotonic() < deadline
    ):
        failure = kernel._task_driver._failures.get(execution_id)
        if failure is not None:
            raise failure
        time.sleep(0.01)
        record = kernel.final_store.load_record(execution_id)
    assert type(record) is FinalLedgerRecord
    assert not kernel.task_store.has_live_task(execution_id)
    return record


def test_completed_published_web_task_can_retire_and_rebuild_same_roots(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    captured = _capture_kernel(monkeypatch)
    data_root = tmp_path / "data"
    config_root = tmp_path / "config"
    graph = _graph(
        data_root,
        config_root,
        require_dispatch=False,
        complete_startup_handoff=False,
    )
    application = graph.issue()
    [kernel] = captured
    application.compose_web_runtime(execution_id=graph.execution_id)
    kernel.composition.lifecycle.request_cancel(
        graph.execution_id,
        command_id="terminal-retire-web-cancel",
        reason="Complete the no-network terminal retirement scenario.",
        requested_by="caller:test",
        occurred_at_unix_ms=NOW,
    )
    assert application.startup().startup_state == "handoff_complete"
    _wait_for_terminal_cleanup(kernel, graph.execution_id)
    application.stop()
    application.retire()
    graph.kernel = None

    replacement = _graph(
        data_root,
        config_root,
        require_dispatch=False,
        complete_startup_handoff=False,
    )
    replacement_application = replacement.issue()
    replacement_application.stop()


def test_live_published_web_claim_rejects_retire_without_releasing_services(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    captured = _capture_kernel(monkeypatch)
    graph = _graph(
        tmp_path / "data",
        tmp_path / "config",
        require_dispatch=False,
        complete_startup_handoff=False,
    )
    application = graph.issue()
    [kernel] = captured
    application.compose_web_runtime(execution_id=graph.execution_id)
    runtime = kernel._web_runtimes[graph.execution_id]
    search_service, open_service = kernel._web_services[graph.execution_id]
    authority = runtime._authority
    application.stop()

    with pytest.raises(KernelConflictError, match="durable execution zero"):
        application.retire()

    assert kernel._phase == "stopped"
    assert kernel._web_runtimes[graph.execution_id] is runtime
    assert _v2_web_search_service_owner_is_releasable(
        search_service,
        authority,
    )
    assert _v2_web_open_service_owner_is_releasable(
        open_service,
        authority,
    )
