from datetime import datetime, timezone
from types import SimpleNamespace

import pytest

from core.beichen_hub import (
    CompositeContextProvider, ContextFragment, JsonPersonaStateStore,
    PromptManager, PromptingConfig,
)
from core.beichen_hub.agent.messages import estimate_request_tokens
from core.beichen_hub.contracts import new_invocation_id, new_run_id
from core.beichen_hub.prompting import manager as prompt_manager_module
from core.beichen_hub.prompting.modules import memory_context
from core.llm_core import ChatMessage, ContentPart
from .runtime_factories import message_event


def test_fallback_clock_is_frozen_per_invocation_through_trim_and_history_rebind(tmp_path, monkeypatch):
    first = datetime(2026, 11, 14, 1, 2, 3, 123456, tzinfo=timezone.utc)
    second = first.replace(minute=3)
    times = iter((first, second))
    monkeypatch.setattr(prompt_manager_module, "utc_now", lambda: next(times))
    supplied = ContextFragment(fragment_id="time", provider_id="fixture", category="current_time",
        content="supplied-time", provenance="fixture")
    fragments = [supplied]
    provider = SimpleNamespace(provider_id="fixture", query=lambda _: fragments)
    manager = PromptManager(config=PromptingConfig(), persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
                            context_retriever=CompositeContextProvider((provider,)))
    event = message_event("context-time", text="current message")

    def freeze():
        return manager.freeze(root_event=event, trigger_event=event, run_id=new_run_id(), invocation_id=new_invocation_id())

    def system(frozen):
        return frozen.fixed_messages[0].content[0].text

    frozen = freeze()
    assert frozen.frozen_at == first and "supplied-time" in system(frozen)
    reduced = manager.drop_lowest_priority_context_fragment(frozen)
    trimmed = manager.trim_context_to_fit(frozen, lambda _: False)
    assert system(trimmed) == system(reduced) and first.isoformat() in system(reduced)
    prior = ChatMessage(role="user", content=[ContentPart(type="text", text="prior")], context_source_information_id="old-id")
    rebound = manager.bind_compacted_history(reduced, [prior], [])
    assert rebound is not reduced and "old-id" in rebound.context.query.excluded_information_ids
    assert system(rebound) == system(reduced)
    fragments.clear()
    new = freeze()
    assert new.frozen_at == second and second.isoformat() in system(new) and first.isoformat() not in system(new)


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
    # A removed clock fragment can change the last block as well as memory.
    changed = sum(a.content_hash != b.content_hash for a, b in zip(frozen.modules, actual.modules, strict=True))
    assert hashes == changed <= 2
