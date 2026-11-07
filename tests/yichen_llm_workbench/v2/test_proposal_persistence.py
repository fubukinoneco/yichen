import json

import pytest

from core.yichen_llm_workbench.v2 import main_agent, planning, proposal_persistence
from core.yichen_llm_workbench.v2.contracts import (
    BudgetVector, ContinuationProposal, StepOutcome, canonical_json_bytes, canonical_sha256,
)
from core.yichen_llm_workbench.v2.generated_digests import create_with_digests
from core.yichen_llm_workbench.v2.lifecycle import DomainEventRecord, DomainEventView
from tests.yichen_llm_workbench.v2.test_contracts import _main_owner
from tests.yichen_llm_workbench.v2.test_steps import _progress


def _bodies():
    proposal = _progress().model_copy(update={"summary": ("ordinary task result " * 100).strip()})
    decoded = create_with_digests(
        main_agent.DecodedProviderProposal, digest_fields=("decode_sha256",),
        step_id="step-1", provider_attempt_id="attempt-1", provider_receipt_ref="receipt-1",
        provider_result_sha256="a" * 64, frozen_step_sha256="b" * 64,
        prompt_sha256="c" * 64, proposal=proposal, progress=proposal,
        step_outcome=StepOutcome.COMPLETED, decoder_ref="decoder:test",
    )
    source = main_agent.ProviderProposalDecodedEventData(
        proposal_id=main_agent._stable_ref(
            "proposal", decoded.step_id, decoded.provider_attempt_id, decoded.decode_sha256,
        ),
        proposal_sha256=canonical_sha256(proposal), source_step_id=decoded.step_id,
        source_attempt_id=decoded.provider_attempt_id, decoded=decoded,
    )
    progress = planning.ProgressCommittedEventData(
        proposal=proposal, proposal_sha256=canonical_sha256(proposal),
        continuation=ContinuationProposal(
            schema_version="2.0", proposal_id="continuation-1", task_execution_id="task-1",
            proposed_by=_main_owner(), generation=1, plan_revision_id="plan-1",
            requested_tranche=BudgetVector(wall_time_ms=1), submitted_at_unix_ms=1,
        ),
        step_id="step-1", plan_item_id="item-1", controller_item_state="active",
        closure_verification_sha256="d" * 64, budget_decision_ref="decision-1",
        budget_decision_sha256="e" * 64, predecessor_plan_revision_id="plan-1",
        predecessor_plan_sha256="f" * 64, predecessor_plan_revision=1,
        new_plan_revision_id="plan-1",
    )
    return source, progress


def _record(codec, state, event_type, body, sequence):
    fact = codec.make_fact(
        event_type=event_type, body=body, command_id=f"command-{sequence}",
        command_payload_sha256="a" * 64,
        basis=planning.B05EventBasis(
            execution_id="task-1", previous_head_sequence=sequence - 1,
            previous_head_transaction_sha256="b" * 64, generation=1,
            main_agent_owner_sha256="c" * 64, session_id="session-1",
            lease_id="lease-1", lease_owner_ref="worker-1",
        ),
        previous_state=state,
    )
    return DomainEventRecord(
        transaction_sequence=sequence, transaction_sha256=f"{sequence:064x}",
        generation=1, event_index=0, event_id=f"event-{sequence}", event_type=event_type,
        payload=fact.model_dump(mode="json")["payload"],
        payload_sha256=canonical_sha256(fact.payload), artifact_refs=(), occurred_at_unix_ms=sequence,
    )


def _source_state():
    source, progress = _bodies()
    codec = planning.B05EventCodec(main_agent.b05_event_registry())
    record = _record(codec, planning.B05FoldState(execution_id="task-1"),
                     main_agent.PROVIDER_PROPOSAL_DECODED_EVENT, source, 2)
    state = codec.fold(DomainEventView(
        execution_id="task-1", head_sequence=2, head_transaction_sha256=record.transaction_sha256,
        generation=1, events=(record,),
    ))
    return codec, source, progress, record, state


def test_model_progress_is_persisted_once_and_cold_reference_restores_exact_body():
    codec, source, progress, source_record, state = _source_state()
    record = _record(codec, state, planning.PROGRESS_COMMITTED_EVENT, progress, 3)
    source_wire = source_record.payload["body"]
    assert source_wire["shared_progress"] is True
    assert "progress" not in source_wire["body"]["decoded"]
    assert record.payload["body"]["proposal"] is None
    encoded = canonical_json_bytes([source_record.payload, record.payload])
    assert encoded.count(progress.proposal.summary.encode()) == 1
    cold = codec.decode_record(record, prior_event_sources=(state.decoded_events,))
    assert cold.body == progress
    assert state.decoded_events[0].body == source
    restored = planning.B05EventCodec(main_agent.b05_event_registry()).fold(
        DomainEventView(
            execution_id="task-1", head_sequence=3,
            head_transaction_sha256=record.transaction_sha256, generation=1,
            events=(source_record, record),
        )
    )
    assert tuple(event.body for event in restored.decoded_events) == (source, progress)
    context = planning.B05EventBodyDecodeContext(record=record)
    assert proposal_persistence.PROGRESS_BODY_CODEC.decode_body(
        canonical_json_bytes(progress), context,
    ) == progress
    assert proposal_persistence.decoded_proposal_body_codec(type(source)).decode_body(
        canonical_json_bytes(source), context,
    ) == source


@pytest.mark.parametrize("mutation", ["missing", "future", "foreign_digest", "foreign_step"])
def test_progress_reference_rejects_missing_or_foreign_source(mutation):
    codec, _, progress, _, state = _source_state()
    record = _record(codec, state, planning.PROGRESS_COMMITTED_EVENT, progress, 3)
    wire = json.loads(canonical_json_bytes(record.payload["body"]))
    sources = (state.decoded_events,)
    if mutation == "missing":
        sources = ()
    elif mutation == "future":
        wire["source"]["transaction_sequence"] = 3
    elif mutation == "foreign_digest":
        wire["source"]["event_sha256"] = "f" * 64
    else:
        wire["details"]["step_id"] = "other-step"
    with pytest.raises(ValueError):
        proposal_persistence.PROGRESS_BODY_CODEC.decode_body(
            canonical_json_bytes(wire),
            planning.B05EventBodyDecodeContext(record=record, prior_event_sources=sources),
        )


def test_direct_controller_progress_keeps_inline_body_without_model_source():
    _, _, progress, record, _ = _source_state()
    wire = proposal_persistence.PROGRESS_BODY_CODEC.encode_body(progress)
    assert wire.source is None
    assert wire.proposal == progress.proposal
    assert proposal_persistence.PROGRESS_BODY_CODEC.decode_body(
        canonical_json_bytes(wire), planning.B05EventBodyDecodeContext(record=record),
    ) == progress


def test_terminal_proposal_and_distinct_progress_both_survive_compact_cold_decode():
    from tests.yichen_llm_workbench.v2.test_contracts import _queued_task
    from tests.yichen_llm_workbench.v2.test_main_agent import _terminal
    from tests.yichen_llm_workbench.v2.test_steps import _evidence

    source, _ = _bodies()
    terminal = _terminal(_queued_task(), _evidence())
    decoded = create_with_digests(
        main_agent.DecodedProviderProposal, digest_fields=("decode_sha256",),
        **{
            **{name: getattr(source.decoded, name) for name in type(source.decoded).model_fields
               if name not in {"decode_sha256", "proposal"}},
            "proposal": terminal,
        },
    )
    source = main_agent.ProviderProposalDecodedEventData(
        proposal_id=main_agent._stable_ref(
            "proposal", decoded.step_id, decoded.provider_attempt_id, decoded.decode_sha256,
        ), proposal_sha256=canonical_sha256(terminal), source_step_id=decoded.step_id,
        source_attempt_id=decoded.provider_attempt_id, decoded=decoded,
    )
    codec = planning.B05EventCodec(main_agent.b05_event_registry())
    record = _record(codec, planning.B05FoldState(execution_id="task-1"),
                     main_agent.PROVIDER_PROPOSAL_DECODED_EVENT, source, 2)
    assert record.payload["body"]["shared_progress"] is False
    assert codec.decode_record(record).body == source
