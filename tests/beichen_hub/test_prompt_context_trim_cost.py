from datetime import datetime, timezone
from types import SimpleNamespace

import pytest

from core.beichen_hub import (
    CompositeContextProvider, ContextFragment, JsonPersonaStateStore,
    PromptManager, PromptingConfig,
)
from core.beichen_hub.agent.messages import estimate_request_tokens
from core.beichen_hub.contracts import new_invocation_id, new_run_id
from core.beichen_hub.prompting.modules import memory_context
from .runtime_factories import message_event


@pytest.mark.parametrize("budget", [0, 1_000, 3_000, 6_000, 10_000, 18_000, 50_000])
def test_context_trim_keeps_exact_priority_prefix_with_bounded_rendering(
    tmp_path, monkeypatch, budget
):
    fixed_now = datetime(2026, 9, 21, tzinfo=timezone.utc)
    monkeypatch.setattr(memory_context, "datetime", SimpleNamespace(now=lambda _: fixed_now))
    categories = ("notebook", "formal_memory", "current_time", "other", "cognition_fast_context")
    fragments = [ContextFragment(
        fragment_id=f"cost:{index}", provider_id="test.cost",
        category=categories[index % len(categories)],
        content=f"row-{index}:" + ('line with quotes " and newline\n' * 32),
        priority=100-index, relevance=1, provenance="test",
        metadata={"whole_segment": True},
    ) for index in range(64)]
    provider = SimpleNamespace(provider_id="test.cost", query=lambda _: fragments)
    manager = PromptManager(
        config=PromptingConfig(),
        persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
        context_retriever=CompositeContextProvider(
            (provider,), max_fragments=64, max_characters=2_097_152,
        ),
    )
    event = message_event("context-cost", text="current message")
    frozen = manager.freeze(
        root_event=event, trigger_event=event, run_id=new_run_id(),
        invocation_id=new_invocation_id(),
    )
    def fits(messages):
        return estimate_request_tokens(messages, frozen.capability_catalog.tools) <= budget

    expected = frozen
    while expected.context.selected and not fits(expected.fixed_messages):
        expected = manager.drop_lowest_priority_context_fragment(expected)

    comparisons = 0
    hashes = 0
    original_hash = manager._hash_text

    def counted_fits(messages):
        nonlocal comparisons
        comparisons += 1
        return fits(messages)

    def counted_hash(content):
        nonlocal hashes
        hashes += 1
        return original_hash(content)

    monkeypatch.setattr(manager, "_hash_text", counted_hash)
    actual = manager.trim_context_to_fit(frozen, counted_fits)
    assert actual == expected
    assert comparisons <= 8
    assert hashes == (0 if actual is frozen else 1)
