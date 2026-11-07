from __future__ import annotations

import json

import pytest

from core.yichen_llm_workbench.v2 import context as context_module
from core.yichen_llm_workbench.v2 import main_agent as main_module
from core.yichen_llm_workbench.v2.contracts import canonical_json_bytes
from core.yichen_llm_workbench.v2.main_agent import (
    FrozenProviderPrompt, ModelSafeContextProjection, ModelSafeProviderPrompt,
)
from core.yichen_llm_workbench.v2.provider_runtime import ProviderRuntimeError
from tests.yichen_llm_workbench.v2.test_composition import _composition, _active_plan
from tests.yichen_llm_workbench.v2.legacy_context_fixture import _fixture
from tests.yichen_llm_workbench.v2.test_provider_runtime import (
    _canonical_prompt, _dispatch,
)


def _share_epoch(monkeypatch, store, live_graph, scope):
    """Use the genuine bounded live cache with independent cold artifact fixtures."""
    live_store = live_graph.composition.task_store
    original = store._cached_live_value

    def cached(execution_id, namespace, key, builder, **kwargs):
        if not namespace.startswith("context."):
            return original(execution_id, namespace, key, builder, **kwargs)
        return live_store._cached_live_value(
            f"{scope}:{execution_id}", namespace, key, builder, **kwargs,
        )

    monkeypatch.setattr(store, "_cached_live_value", cached)
    return live_store


def test_cold_json_context_arrays_preserve_strict_python_tuple_contract():
    prompt = _canonical_prompt()
    assert ModelSafeProviderPrompt.model_validate_json(canonical_json_bytes(prompt)) == prompt
    with pytest.raises(ValueError, match="tuple"):
        ModelSafeContextProjection(budget={}, working_call_result_groups=[])


def test_live_history_acceptance_reuses_old_groups_but_validates_new_groups(
    tmp_path, monkeypatch, live_graph,
):
    store, _admission, _authority, facts, snapshot = _fixture(tmp_path)
    _share_epoch(monkeypatch, store, live_graph, tmp_path.name)
    original = main_module._validate_model_safe_working_group
    validated = []

    def validate(group):
        validated.append(group["exchange_id"])
        return original(group)

    monkeypatch.setattr(main_module, "_validate_model_safe_working_group", validate)
    first = context_module._build_prompt_semantic_material(
        admission=snapshot, facts=facts, artifact_store=store,
    )
    initial_count = len(validated)
    assert initial_count == len(facts.atomic_exchanges)
    latest = facts.atomic_exchanges[-1]
    additional = latest.model_copy(update={
        "exchange_id": "exchange:accepted-next",
        "closed_sequence": latest.closed_sequence + 1,
    })
    advanced = facts.model_copy(update={
        "atomic_exchanges": (*facts.atomic_exchanges, additional),
    })
    second = context_module._build_prompt_semantic_material(
        admission=snapshot, facts=advanced, artifact_store=store,
    )
    assert len(validated) == initial_count + 1
    assert validated[-1] == additional.exchange_id
    assert (first.context_content.working_call_result_groups[0]
            is second.context_content.working_call_result_groups[0])
    assert len(second.context_content.working_call_result_groups) == initial_count + 1


def test_generation_change_does_not_reuse_history_acceptance(
    tmp_path, monkeypatch, live_graph,
):
    store, _admission, _authority, facts, _snapshot = _fixture(tmp_path)
    _share_epoch(monkeypatch, store, live_graph, tmp_path.name)
    candidates = context_module._working_group_candidates(facts, artifact_store=store)
    group = candidates[0][2]
    first = context_module._accept_working_group(facts, group, artifact_store=store)
    assert context_module._accept_working_group(facts, group, artifact_store=store) is first
    next_generation = facts.generation + 1
    changed = facts.model_copy(update={
        "generation": next_generation,
        "latest_plan": facts.latest_plan.model_copy(update={
            "generation_fence": next_generation,
        }),
    })
    assert context_module._accept_working_group(changed, group, artifact_store=store) is not first


def test_measurement_does_not_build_compaction_source_without_explicit_request(
    tmp_path, monkeypatch,
):
    store, _admission, _authority, facts, snapshot = _fixture(tmp_path)

    def unexpected_source(_prompt):
        pytest.fail("ordinary measurement serialized a compaction source")

    monkeypatch.setattr(context_module, "_compaction_source_from_prompt", unexpected_source)
    limit, tokens, source = context_module.measure_complete_context_projection(
        admission=snapshot, facts=facts, artifact_store=store,
        include_compaction_source=False,
    )
    assert 0 < tokens < limit.compaction_trigger_tokens
    assert source == b""


def test_frozen_payload_cold_tamper_and_constructed_inputs_remain_strict(
    tmp_path, environment_factory,
):
    environment = environment_factory(tmp_path)
    _artifact, frozen = environment.executor._read_prompt(environment.prepared)
    payload = frozen.accepted_model_safe_payload()
    assert frozen.accepted_model_safe_payload() is payload
    values = frozen.model_dump(mode="python")
    values["prompt_sha256"] = "0" * 64
    forged = FrozenProviderPrompt.model_construct(**values)
    with pytest.raises(ValueError, match="digest"):
        forged.accepted_model_safe_payload()
    body = json.loads(frozen.serialized_prompt_utf8)
    body["context_projection"]["budget"]["private_route_fingerprint"] = "secret"
    with pytest.raises(ValueError):
        ModelSafeProviderPrompt.model_validate_json(canonical_json_bytes(body))


def test_ordinary_step_intent_never_builds_compaction_source(tmp_path, monkeypatch):
    stack, composition, _governor = _composition(tmp_path)
    execution_id, *_rest = stack
    active, _fence = _active_plan(stack)

    def unexpected_source(_prompt):
        pytest.fail("below-threshold Step attempted semantic memory rewriting")

    monkeypatch.setattr(context_module, "_compaction_source_from_prompt", unexpected_source)
    composition.context_authority.prepare_step_projection_intent(
        execution_id,
        active_plan_item_id=active.items[0].item_id,
        step_id="step:measurement-without-compaction",
    )


def test_provider_request_and_output_share_one_accepted_prompt(
    tmp_path, monkeypatch, live_graph, environment_factory,
):
    environment = environment_factory(tmp_path)
    _share_epoch(monkeypatch, environment.task_store, live_graph, tmp_path.name)
    parses = []
    original = ModelSafeProviderPrompt.model_validate_json

    def parse(data, **kwargs):
        parses.append(data)
        return original(data, **kwargs)

    monkeypatch.setattr(ModelSafeProviderPrompt, "model_validate_json", parse)
    _artifact, first = environment.executor._read_prompt(environment.prepared)
    result = _dispatch(environment)
    _artifact, after = environment.executor._read_prompt(environment.prepared)
    assert result.state == "completed"
    assert environment.harness.calls == 1
    assert after is first
    assert len(parses) == 1


def test_changed_artifact_bytes_cannot_reuse_live_prompt_acceptance(
    tmp_path, monkeypatch, live_graph, environment_factory,
):
    environment = environment_factory(tmp_path)
    _share_epoch(monkeypatch, environment.task_store, live_graph, tmp_path.name)
    artifact, _first = environment.executor._read_prompt(environment.prepared)
    original = environment.task_store.read_artifact

    def read(execution_id, ref):
        return b"tampered" if ref == artifact else original(execution_id, ref)

    monkeypatch.setattr(environment.task_store, "read_artifact", read)
    with pytest.raises(ProviderRuntimeError, match="prompt artifact"):
        environment.executor._read_prompt(environment.prepared)


def test_live_prompt_cache_replaces_previous_control_binding(
    tmp_path, monkeypatch, live_graph, environment_factory,
):
    environment = environment_factory(tmp_path)
    _share_epoch(monkeypatch, environment.task_store, live_graph, tmp_path.name)
    request = context_module._prompt_request(environment.prepared.projection_request)
    artifact = environment.executor._prompt_artifact(environment.prepared)

    def read(binding):
        return context_module._read_frozen_prompt_artifact(
            artifact_store=environment.task_store, request=binding, artifact=artifact,
        )

    first = read(request)
    assert read(request) is first
    successor = request.model_copy(update={
        "b04_head_sequence": request.b04_head_sequence + 1,
        "b04_head_transaction_sha256": "b" * 64,
    })
    assert read(successor).b04_head_sequence == successor.b04_head_sequence
    assert read(request) is not first


def test_pending_child_history_reuses_content_until_summary_changes(
    tmp_path, monkeypatch, live_graph,
):
    from core.yichen_llm_workbench.v2.compaction import (
        AtomicExchangeTerminalState, ChildContextSummary,
    )

    store, _admission, _authority, facts, _snapshot = _fixture(tmp_path)
    _share_epoch(monkeypatch, store, live_graph, tmp_path.name)
    summary = ChildContextSummary(
        assignment_id="assignment:pending-stable",
        terminal_state=AtomicExchangeTerminalState.SUCCEEDED,
        conclusion="Verified first Child result.",
        budget_consumed_sha256="a" * 64,
    )
    pending = context_module.PendingChildResultContext(
        assignment_id=summary.assignment_id,
        child_result_record_id="child-result:pending-stable",
        child_result_sha256="b" * 64,
        committed_sequence=facts.b04_head_sequence,
        summary=summary,
    )
    facts = facts.model_copy(update={"pending_child_results": (pending,)})
    dumps = []
    validations = []
    original_dump = ChildContextSummary.model_dump
    original_validate = main_module._validate_model_safe_working_group

    def dump(value, *args, **kwargs):
        dumps.append(value.conclusion)
        return original_dump(value, *args, **kwargs)

    def validate(group):
        if group["exchange_kind"] == "child":
            validations.append(group["exchange_id"])
        return original_validate(group)

    monkeypatch.setattr(ChildContextSummary, "model_dump", dump)
    monkeypatch.setattr(main_module, "_validate_model_safe_working_group", validate)

    def assemble(current):
        groups = context_module._complete_working_groups(
            context_module._working_group_candidates(current, artifact_store=store),
        )
        context = context_module._context_content(
            current, checkpoint_projection=None, working_groups=groups,
            artifact_store=store,
        )
        return next(group for group in context.working_call_result_groups
                    if group["exchange_kind"] == "child")

    first = assemble(facts)
    initial_dumps = len(dumps)
    assert len(validations) == 1
    for _ in range(4):
        assert assemble(facts) is first
    assert len(dumps) == initial_dumps
    assert len(validations) == 1

    changed = pending.model_copy(update={
        "summary": summary.model_copy(update={"conclusion": "Verified revised Child result."}),
    })
    assert changed.child_result_sha256 == pending.child_result_sha256
    second = assemble(facts.model_copy(update={"pending_child_results": (changed,)}))
    assert second is not first
    assert second["result"]["model_projection"]["content"]["conclusion"] == changed.summary.conclusion
    assert len(validations) == 2
