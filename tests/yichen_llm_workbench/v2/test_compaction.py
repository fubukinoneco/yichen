from __future__ import annotations

from pathlib import Path

import pytest
from pydantic import ValidationError

from core.yichen_llm_workbench.v2.compaction import (
    CompactionError,
    ContextCompactionProviderError,
    RollingCompactionFacts,
    SemanticCheckpointBuilder,
    calculate_effective_context_target,
)
from core.yichen_llm_workbench.v2.context_contracts import (
    PROVIDER_NEUTRAL_CONTEXT_ESTIMATOR_REF,
    estimate_provider_neutral_context_tokens_from_size,
)
from core.yichen_llm_workbench.v2.store import (
    LedgerConflictError,
    LedgerEvent,
    TaskExecutionStore,
)


def test_context_leaf_contract_exposes_the_selected_width() -> None:
    from core.yichen_llm_workbench.v2 import compaction, context_contracts

    assert compaction.ContextLimitSnapshot is context_contracts.ContextLimitSnapshot
    limit = calculate_effective_context_target(
        configured_target_tokens=1_000,
    )
    assert limit.model_dump(mode="json") == {
        "schema_version": "1.0",
        "provider_neutral_estimator_ref": PROVIDER_NEUTRAL_CONTEXT_ESTIMATOR_REF,
        "configured_target_tokens": 1_000,
        "selected_context_limit_tokens": 1_000,
        "effective_input_limit_tokens": 1_000,
        "compaction_trigger_tokens": 1_000,
    }
    schema = type(limit).model_json_schema()
    assert schema["additionalProperties"] is False
    assert set(schema["properties"]) == set(limit.model_dump())
    with pytest.raises(ValidationError, match="differs from the selected width"):
        type(limit).model_validate(
            {**limit.model_dump(), "effective_input_limit_tokens": 541}
        )


def test_effective_target_uses_only_the_selected_workbench_width() -> None:
    result = calculate_effective_context_target(
        configured_target_tokens=256_000,
    )
    assert result.configured_target_tokens == 256_000
    assert result.selected_context_limit_tokens == 256_000
    assert result.effective_input_limit_tokens == 256_000
    assert result.compaction_trigger_tokens == 256_000

    capped = calculate_effective_context_target(
        configured_target_tokens=128_000,
    )
    assert capped.selected_context_limit_tokens == 128_000
    assert capped.effective_input_limit_tokens == 128_000
    assert capped.compaction_trigger_tokens == 128_000

def test_provider_neutral_context_estimator_is_versioned_and_not_bytes_equal_tokens() -> None:
    assert PROVIDER_NEUTRAL_CONTEXT_ESTIMATOR_REF.endswith("utf8-bytes-div3.v1")
    assert estimate_provider_neutral_context_tokens_from_size(0) == 0
    assert estimate_provider_neutral_context_tokens_from_size(1) == 1
    assert estimate_provider_neutral_context_tokens_from_size(768_000) == 256_000
    with pytest.raises(ValueError):
        estimate_provider_neutral_context_tokens_from_size(-1)


def _fixture(tmp_path: Path):
    store = TaskExecutionStore(tmp_path)
    execution_id = "task:compaction-rolling-note"
    store.commit(
        execution_id,
        (
            LedgerEvent.create(
                event_id="event:compaction-rolling-note-initialized",
                event_type="test.compaction_rolling_note_initialized",
                payload={"execution_id": execution_id},
                task_execution_id=execution_id,
                occurred_at_unix_ms=1,
            ),
        ),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="initialize:compaction-rolling-note",
        committed_at_unix_ms=1,
        new_generation=1,
    )
    head = store.load_head(execution_id)
    assert head.transaction_sha256 is not None
    facts = RollingCompactionFacts(
        execution_id=execution_id,
        generation=head.generation,
        b04_head_sequence=head.sequence,
        b04_head_transaction_sha256=head.transaction_sha256,
        context_revision=1,
        checkpoint_revision=1,
    )
    return store, facts


def _advance(store: TaskExecutionStore, facts: RollingCompactionFacts, index: int):
    event = LedgerEvent.create(
        event_id=f"event:rolling-advance:{index}",
        event_type="test.compaction_rolling_fact",
        payload={"index": index},
        task_execution_id=facts.execution_id,
        occurred_at_unix_ms=100 + index,
    )
    store.commit(
        facts.execution_id,
        (event,),
        expected_sequence=facts.b04_head_sequence,
        expected_generation=facts.generation,
        idempotency_key=f"rolling-advance:{index}",
        committed_at_unix_ms=100 + index,
    )
    return store.load_head(facts.execution_id)


def _builder(store: TaskExecutionStore) -> SemanticCheckpointBuilder:
    return SemanticCheckpointBuilder(store=store)


def test_model_generated_note_is_persisted_without_reconstructing_semantic_state(
    tmp_path: Path,
) -> None:
    store, facts = _fixture(tmp_path)
    checkpoint = _builder(store).persist(
        facts,
        rolling_note="Keep the user's current objective and the next concrete action.",
    )
    loaded = _builder(store).load_current(facts.execution_id)

    assert loaded is not None
    assert loaded[0] == checkpoint
    state = loaded[1].state
    assert state.rolling_note.startswith("Keep the user's current objective")
    assert set(state.model_dump(mode="json")) == {
        "context_revision",
        "checkpoint_revision",
        "rolling_note",
        "pending_transport_step_id",
    }
    assert state.pending_transport_step_id is None
    assert "plan_projection" not in state.model_dump(mode="json")
    assert "budget_projection" not in state.model_dump(mode="json")
    assert "atomic_exchanges" not in state.model_dump(mode="json")


def test_release_obligation_is_cleared_at_original_prefix_after_business_advance(
    tmp_path: Path,
) -> None:
    store, facts = _fixture(tmp_path)
    pending = _builder(store).persist(
        facts,
        rolling_note="This note covers the original durable prefix only.",
        pending_transport_step_id="compaction:pending-business-advance",
    )
    advanced = _advance(store, facts, 1)

    released = _builder(store).mark_transport_released(
        facts.execution_id,
        expected_checkpoint=pending,
    )
    loaded = _builder(store).load_current(facts.execution_id)

    assert loaded is not None and loaded[0] == released
    assert released.sequence == pending.sequence
    assert released.transaction_sha256 == pending.transaction_sha256
    assert released.generation == pending.generation
    assert released.sequence < advanced.sequence
    assert loaded[1].state.rolling_note == (
        "This note covers the original durable prefix only."
    )
    assert loaded[1].state.pending_transport_step_id is None


def test_second_compaction_replaces_the_old_note_and_keeps_only_new_fence_metadata(
    tmp_path: Path,
) -> None:
    store, facts = _fixture(tmp_path)
    first = _builder(store).persist(facts, rolling_note="First rolling note.")
    head = _advance(store, facts, 1)
    next_facts = facts.model_copy(
        update={
            "b04_head_sequence": head.sequence,
            "b04_head_transaction_sha256": head.transaction_sha256,
            "context_revision": 2,
            "checkpoint_revision": 2,
            "previous_checkpoint_sha256": first.payload_sha256,
        }
    )

    second = _builder(store).persist(
        next_facts,
        rolling_note="Second note replaces the first and includes the new work.",
    )
    current = _builder(store).load_current(facts.execution_id)
    assert current is not None
    assert current[0] == second
    assert second.payload_sha256 != first.payload_sha256
    assert current[1].state.rolling_note.startswith("Second note")


@pytest.mark.parametrize(
    "crash_stage", ["before_checkpoint_commit", "after_checkpoint_commit"]
)
def test_checkpoint_crash_windows_restart_idempotently(
    tmp_path: Path, crash_stage: str
) -> None:
    store, facts = _fixture(tmp_path)

    def crash(stage: str) -> None:
        if stage == crash_stage:
            raise RuntimeError(stage)

    interrupted = SemanticCheckpointBuilder(
        store=store,
        fault_injector=crash,
    )
    with pytest.raises(RuntimeError, match=crash_stage):
        interrupted.persist(facts, rolling_note="Crash-safe rolling note.")

    recovered = _builder(TaskExecutionStore(tmp_path))
    checkpoint = recovered.persist(facts, rolling_note="Crash-safe rolling note.")
    loaded = recovered.load_current(facts.execution_id)
    assert loaded is not None
    assert loaded[0] == checkpoint
    assert loaded[1].state.rolling_note == "Crash-safe rolling note."


def test_checkpoint_predecessor_cas_rejects_same_fence_lineage_fork(
    tmp_path: Path,
) -> None:
    store, facts = _fixture(tmp_path)
    first = _builder(store).persist(facts, rolling_note="Common predecessor.")
    common = {
        "checkpoint_revision": 2,
        "previous_checkpoint_sha256": first.payload_sha256,
    }
    winner = facts.model_copy(update=common)
    loser = facts.model_copy(update=common)
    _builder(store).persist(winner, rolling_note="Winning successor.")

    with pytest.raises(LedgerConflictError, match="checkpoint"):
        _builder(TaskExecutionStore(tmp_path)).persist(
            loser,
            rolling_note="Fork from the already consumed predecessor.",
        )

    with pytest.raises(ValidationError, match="predecessor"):
        facts.model_copy(update={"checkpoint_revision": 2})


def test_checkpoint_prefix_survives_head_advance_and_stale_rebuild_is_rejected(
    tmp_path: Path,
) -> None:
    store, facts = _fixture(tmp_path)
    builder = _builder(store)
    first = builder.persist(facts, rolling_note="Prefix note.")
    _advance(store, facts, 2)
    loaded = builder.load_current(facts.execution_id)
    assert loaded is not None
    assert loaded[0] == first
    with pytest.raises(CompactionError, match="stale"):
        builder.persist(facts, rolling_note="Stale note.")


def test_provider_compaction_error_keeps_exact_public_failure() -> None:
    error = ContextCompactionProviderError(
        "llm.provider_context_length_unsupported",
        "provider does not support the requested context length; reduce workbench width",
        retryable=False,
    )
    assert error.code == "llm.provider_context_length_unsupported"
    assert error.message.startswith("provider does not support")
    assert error.retryable is False
    assert str(error) == error.message


def test_corrupt_checkpoint_is_not_accepted_after_restart(tmp_path: Path) -> None:
    store, facts = _fixture(tmp_path)
    _builder(store).persist(facts, rolling_note="Persisted note.")
    checkpoint_path = store.task_path(facts.execution_id) / "checkpoint.json"
    checkpoint_path.write_bytes(b"{corrupt")
    assert _builder(TaskExecutionStore(tmp_path)).load_current(facts.execution_id) is None
