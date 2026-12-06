from concurrent.futures import ThreadPoolExecutor
from contextvars import copy_context

import pytest

from core.yichen_llm_workbench.v2 import provider_runtime_host, step_result_phase
from core.yichen_llm_workbench.v2.budget import (
    PROGRESS_OBSERVATION_EVENT, SETTLEMENT_RECORDED_EVENT, CONTINUATION_DECISION_EVENT,
    ReservationKind, ReservationTerminalState, SettlementDisposition, _read_budget_projection,
)
from core.yichen_llm_workbench.v2.contracts import BudgetVector, TaskLifecycleState
from core.yichen_llm_workbench.v2.generated_digests import create_with_digests
from core.yichen_llm_workbench.v2.lifecycle import LifecycleAuthorizationError
from core.yichen_llm_workbench.v2.measurements import BudgetMeasurement, MeasurementState, UsageMeasurementBinding
from core.yichen_llm_workbench.v2.planning import ProgressProposal
from core.yichen_llm_workbench.v2.steps import STEP_CLOSED_EVENT
from tests.yichen_llm_workbench.v2.test_kernel import _graph
from tests.yichen_llm_workbench.v2.legacy_kernel_fixture import (
    _TerminalProvider, _capture_kernel, _active_internal_prompt,
    _decode_test_managed_state, _formal_test_managed_output,
    _multi_step_budget_policy,
)
from tests.yichen_llm_workbench.v2.test_planning import _origin, _request


@pytest.mark.parametrize("failure", (None, "close", "lost_return", "publish", "legacy", "cancel", "renew", "expired", "partial", "denied"))
def test_result_phase_commits_once_or_only_verified_accounting(tmp_path, monkeypatch, failure):
    captured = _capture_kernel(monkeypatch)
    outputs = []
    provider = _TerminalProvider(outputs)
    monkeypatch.setattr(provider_runtime_host, "ProviderClient", lambda *_args, **_kwargs: provider)
    graph = _graph(tmp_path / "data", tmp_path / "config", require_dispatch=False,
                   complete_startup_handoff=False, budget_policy=_multi_step_budget_policy())
    application = graph.issue()
    seen = []
    try:
        [kernel] = captured
        driver = kernel._task_driver
        monkeypatch.setattr(type(driver), "start", lambda *_args, **_kwargs: None)
        progress = ProgressProposal(
            summary="Continue the autonomous work.", evidence_refs=(), unresolved_item_refs=(),
            requested_tranche=BudgetVector(), next_actions=("Continue the next turn.",),
            stop_conditions=("Stop after the final result.",),
        )

        def output(request):
            _decode_test_managed_state(request)
            prompt = _active_internal_prompt(kernel, graph.execution_id)
            return _formal_test_managed_output(proposal_kind="progress", proposal=progress,
                                                progress=progress, prompt=prompt)

        outputs.append(output)
        original_close = step_result_phase.StepResultCandidate.accept_close
        original_accounting = step_result_phase.StepResultCandidate.confirm_accounting

        def observe_accounting(self, **kwargs):
            result = original_accounting(self, **kwargs)
            seen.append(self)
            with pytest.raises(LifecycleAuthorizationError, match="Task ownership"):
                step_result_phase.active_result_candidate(self.governor, "another-task")
            copied = copy_context()
            with ThreadPoolExecutor(max_workers=1) as pool:
                future = pool.submit(copied.run, step_result_phase.active_result_candidate,
                                     self.governor, self.view.execution_id)
                with pytest.raises(LifecycleAuthorizationError, match="ownership expired or changed"):
                    future.result()
            return result

        monkeypatch.setattr(step_result_phase.StepResultCandidate, "confirm_accounting", observe_accounting)

        def observe_close(self, *args, **kwargs):
            durable = _read_budget_projection(
                self.governor._reader, self.governor._codec, self.governor._projector,
                self.governor._reader.read_domain_events(self.view.execution_id, event_types=None),
            )[1]
            reservation_id = self.prepared.budget_grant.reservation_id
            assert durable.reservation(reservation_id).settlement is None
            assert self.governor.read_state(self.view.execution_id).reservation(reservation_id).settlement is not None
            result = original_close(self, *args, **kwargs)
            if failure in {"close", "legacy"}:
                raise RuntimeError("injected local close failure")
            if failure == "cancel":
                self.governor._reader.request_cancel(
                    self.view.execution_id, command_id="result-racing-cancel", reason="Stop result closure.",
                    requested_by="test", occurred_at_unix_ms=self.occurred_at_unix_ms,
                )
            elif failure == "renew":
                self.writer.renew(
                    self.view.execution_id, expected_ledger_sequence=self.view.head_sequence,
                    generation=self.view.generation, lease_id=self.lease_fence.lease_id,
                    lease_owner_ref=self.lease_owner_ref, command_id="result-racing-renew",
                    observed_wall_clock_unix_ms=self.occurred_at_unix_ms,
                )
            elif failure == "expired":
                expired_at = self.lease_fence.lease_deadline_unix_ms + 1
                monkeypatch.setattr(self.writer, "_wall_clock", lambda: expired_at)
            return result

        monkeypatch.setattr(step_result_phase.StepResultCandidate, "accept_close", observe_close)
        store = kernel.task_store
        original_commit = store.commit

        def commit(execution_id, events, **kwargs):
            result_phase = any(event.event_type == "lifecycle.command_committed"
                               and event.payload.get("operation") == "step.result.accept"
                               for event in events)
            if result_phase and failure == "publish":
                raise RuntimeError("injected publication failure")
            result = original_commit(execution_id, events, **kwargs)
            if result_phase and failure == "lost_return":
                raise RuntimeError("injected lost return")
            return result

        monkeypatch.setattr(store, "commit", commit)
        application.startup()
        if failure in {"partial", "denied"}:
            executor_type = type(kernel._provider_binding.require_executor())
            original_measurement = executor_type._measurement_evidence

            def measured(self, **kwargs):
                usage, binding, disposition, responsibility = original_measurement(self, **kwargs)
                usage = usage.model_copy(update={"wall_time_ms": (
                    BudgetMeasurement.unknown() if failure == "partial" else BudgetMeasurement.known(10**12)
                )})
                if failure == "partial":
                    responsibility = kwargs["state"].terminal.receipt_ref
                values = binding.model_dump(mode="python", exclude={"binding_sha256"})
                values.update(cumulative_usage=usage, responsibility_receipt_ref=responsibility)
                binding = create_with_digests(UsageMeasurementBinding, digest_fields=("binding_sha256",), **values)
                return usage, binding, disposition, responsibility

            monkeypatch.setattr(executor_type, "_measurement_evidence", measured)
        admitted = kernel.composition.admission.submit(_request(key="new-result-phase"), origin=_origin())
        assert admitted.execution_id is not None
        graph.execution_id = admitted.execution_id
        caught = None
        for _ in range(12):
            try:
                driver.drive(graph.execution_id, max_driver_cycles=1)
            except RuntimeError as error:
                caught = error
                break
            if seen:
                break
        assert seen, "the production Step result phase was never reached"
        assert step_result_phase._active_result.get() is None
        assert not seen[0].active and seen[0].cursor is None
        with pytest.raises(LifecycleAuthorizationError, match="ownership expired or changed"):
            seen[0].assert_owner()
        transactions = store.read_transactions(graph.execution_id)
        result_transactions = tuple(transaction for transaction in transactions if any(
            event.event_type == "lifecycle.command_committed"
            and str(event.payload.get("operation", "")).startswith("step.result.")
            for event in transaction.events
        ))
        if failure in {"publish", "cancel", "renew", "expired"}:
            assert caught is not None
            if failure == "publish":
                assert str(caught) == "injected publication failure"
            assert result_transactions == ()
            assert not any(event.event_type == STEP_CLOSED_EVENT for transaction in transactions for event in transaction.events)
            if failure == "cancel":
                assert kernel.composition.lifecycle.read_lifecycle_view(graph.execution_id).task_execution.lifecycle_state is TaskLifecycleState.CANCELLING
        else:
            assert len(result_transactions) == 1
            types = {event.event_type for event in result_transactions[0].events}
            assert {PROGRESS_OBSERVATION_EVENT, SETTLEMENT_RECORDED_EVENT} <= types
            if failure in {"close", "legacy", "partial"}:
                assert caught is not None
                if failure != "partial":
                    assert str(caught) == "injected local close failure"
                assert STEP_CLOSED_EVENT not in types and CONTINUATION_DECISION_EVENT not in types
            else:
                assert caught is None
                assert {STEP_CLOSED_EVENT, CONTINUATION_DECISION_EVENT} <= types
            state = kernel.composition.budget_governor.read_state(graph.execution_id)
            step_reservations = [item for item in state.reservations if item.reservation.kind is ReservationKind.STEP]
            assert len(step_reservations) == 1 and step_reservations[0].settlement is not None
            if failure == "partial":
                settled = step_reservations[0]
                assert settled.terminal_state is ReservationTerminalState.UNKNOWN_LIABILITY
                assert settled.settlement.disposition is SettlementDisposition.SUCCEEDED
                assert settled.unknown_dimensions == ("wall_time_ms",)
                assert settled.settlement.responsibility_receipt_ref
                assert settled.retained_liability.wall_time_ms > 0
                assert settled.settlement.cumulative_usage.active_time_ms.state is MeasurementState.KNOWN
            if failure == "denied":
                assert not kernel.composition.budget_governor._narrow_progress_decision(state.continuation_decisions[-1]).continuation_authorized
            if failure == "legacy":
                before_usage = state.total_known_consumed
                monkeypatch.setattr(step_result_phase.StepResultCandidate, "accept_close", original_close)
                for _ in range(4):
                    driver.drive(graph.execution_id, max_driver_cycles=1)
                    transactions = store.read_transactions(graph.execution_id)
                    if any(event.event_type == STEP_CLOSED_EVENT for tx in transactions for event in tx.events):
                        break
                assert provider.calls == 1
                assert sum(event.event_type == SETTLEMENT_RECORDED_EVENT for tx in transactions for event in tx.events) == 1
                assert sum(event.event_type == STEP_CLOSED_EVENT for tx in transactions for event in tx.events) == 1
                assert kernel.composition.budget_governor.read_state(graph.execution_id).total_known_consumed == before_usage
    finally:
        graph.close()
