import pytest

from core.yichen_llm_workbench.v2 import budget as budget_module, provider_runtime_host, step_preparation_phase
from core.yichen_llm_workbench.v2.budget import STEP_GRANT_EVENT, ReservationKind
from core.yichen_llm_workbench.v2.contracts import BudgetVector
from core.yichen_llm_workbench.v2.planning import B05EventBodyDecodeContext, ProgressProposal
from core.yichen_llm_workbench.v2.steps import (
    STEP_PREPARED_EVENT, STEP_PROJECTION_INTENT_EVENT, STEP_PROJECTION_PREPARED_EVENT,
    B05StepBudgetRefused, StepPreparationPhaseAuthorityRef, _prepared_events, _unmaterialized_projection_items,
)
from tests.yichen_llm_workbench.v2.test_kernel import _graph
from tests.yichen_llm_workbench.v2.legacy_kernel_fixture import (
    _TerminalProvider, _capture_kernel, _active_internal_prompt,
    _decode_test_managed_state, _formal_test_managed_output, _multi_step_budget_policy,
)
from tests.yichen_llm_workbench.v2.test_planning import _origin, _request


class _PreparedEnough(RuntimeError):
    pass


@pytest.mark.parametrize("failure", (None, "lost_return", "publish", "candidate", "refused", "cancel", "lease_suffix"))
def test_preparation_atomic_publication_and_cold_phase_reference(tmp_path, monkeypatch, failure):
    _run_preparation(tmp_path, monkeypatch, failure=failure, count=1)


def test_preparation_materializes_two_steps_on_the_same_plan(tmp_path, monkeypatch):
    _run_preparation(tmp_path, monkeypatch, failure=None, count=2)


def _run_preparation(tmp_path, monkeypatch, *, failure, count):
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
            summary="Continue the same plan.", evidence_refs=(), unresolved_item_refs=(),
            requested_tranche=BudgetVector(), next_actions=("Continue the next turn.",),
            stop_conditions=("Stop after the final result.",),
        )

        def output(request):
            _decode_test_managed_state(request)
            prompt = _active_internal_prompt(kernel, graph.execution_id)
            return _formal_test_managed_output(proposal_kind="progress", proposal=progress,
                                                progress=progress, prompt=prompt)

        outputs.extend([output] * count)
        if failure == "refused":
            monkeypatch.setattr(budget_module, "_step_input_capacity", lambda **_kwargs: 0)
        if failure == "lease_suffix":
            original_init = step_preparation_phase.StepPreparationCandidate.__init__

            def init(candidate, controller, **kwargs):
                intent = kwargs["intent"]
                view = controller._reader.read_lifecycle_view(intent.execution_id)
                controller._writer.renew(
                    intent.execution_id, expected_ledger_sequence=view.head_sequence,
                    generation=view.generation, lease_id=intent.lease_id,
                    lease_owner_ref=kwargs["lease_owner_ref"], command_id="preparation-lease-suffix",
                )
                original_init(candidate, controller, **kwargs)
                assert candidate.view.head_sequence > intent.source_b04_head_sequence

            monkeypatch.setattr(step_preparation_phase.StepPreparationCandidate, "__init__", init)
        original_publish = step_preparation_phase.StepPreparationCandidate.publish

        def publish(candidate):
            durable = candidate.controller._codec.read_fold(candidate.controller._reader,
                                                             candidate.view.execution_id)
            assert len(_prepared_events(durable)) == len(seen)
            assert not _unmaterialized_projection_items(durable)
            assert candidate.governor._reader.read_lifecycle_view(candidate.view.execution_id) == candidate.view
            assert isinstance(candidate.authority, StepPreparationPhaseAuthorityRef)
            assert candidate.authority.predecessor_b04_sequence == candidate.view.head_sequence
            assert candidate.authority.predecessor_b04_transaction_sha256 == candidate.view.head_transaction_sha256
            if failure == "candidate":
                seen.append(candidate)
                raise RuntimeError("injected preparation candidate failure")
            if failure == "cancel":
                candidate.controller._reader.request_cancel(
                    candidate.view.execution_id, command_id="cancel-before-preparation-publish",
                    reason="Cancel while the preparation candidate is uncommitted.",
                    requested_by="test:preparation", occurred_at_unix_ms=max(
                        candidate.occurred_at_unix_ms, candidate.view.task_execution.updated_at_unix_ms,
                    ),
                )
            result = original_publish(candidate)
            seen.append(candidate)
            if len(seen) == count:
                raise _PreparedEnough("prepared without provider dispatch")
            return result

        monkeypatch.setattr(step_preparation_phase.StepPreparationCandidate, "publish", publish)
        store = kernel.task_store
        original_commit = store.commit

        def commit(execution_id, events, **kwargs):
            phase = any(event.event_type == "lifecycle.command_committed"
                        and event.payload.get("operation") == step_preparation_phase.PREPARATION_OPERATION
                        for event in events)
            if phase and failure == "publish":
                raise RuntimeError("injected preparation publication failure")
            result = original_commit(execution_id, events, **kwargs)
            if phase and failure == "lost_return":
                raise RuntimeError("injected preparation lost return")
            return result

        monkeypatch.setattr(store, "commit", commit)
        application.startup()
        admitted = kernel.composition.admission.submit(_request(key="new-preparation-phase"), origin=_origin())
        assert admitted.execution_id is not None
        graph.execution_id = admitted.execution_id
        caught = None
        for _ in range(18):
            try:
                driver.drive(graph.execution_id, max_driver_cycles=1)
            except RuntimeError as error:
                caught = error
                break
        assert caught is not None
        transactions = store.read_transactions(graph.execution_id)
        phase_transactions = tuple(transaction for transaction in transactions if any(
            event.event_type == "lifecycle.command_committed"
            and event.payload.get("operation") == step_preparation_phase.PREPARATION_OPERATION
            for event in transaction.events
        ))
        assert step_preparation_phase._active_preparation.get() is None
        if failure in ("candidate", "publish", "cancel"):
            if failure != "cancel":
                assert str(caught) == "injected preparation " + ("candidate failure" if failure == "candidate" else "publication failure")
            else:
                assert "preparation" in str(caught)
            assert phase_transactions == ()
        else:
            assert isinstance(caught, _PreparedEnough)
            assert len(phase_transactions) == count
            for transaction in phase_transactions:
                types = [event.event_type for event in transaction.events]
                for event_type in (STEP_PROJECTION_INTENT_EVENT, STEP_PROJECTION_PREPARED_EVENT, STEP_GRANT_EVENT):
                    assert types.count(event_type) == 1
                assert types.count(STEP_PREPARED_EVENT) == (0 if failure == "refused" else 1)
            for candidate in seen:
                assert not candidate.active and candidate.cursor is None
            # A fresh codec must resolve schema 2 from earlier facts in the same
            # real transaction, not a fabricated intermediate transaction hash.
            controller = seen[-1].controller
            stream = controller._reader.read_domain_events(graph.execution_id, event_types=controller._codec.event_types)
            cold_stream = type(stream).model_validate_json(stream.model_dump_json())
            cold = controller._codec.fold(cold_stream, artifact_store=store)
            prepared = _prepared_events(cold)
            assert prepared == tuple(candidate.prepared for candidate in seen if candidate.prepared is not None)
            if failure == "refused":
                assert len(_unmaterialized_projection_items(cold)) == 1
                assert seen[0].grant.reservation_id is None
                assert not seen[0].grant.allows_step_execution
                candidate = seen[0]
                head = controller._reader.read_lifecycle_view(graph.execution_id).head_sequence
                with pytest.raises(B05StepBudgetRefused, match="durable preparation decision"):
                    controller.prepare_step(
                        graph.execution_id, plan_item_ref=candidate.intent.active_plan_item_id,
                        lease_fence=candidate.lease_fence, lease_owner_ref=candidate.lease_owner_ref,
                        command_id=candidate.command_id, occurred_at_unix_ms=candidate.occurred_at_unix_ms,
                        tool_disclosure_intent=candidate.intent.tool_disclosure_intent,
                        child_allocation_guidance=candidate.intent.child_allocation_guidance,
                    )
                assert controller._reader.read_lifecycle_view(graph.execution_id).head_sequence == head
            else:
                assert not _unmaterialized_projection_items(cold)
                assert len({item.step.plan_revision_id for item in prepared}) == 1
                prepared_item = next(item for item in reversed(cold.decoded_events)
                                     if item.record.event_type == STEP_PREPARED_EVENT)
                projection_item = next(item for item in reversed(cold.decoded_events)
                                       if item.record.event_type == STEP_PROJECTION_PREPARED_EVENT)
                for changes in (
                    {"transaction_sequence": prepared_item.record.transaction_sequence + 1},
                    {"event_index": prepared_item.record.event_index},
                    {"transaction_sha256": "f" * 64},
                ):
                    invalid = projection_item.model_copy(update={
                        "record": projection_item.record.model_copy(update=changes),
                    })
                    context = B05EventBodyDecodeContext(
                        record=prepared_item.record, prior_event_sources=((invalid,),),
                    )
                    with pytest.raises(ValueError, match="preparation phase predecessor"):
                        context.preparation_phase_predecessors()
        budget = kernel.composition.budget_governor.read_state(graph.execution_id)
        step_reservations = [item for item in budget.reservations if item.reservation.kind is ReservationKind.STEP]
        assert len(step_reservations) == (0 if failure == "refused" else len(phase_transactions))
    finally:
        graph.close()
