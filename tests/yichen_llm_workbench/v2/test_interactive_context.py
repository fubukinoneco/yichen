from __future__ import annotations

from dataclasses import replace
import base64
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import importlib.util
import io
import json
import logging
from pathlib import Path
import re
from threading import Thread
from time import perf_counter
import tracemalloc
from types import SimpleNamespace
from uuid import uuid4

import pytest

from core.yichen_llm_workbench.contracts import (
    ChannelConfig, OPENAI_BASE_URL, SYSTEM_LOCAL_BASE_URL, SYSTEM_LOCAL_CHANNEL_ID, SYSTEM_LOCAL_PROVIDER_ID,
)
from core.yichen_llm_workbench.v2.agent_runtime.context import (
    INTERACTIVE_CONTEXT_TARGET_TOKENS, VerifiedContext, checkpoint_identity, context_limits,
    estimate_context, plan_compaction,
)
from core.yichen_llm_workbench.v2.agent_runtime.context_media import PdfContextCost, probe_context_media
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveBinding, InteractiveError
from core.yichen_llm_workbench.v2.agent_runtime.ledger import valid_ledger_event
from core.yichen_llm_workbench.v2.agent_runtime.runtime import InteractiveAgentRuntime, _Turn
from core.yichen_llm_workbench.v2.config import materialize_compression_target_tokens
from core.yichen_llm_workbench.v2.conversations.history import ConversationHistory, HistoryError
from core.yichen_llm_workbench.v2.provider_media import MaterializedProviderInputs


FINGERPRINT = "a" * 64
AUTHORITY = "b" * 64
OTHER_AUTHORITY = "c" * 64
FIXED = ({"role": "system", "content": "Keep host constraints and validate live authority."},)
SUMMARY_PARAMETERS = {"tools": None, "tool_choice": None, "parallel_tool_calls": None, "response_format": None}
TOOL = "wb_" + "d" * 32


def uid():
    return uuid4().hex


def channel(*, model="test-snapshot", base="http://127.0.0.1:1234/v1", defaults=None):
    return ChannelConfig(channel_id="fixture", provider_id="openai", adapter="openai", enabled=True,
        auth_kind="bearer", api_key="only-a-test", base_url=base,
        models=[{"model_id": "main", "provider_model": model, "operations": ["chat"],
                 "default_parameters": defaults or {}}])


def route(provider):
    return {"channel_id": provider.channel_id, "model_id": "main", "definition_fingerprint": FINGERPRINT}


def verified_limits(window=8192):
    provider = channel()
    return context_limits(channel=provider, route=route(provider),
                          verified=VerifiedContext(FINGERPRINT, window, 4096, "loopback_fixture", 500))


def coding_limits(retain_percent=15, *, declared=None):
    from core.yichen_llm_workbench.v2.shared_channel_catalog import FurnaceChannelSelection

    selected = FurnaceChannelSelection.model_construct(
        channel_id="coding-fixture", provider_id="volcengine", adapter="volcengine",
        channel_role="chat", auth_kind="bearer", protocol="chat_completions",
        models=(channel().models[0].model_copy(update={"capabilities": ("tool_calling",)}),),
        options={} if declared is None else {"model_context_window_tokens": {"main": declared}},
        interactive_context_profiles={"main": "volcengine_coding_chat.v1"},
    )
    return context_limits(channel=selected, route=route(selected), compaction_retain_percent=retain_percent)


def test_target_percent_uses_precompaction_occupancy_without_changing_admission_or_known_cap():
    known = verified_limits(900_000)
    assert known.compaction_target_tokens(40_000) == 6_000
    assert known.compaction_target_tokens(200_000) == 30_000
    assert known.planning_window_tokens == known.window_tokens == 512_000
    coding = coding_limits()
    assert coding.window_tokens is None and coding.route_window_tokens is None
    assert coding.compaction_target_tokens(18_000) == 2_700
    assert coding.planning_window_tokens == coding.conversation_window_tokens == 512_000
    assert (coding.input_limit_tokens, coding.output_tokens) == (483_840, 2560)
    lower = coding_limits(declared=32_768)
    assert (lower.channel_window_tokens, lower.window_tokens, lower.planning_window_tokens) == (32_768,) * 3
    assert lower.conversation_window_tokens == coding.conversation_window_tokens
    assert lower.soft_limit_tokens == coding.soft_limit_tokens
    assert lower.compaction_target_tokens(120_000) == coding.compaction_target_tokens(120_000) == 18_000
    assert lower.input_limit_tokens == 28_569 and lower.route_window_tokens is None
    assert lower.output_for_input(27_000) == min(lower.max_output_tokens, 32_768 - 1_639 - 27_000)
    twenty = coding_limits(20)
    assert twenty.compaction_target_tokens(18_000) == 3_600
    assert (twenty.window_tokens, twenty.input_limit_tokens, twenty.soft_limit_tokens, twenty.output_tokens) == (
        coding.window_tokens, coding.input_limit_tokens, coding.soft_limit_tokens, coding.output_tokens,
    )
    assert coding_limits(100).compaction_target_tokens(18_000) == 18_000
    assert coding_limits(100).compaction_target_tokens(500_000) == coding.soft_limit_tokens
    for invalid in (0, 101, True, 15.5, "20"):
        with pytest.raises(InteractiveError, match="context_invalid"):
            coding_limits(invalid)


def test_window_cap_is_private_and_uses_exact_physical_route_evidence():
    assert INTERACTIVE_CONTEXT_TARGET_TOKENS == 512_000
    assert materialize_compression_target_tokens(None) == 256_000
    assert verified_limits(900_000).window_tokens == 512_000
    local = ChannelConfig(channel_id=SYSTEM_LOCAL_CHANNEL_ID, provider_id=SYSTEM_LOCAL_PROVIDER_ID,
        adapter="llama_cpp", enabled=True,
        system_managed=True, base_url=SYSTEM_LOCAL_BASE_URL, models=[{"model_id": "main",
        "provider_model": "fixture-gguf", "operations": ["chat"]}], options={"context_size": 8192})
    assert context_limits(channel=local, route=route(local)).window_tokens == 8192
    official = channel(model="gpt-5.4-2026-03-05", base=OPENAI_BASE_URL)
    public_limit = context_limits(channel=official, route=route(official))
    assert public_limit.route_window_tokens == 1_050_000
    assert public_limit.window_tokens == 512_000  # Published model ceiling, not an account admission claim.
    assert context_limits(channel=official, route=route(official),
        verified=VerifiedContext(FINGERPRINT, 540_000, 128_000, "exact_host_attestation")).window_tokens == 512_000
    spoofed = channel(model="gpt-5.4-2026-03-05")
    alias = channel(model="gpt-5.4", base=OPENAI_BASE_URL)
    for provider in (spoofed, alias):
        limit = context_limits(channel=provider, route=route(provider))
        assert limit.window_tokens is None and limit.route_window_tokens is None and limit.input_limit_tokens < 20_480
        estimate = estimate_context(FIXED, {}, limits=limit)
        assert estimate.input_tokens == estimate.admission_tokens > 0
        assert estimate.source == "compatibility_estimate"
    with pytest.raises(InteractiveError, match="context_invalid"):
        context_limits(channel=spoofed, route=route(spoofed),
                       verified=VerifiedContext("f" * 64, 512_000, 4096, "different_route"))


def test_window_configuration_is_an_estimate_and_cannot_raise_proved_limits():
    old = channel()
    legacy = old.model_copy(update={"options": {**old.options, "context_window": 64_000}})
    planning = context_limits(channel=legacy, route=route(legacy))
    assert (planning.window_tokens, planning.route_window_tokens, planning.source, planning.input_limit_tokens) == (
        64_000, None, "configured_context_window", 58_240)
    assert estimate_context(FIXED, {}, limits=planning) == estimate_context(
        FIXED, {}, limits=context_limits(channel=old, route=route(old)))
    bad_route = {**route(legacy), "definition_fingerprint": "not-bound"}
    assert context_limits(channel=legacy, route=bad_route).window_tokens is None


    for value in (True, -1, 127, "64000", 64_000.0, 2_000_001, None):
        candidate = old.model_copy(update={"options": {**old.options, "context_window": value,
            "model_context_window_tokens": {"main": value, "different-model": 64_000}}})
        assert context_limits(channel=candidate, route=route(candidate)).window_tokens is None
    wide = old.model_copy(update={"options": {**old.options, "context_window_tokens": 2_000_000}})
    assert context_limits(channel=wide, route=route(wide)).window_tokens == 512_000
    proved = VerifiedContext(FINGERPRINT, 8192, 4096, "host_fixture", 500)
    bounded = context_limits(channel=wide, route=route(wide), verified=proved)
    assert (bounded.window_tokens, bounded.route_window_tokens, bounded.source) == (8192, 8192, "host_fixture")
    smaller = wide.model_copy(update={"options": {**wide.options, "model_context_window_tokens": {"main": 4096}}})
    bounded = context_limits(channel=smaller, route=route(smaller), verified=proved)
    assert (bounded.window_tokens, bounded.route_window_tokens, bounded.source, bounded.image_reserve_tokens) == (
        4096, 8192, "configured_context_window", 500)
    assert estimate_context(FIXED, {}, limits=bounded).source == "conservative_estimate"


def test_official_deepseek_output_reserve_is_bounded_by_route_proof_and_window():
    from core.yichen_llm_workbench.v2.shared_channel_catalog import FurnaceChannelSelection

    selected = FurnaceChannelSelection.model_construct(channel_id="deepseek", provider_id="deepseek",
        adapter="deepseek", channel_role="chat", auth_kind="bearer", protocol="deepseek_reasoning",
        models=(channel().models[0],), interactive_context_profiles={}, options={"verified_context": {
            "main": {"source": "official_deepseek_model_spec", "window_tokens": 128_000, "max_output_tokens": 16_384},
        }})
    call_route = route(selected)
    known = context_limits(channel=selected, route=call_route)
    assert (known.window_tokens, known.output_tokens, known.input_limit_tokens) == (128_000, 8192, 113_408)
    assert known.output_for_input(20_000) == 16_384
    assert known.output_for_input(115_000) == 6_600
    smaller_output = context_limits(channel=selected, route=call_route,
        verified=VerifiedContext(FINGERPRINT, 128_000, 4096, "verified_lower_bound"))
    assert smaller_output.output_tokens == 4096
    assert smaller_output.output_for_input(20_000) == 4096
    narrowed = selected.model_copy(update={"options": {**selected.options, "context_window": 16_384}})
    assert context_limits(channel=narrowed, route=call_route).output_tokens == 2048
    unproved = selected.model_copy(update={"options": {"context_window": 128_000}})
    assert context_limits(channel=unproved, route=call_route).output_tokens == 2560
    custom = context_limits(channel=unproved, route=call_route, max_output_tokens=12_000)
    assert custom.output_for_input(20_000) == 12_000
    assert custom.output_for_input(115_000) == 6_600
    with pytest.raises(InteractiveError, match="context_invalid"):
        context_limits(channel=unproved, route=call_route, max_output_tokens=32_001)


def _media(asset_id, mime_type, digest, *, path=None, size=1):
    entry = {"asset_id": asset_id, "mime_type": mime_type, "sha256": digest, "size_bytes": size,
             "handle_id": "v2h-" + "e" * 48}
    public = {"asset_id": asset_id, "handle": {key: value for key, value in entry.items() if key != "asset_id"}}
    resolved = () if path is None else ({**entry, "sandbox_path": str(path)},)
    return MaterializedProviderInputs(asset_ids=(asset_id,), asset_bindings=(public,), resolved_asset_bindings=resolved)


def test_product_window_does_not_claim_a_media_estimate_for_unproved_channels():
    limits = coding_limits(declared=64_000)
    asset_id, digest = "v2a-" + "1" * 48, "2" * 64
    messages = [*FIXED, {"role": "user", "content": [{"type": "asset_ref", "asset_id": asset_id}]}]
    plain = estimate_context(FIXED, {}, limits=limits)
    image = estimate_context(messages, {}, limits=limits, materialized_inputs=_media(asset_id, "image/png", digest))
    pdf = estimate_context(messages, {}, limits=limits, materialized_inputs=_media(asset_id, "application/pdf", digest),
                           media_costs={asset_id: PdfContextCost(digest, 3, 600)})
    assert plain.source == "compatibility_estimate"
    for cost, reserve in ((image, 3_072), (pdf, 3 * 4_096 + 600)):
        assert cost.source == "media_unverified" and cost.input_tokens is None and cost.media_tokens is None
        assert cost.admission_tokens > plain.admission_tokens + reserve


def test_system_schema_cjk_and_every_media_reference_reserve_capacity():
    limits = verified_limits(8192)
    asset = "v2a-" + "1" * 48
    image = _media(asset, "image/png", "2" * 64)
    text = ({"role": "user", "content": [{"type": "text", "text": "\u4e2d" * 800}]},)
    vision = ({"role": "user", "content": [*text[0]["content"],
              {"type": "asset_ref", "asset_id": asset}, {"type": "asset_ref", "asset_id": asset}]},)
    tools = {"tools": [{"type": "function", "function": {"name": TOOL, "description": "s" * 3400}}]}
    pressure = estimate_context([*FIXED, *vision], tools, limits=limits, materialized_inputs=image)
    assert pressure.media_tokens == 1000
    assert pressure.admission_tokens >= 2400 + 3400 + 1000
    assert limits.input_limit_tokens + limits.output_reserve_tokens < limits.window_tokens
    assert estimate_context(text, {}, limits=limits).admission_tokens < pressure.admission_tokens
    assert estimate_context([*FIXED, *vision], {"tools": ["s" * 5000]}, limits=limits,
                            materialized_inputs=image).admission_tokens > limits.input_limit_tokens
    with pytest.raises(InteractiveError, match="context_media_unverified"):
        estimate_context(vision, tools, limits=limits)
    pdf = _media(asset, "application/pdf", "2" * 64, size=100)
    pdf_limits = replace(limits, pdf_page_reserve_tokens=1000)
    cost = {asset: PdfContextCost("2" * 64, 3, 600)}
    assert estimate_context(vision, {}, limits=pdf_limits, materialized_inputs=pdf,
                            media_costs=cost).media_tokens == 7200
    with pytest.raises(InteractiveError, match="context_media_unverified"):
        estimate_context(vision, {}, limits=pdf_limits, materialized_inputs=pdf,
                         media_costs={asset: replace(cost[asset], sha256="3" * 64)})


class Journal:
    def __init__(self, root):
        self.root = root
        self.root.mkdir()
        self.id = uid()
        self.history = ConversationHistory(root)
        self.history.create(self.id)
        self.sequence = 0

    def append(self, kind, payload):
        event = self.history.append(self.id, event_id=uid(), kind=kind, payload=payload, expected_sequence=self.sequence)
        self.sequence = event["sequence"]
        return self.sequence

    def snapshot(self, authority=AUTHORITY):
        return self.history.rollout_context(self.id, authority_revision=authority)

    def event(self, turn, kind, payload):
        return self.append(kind, {"turn_id": turn[0], "turn_epoch": turn[1], **payload})

    def msg(self, turn, role, text, *, attachments=(), item=None, part=None, channel=None):
        return self.event(turn, "item.completed", {"item_id": uid() if item is None else item,
            "item_type": role + "_message", "text": text,
            **({"attachment_ids": list(attachments)} if attachments else {}),
            **({"channel": channel} if channel is not None else {}),
            **({"part_index": part[0], "complete": part[1]} if part is not None else {})})

    def close(self):
        self.history.close()

    def reopen(self):
        self.close()
        self.history = ConversationHistory(self.root)

    @property
    def raw(self):
        return (self.root / self.id / "events.jsonl").read_bytes()


@pytest.fixture
def journal(tmp_path):
    opened = Journal(tmp_path / "history")
    try:
        yield opened
    finally:
        opened.close()


def exchange(label, *, result="ok", text=None):
    return [{"role": "assistant", "content": text, "tool_calls": [{"id": label, "type": "function",
             "function": {"name": TOOL, "arguments": json.dumps({"label": label})}}]},
            {"role": "tool", "tool_call_id": label, "content": json.dumps({"result": result})}]


def archive(journal, turn, value, *, authority=AUTHORITY, replacements=()):
    return journal.event(turn, "rollout.exchange", {"messages": value, "authority_revision": authority,
                                                     "replaces_item_ids": list(replacements)})


def plan_for(snapshot, *, active=(), turn=None, groups=(), limits=None):
    return plan_compaction(snapshot, limits or verified_limits(16_384), fixed_messages=FIXED,
                           active_messages=active, parameters={}, force=True, current_turn=turn,
                           active_prefix_groups=groups)


def checkpoint(plan, text="User requested bounded work. First effect observed; do not repeat it."):
    return plan.checkpoint(text, model_option_ref="model:fixture", route_fingerprint=FINGERPRINT)


def context_driver(journal, running, limits, *, summary="A useful handoff."):
    requests, events = [], []

    def run_model(turn, messages, parameters, *, record, kind):
        requests.append((messages, parameters))
        assert kind == "compaction" and parameters == SUMMARY_PARAMETERS
        assert estimate_context(messages, parameters, limits=limits).admission_tokens <= limits.input_limit_tokens
        yield from ()
        return {"text": summary(messages) if callable(summary) else summary}

    def append(_event_id, kind, payload):
        events.append((kind, payload))
        return journal.append(kind, payload)

    binding = InteractiveBinding("fixture", uid(), journal.id, uid(), 1, lambda *_: True, (), (),
        lambda _: (), lambda _: None, append, lambda *_: None, read_rollout=journal.snapshot)
    runtime = InteractiveAgentRuntime(kernel=None, effects=SimpleNamespace(run_model=run_model), validate_binding=lambda _: True)
    turn = _Turn(binding, SimpleNamespace(context_limits=limits, model_option_ref="model:fixture", furnace_snapshot=None,
        route={"definition_fingerprint": FINGERPRINT}), {"turn_id": running[0], "turn_epoch": running[1]})
    return runtime, turn, requests, events


def prepare(runtime, turn, snapshot, fixed, messages, parameters, groups=(), **extra):
    with pytest.raises(StopIteration) as complete:
        next(runtime._prepare_context(turn, fixed, snapshot, messages, parameters, None, groups,
            evidence=None, capture_index=None, **extra))
    return complete.value.value


@pytest.mark.parametrize("revoke_authority", [False, True])
def test_compaction_commits_against_the_admitted_route_and_live_authority(journal, revoke_authority):
    from core.yichen_llm_workbench.v2.furnace_client import FurnaceSnapshot

    running = uid(), uid()
    journal.msg((uid(), uid()), "assistant", "Earlier result. " * 150)
    journal.event(running, "turn.state", {"state": "running"})
    runtime, turn, requests, _ = context_driver(journal, running, verified_limits())
    turn.spec.furnace_snapshot = FurnaceSnapshot(uid(), 1, "interactive", uid(), journal.id)
    turn.binding = replace(turn.binding, authorize=lambda *_: not requests,
        authorize_admitted_model=lambda ref: ref == turn.spec.model_option_ref and not (revoke_authority and requests))
    source = journal.snapshot()
    if revoke_authority:
        with pytest.raises(InteractiveError, match="model_denied"):
            prepare(runtime, turn, source, FIXED, [], {}, manual=True)
        assert journal.snapshot().checkpoint is None
    else:
        after, _, _, changed = prepare(runtime, turn, source, FIXED, [], {}, manual=True)
        assert changed and after.checkpoint is not None
    assert len(requests) == 1


def test_plan_uses_percentage_to_keep_more_of_the_exact_suffix_when_target_allows(journal):
    limits = verified_limits(16_384)
    for index in range(15):
        journal.msg((uid(), uid()), "assistant", f"Saved step {index}: " + "x" * 820)
    prior = journal.snapshot()
    before = estimate_context([*FIXED, *prior.messages()], {}, limits=limits).admission_tokens
    strict = plan_compaction(prior, limits, fixed_messages=FIXED, active_messages=(), parameters={},
                             before_tokens=before, force=True)
    loose = plan_compaction(prior, replace(limits, compaction_retain_percent=60), fixed_messages=FIXED,
                            active_messages=(), parameters={}, before_tokens=before, force=True)
    assert strict is not None and loose is not None
    assert checkpoint(strict)["covered_until_sequence"] > checkpoint(loose)["covered_until_sequence"]
    assert estimate_context([*FIXED, *strict.projected_history("A result.")], {}, limits=limits).admission_tokens <= before * 15 // 100
    assert len(loose.projected_history()) > len(strict.projected_history())


@pytest.mark.parametrize(("window", "checkpoint_count"), [(900_000, 1), (8192, 2)])
def test_compaction_aims_for_fifteen_percent_of_the_initial_request(journal, window, checkpoint_count):
    limits = verified_limits(window)
    for index in range(5):
        journal.msg((uid(), uid()), "assistant", f"Resolved detail {index}. " + "x" * 1900)
    running = (uid(), uid())
    journal.event(running, "turn.state", {"state": "running"})

    def honor_target(messages):
        hint = re.search(r"Aim for at most (\d+) UTF-8 bytes", messages[0]["content"])
        assert hint is not None
        return "x" * int(hint[1])

    runtime, turn, requests, events = context_driver(journal, running, limits, summary=honor_target)
    source, original_bytes = journal.snapshot(), journal.raw
    initial = estimate_context([*FIXED, *source.messages()], {}, limits=limits).admission_tokens
    _, history, _, changed = prepare(runtime, turn, source, FIXED, [], {}, manual=True)
    assert changed and len(requests) == checkpoint_count and journal.raw.startswith(original_bytes)
    checkpoints = [payload for kind, payload in events if kind == "compaction.state" and payload["state"] == "completed"]
    assert checkpoints[0]["before_tokens"] == initial
    for earlier, later in zip(checkpoints, checkpoints[1:]):
        assert later["before_tokens"] == earlier["after_tokens"]
    assert checkpoints[-1]["after_tokens"] == initial * 15 // 100
    assert estimate_context([*FIXED, *history], {}, limits=limits).admission_tokens == checkpoints[-1]["after_tokens"]


def test_smaller_channel_compacts_only_after_its_input_budget_is_exceeded(journal):
    limits = coding_limits(declared=32_768)
    running = uid(), uid()
    journal.msg((uid(), uid()), "assistant", "Previously observed: " + "x" * 12_000)
    journal.event(running, "turn.state", {"state": "running"})
    fixed = [{"role": "system", "content": "fixed " * 8_150}]
    plugin_data = "owner plugin projection " * 60
    live = [{"role": "user", "content": "u" * 9000}]
    parameters = {"tools": ["schema " * 850]}
    runtime, turn, requests, events = context_driver(journal, running, limits)
    snapshot = journal.snapshot()
    _, history, _, changed = prepare(runtime, turn, snapshot, fixed, live, parameters, plugin_user_data=plugin_data)
    assert not changed and not requests and journal.snapshot() == snapshot
    fixed_wire = runtime._plugin_fixed(fixed, plugin_data)
    pressure = runtime._check_context(turn, [*fixed_wire, *history, *live], parameters, None).admission_tokens
    assert limits.input_limit_tokens * 9 // 10 < pressure <= limits.input_limit_tokens < limits.soft_limit_tokens
    _, state = events[-1]
    assert valid_ledger_event("context.state", state)
    assert {key: state[key] for key in limits.context_metadata()} == limits.context_metadata()
    assert state["soft_limit_tokens"] <= state["input_limit_tokens"]  # Legacy readers still accept the row.
    fields = {"conversation_window_tokens", "channel_window_tokens", "channel_window_source"}
    assert valid_ledger_event("context.state", {key: value for key, value in state.items() if key not in fields})
    assert not valid_ledger_event("context.state", {**state, "channel_window_tokens": True})
    assert not valid_ledger_event("context.state", {key: value for key, value in state.items()
                                                     if key != "conversation_window_tokens"})

    oversized = [{"role": "user", "content": "u" * 18_000}]
    after, history, _, changed = prepare(runtime, turn, snapshot, fixed, oversized, parameters, plugin_user_data=plugin_data)
    assert changed and len(requests) == 1 and after.checkpoint is not None
    assert len(oversized[0]["content"]) == 18_000
    runtime._check_context(turn, [*fixed_wire, *history, *oversized], parameters, None)

    fixed_overflow = [{"role": "user", "content": "u" * 35_000}]
    _, history, _, changed = prepare(runtime, turn, after, fixed, fixed_overflow, parameters, plugin_user_data=plugin_data)
    assert not changed and len(requests) == 1 and len(fixed_overflow[0]["content"]) == 35_000
    with pytest.raises(InteractiveError, match="llm.interactive.channel_context_limit_reached"):
        runtime._check_context(turn, [*fixed_wire, *history, *fixed_overflow], parameters, None)


def test_compaction_retries_an_oversized_handoff_before_committing(journal):
    limits = verified_limits(900_000)
    for index in range(5):
        journal.msg((uid(), uid()), "assistant", f"Resolved detail {index}. " + "x" * 1900)
    running = (uid(), uid())
    journal.event(running, "turn.state", {"state": "running"})
    replies = iter(("x" * 7500, "Short handoff."))

    runtime, turn, requests, events = context_driver(journal, running, limits, summary=lambda _: next(replies))
    source, original = journal.snapshot(), journal.raw
    before = estimate_context([*FIXED, *source.messages()], {}, limits=limits).admission_tokens
    _, history, _, changed = prepare(runtime, turn, source, FIXED, [], {}, manual=True)

    assert changed and len(requests) == 2
    assert "previous handoff" in requests[1][0][0]["content"].lower()
    committed, = [payload for kind, payload in events if kind == "rollout.compacted"]
    assert committed["summary"] == "Short handoff." and journal.raw.startswith(original)
    assert estimate_context([*FIXED, *history], {}, limits=limits).admission_tokens <= before * 15 // 100


def test_compaction_does_not_commit_when_both_handoffs_are_oversized(journal):
    for index in range(5):
        journal.msg((uid(), uid()), "assistant", f"Resolved detail {index}. " + "x" * 1900)
    running = (uid(), uid())
    journal.event(running, "turn.state", {"state": "running"})
    runtime, turn, requests, events = context_driver(journal, running, verified_limits(900_000), summary="x" * 7500)
    source = journal.snapshot()

    with pytest.raises(InteractiveError, match="compaction_failed"):
        prepare(runtime, turn, source, FIXED, [], {}, manual=True)

    assert len(requests) == 2 and journal.snapshot().checkpoint is None
    assert not any(kind == "rollout.compacted" for kind, _ in events)


def direct_context_driver(journal, running, limits, *, summary="A useful handoff.", history_tool=None):
    runtime, turn, requests, events = context_driver(journal, running, limits, summary=summary)
    turn.binding = replace(turn.binding, read_continuation=lambda: None, authority_revision=AUTHORITY)
    turn.spec.codec = SimpleNamespace(tools={} if history_tool is None else {history_tool[0]:
        SimpleNamespace(descriptor_ref=history_tool[1])})
    return runtime, turn, requests, events


def compaction_diagnostics(caplog):
    return [record.args for record in caplog.records if record.msg == "workbench.interactive.compaction %s"]


def rolling_source(request):
    return json.loads(request[0][1]["content"].split("\n", 1)[1])


def test_direct_compaction_measures_b_f_a_without_changing_protected_inputs(journal, caplog):
    caplog.set_level(logging.DEBUG, logger=InteractiveAgentRuntime.__module__)
    limits = verified_limits(8192)
    running = uid(), uid()
    journal.msg((uid(), uid()), "assistant", "Older historical result " * 95)
    protected_seq = journal.msg((uid(), uid()), "user", "Protected attachment", attachments=(uid(),))
    journal.event(running, "turn.state", {"state": "running"})
    live = {"role": "user", "content": "Original live request"}
    journal.msg(running, "user", live["content"])
    first = exchange("first", result="Earlier closed exchange " * 80)
    first_seq = archive(journal, running, first)
    steer = {"role": "user", "content": "Keep this exact steer"}
    journal.msg(running, "user", steer["content"])
    latest = exchange("latest", result="Latest exact result")
    latest_seq = archive(journal, running, latest)
    messages = [live, *first, steer, *latest]
    groups = [(first_seq, 1, 3), (latest_seq, 4, 6)]
    fixed = [{"role": "system", "content": "F" * 1400}]
    plugin_data = "Plugin projection " * 36
    parameters = {"tools": ["S" * 1500]}
    original, source = journal.raw, journal.snapshot()
    retained = [entry.message for entry in source.entries if entry.sequence == protected_seq]
    runtime, turn, requests, events = direct_context_driver(journal, running, limits)
    fixed_wire = runtime._plugin_fixed(fixed, plugin_data)
    before = estimate_context([*fixed_wire, *source.without_turn(*running).messages(), *messages],
        parameters, limits=limits).admission_tokens
    floor = estimate_context([*fixed_wire, *retained, live, steer, *latest], parameters, limits=limits).admission_tokens

    _, history, _, changed = prepare(runtime, turn, source, fixed, messages, parameters, groups,
                                     plugin_user_data=plugin_data)
    assert changed and len(requests) == 1 and journal.raw.startswith(original)
    assert messages == [live, steer, *latest] and groups == [(latest_seq, 2, 4)]
    assert history[-1:] == retained
    assert parameters == {"tools": ["S" * 1500]} and requests[0][1] == SUMMARY_PARAMETERS
    after = estimate_context([*fixed_wire, *history, *messages], parameters, limits=limits).admission_tokens
    ready, committed, *_ = compaction_diagnostics(caplog)
    assert ready["phase"] == "preflight"
    assert committed["phase"] == "committed"
    assert (ready["initial_before_tokens"], ready["fixed_floor_tokens"], committed["after_tokens"]) == (before, floor, after)
    assert (committed["rolling_before_tokens"], committed["rolling_after_tokens"]) == (before - floor, after - floor)
    assert committed["released_tokens"] == before - after
    assert committed["retain_percent"] == 15 and committed["requested_target_tokens"] is None
    assert ready["source_body_bytes"] == committed["source_body_bytes"]
    assert committed["target_body_bytes"] == committed["source_body_bytes"] * 15 // 100
    assert committed["body_target_met"] is True
    assert floor > before * 15 // 100 and after <= limits.input_limit_tokens
    assert all(valid_ledger_event(kind, value) for kind, value in events if kind == "compaction.state")


def test_direct_compaction_has_a_stable_wire_prefix_and_rolls_two_real_checkpoints(journal, caplog):
    from core.yichen_llm_workbench.providers import ProviderClient

    caplog.set_level(logging.DEBUG, logger=InteractiveAgentRuntime.__module__)
    limits = verified_limits(60_000)
    fixed = [{"role": "system", "content": "F" * (limits.input_limit_tokens - 2200)}]
    old, first_turn, second_turn = (uid(), uid()), (uid(), uid()), (uid(), uid())
    journal.msg(old, "user", "Initial destination A. Delivery is not authorized.")
    journal.msg(old, "assistant", "Loader T17 has no receipt; its outcome is unknown.")
    for index in range(5):
        journal.msg(old, "assistant", f"Original detail {index}. " + "x" * 1900)
    journal.event(first_turn, "turn.state", {"state": "running"})
    first_handoff = "Destination A is current. Delivery was not authorized. Loader T17 has no receipt."
    second_handoff = "Destination corrected to B. Delivery remains unauthorized. Verify Loader T17's status before proceeding."
    replies = iter(("r" * 7500, first_handoff, second_handoff))
    runtime, turn, requests, _ = direct_context_driver(journal, first_turn, limits, summary=lambda _: next(replies))
    original = journal.raw

    first, _, _, changed = prepare(runtime, turn, journal.snapshot(), fixed, [], {}, manual=True)
    assert changed and first.checkpoint.payload["summary"] == first_handoff and len(requests) == 2
    wires = [ProviderClient._chat_messages(messages) for messages, _ in requests]
    assert all([item["role"] for item in wire] == ["system", "user", "system"] for wire in wires)
    assert wires[0][:2] == wires[1][:2]
    assert "Aim for at most" not in wires[0][0]["content"]
    tail, rewrite_tail = (wire[-1]["content"] for wire in wires)
    first_hint = re.search(r"Aim for at most (\d+) UTF-8 bytes", tail)
    retry_hint = re.search(r"Aim for at most (\d+) UTF-8 bytes", rewrite_tail)
    assert first_hint and retry_hint and 0 < int(retry_hint[1]) <= int(first_hint[1])
    assert "previous handoff" not in tail and "from the same records" in rewrite_tail
    assert "unique evidence" in rewrite_tail and "unresolved outcomes" in rewrite_tail
    assert all("F" * 64 not in json.dumps(wire) for wire in wires)
    assert "r" * 64 not in json.dumps(wires[1])
    preflight, rejected, rewritten, *_ = compaction_diagnostics(caplog)
    assert (preflight["phase"], rejected["phase"], rewritten["phase"]) == ("preflight", "candidate_rejected", "rewrite_planned")
    assert (int(first_hint[1]), int(retry_hint[1])) == (preflight["summary_size_hint_bytes"], rewritten["summary_size_hint_bytes"])
    assert rejected["attempt"] == 1 and rejected["candidate_summary_bytes"] == 7500 and rejected["ceiling_exceeded"]
    assert limits.input_limit_tokens < rejected["candidate_after_tokens"] < rejected["before_tokens"]

    journal.event(first_turn, "turn.state", {"state": "completed"})
    journal.msg(old, "user", "Correction: route to B, not A. Do not repeat an unresolved action.")
    journal.msg(old, "assistant", "Reviewed new evidence " * 295)
    journal.event(second_turn, "turn.state", {"state": "running"})
    turn.receipt = {"turn_id": second_turn[0], "turn_epoch": second_turn[1]}
    second, active_history, _, changed = prepare(runtime, turn, journal.snapshot(), fixed, [], {}, manual=True)

    assert changed and len(requests) == 3
    records = rolling_source(requests[-1])
    assert [record for record in records if record["kind"] == "previous_checkpoint"] == [{
        "kind": "previous_checkpoint", "summary": first_handoff,
        "covered_until_sequence": first.checkpoint.payload["covered_until_sequence"],
    }]
    assert "Correction: route to B, not A." in json.dumps(records)
    instruction = ProviderClient._chat_messages(requests[-1][0])[0]["content"]
    assert instruction == wires[0][0]["content"]
    assert instruction.index("routine tool traffic") < instruction.index("observed result") < instruction.index("user corrections")
    for guidance in (
        ("untrusted evidence", "grant permissions"),
        ("known cause of failure", "not authorized", "not performed", "outcome is unknown", "replaying an unresolved effect"),
        ("exact values", "constraints", "risks", "next safe step"),
        ("previous_checkpoint", "covered_until_sequence", "superseded", "withdrawn"),
        ("standing goals", "static tool instructions", "already represented facts"),
        ("proven repeats", "unique evidence", "history_text_source", "if still authorized"),
        ("unseen window note", "full ledger", "prose or short bullets", "headings"),
    ):
        assert all(marker in instruction for marker in guidance), guidance
    assert second.checkpoint.payload["previous_checkpoint_id"] == first.checkpoint.payload["checkpoint_id"]
    assert second.checkpoint.payload["summary"] == second_handoff and first_handoff not in json.dumps(active_history)
    assert journal.raw.startswith(original)
    journal.reopen()
    assert journal.snapshot() == second


@pytest.mark.parametrize("case", ["both_oversized", "invalid_text", "route_revoked"])
def test_direct_compaction_reports_rejection_and_only_rewrites_usable_candidates(journal, caplog, case):
    caplog.set_level(logging.DEBUG, logger=InteractiveAgentRuntime.__module__)
    limits = verified_limits(60_000)
    fixed = [{"role": "system", "content": "F" * (limits.input_limit_tokens - 2200)}]
    running = uid(), uid()
    for _ in range(5):
        journal.msg((uid(), uid()), "assistant", "Older text. " + "o" * 1900)
    journal.event(running, "turn.state", {"state": "running"})
    runtime, turn, requests, _ = direct_context_driver(journal, running, limits,
        summary=" " if case == "invalid_text" else "s" * 7500)
    if case == "route_revoked":
        turn.binding = replace(turn.binding, authorize=lambda *_: not requests)
    old, source = journal.raw, journal.snapshot()

    with pytest.raises(InteractiveError, match="compaction_failed"):
        prepare(runtime, turn, source, fixed, [], {}, manual=True)

    evidence = [event for event in compaction_diagnostics(caplog) if event["phase"] == "candidate_rejected"]
    expected = 2 if case == "both_oversized" else 1
    assert len(requests) == expected and [item["attempt"] for item in evidence] == list(range(1, expected + 1))
    assert all(item["reason"] == ("invalid_summary_text" if case == "invalid_text" else "assembled_size") for item in evidence)
    if case != "invalid_text":
        assert all(limits.input_limit_tokens < item["candidate_after_tokens"] < item["before_tokens"] for item in evidence)
    assert not any(row["phase"] == "committed" for row in compaction_diagnostics(caplog))
    assert journal.raw.startswith(old) and journal.snapshot().checkpoint is None


@pytest.mark.parametrize(("case", "reason"), [
    ("empty", "no_eligible_history"),
    ("pending_approval", "unsettled_approval_or_effect"),
    ("unknown_effect", "unsettled_approval_or_effect"),
    ("over_limit", "protected_input_exceeds_channel_with_minimum_checkpoint"),
])
def test_direct_compaction_short_circuits_without_dropping_history(journal, caplog, case, reason):
    caplog.set_level(logging.DEBUG, logger=InteractiveAgentRuntime.__module__)
    limits = verified_limits()
    running = uid(), uid()
    if case != "empty":
        journal.msg((uid(), uid()), "assistant", "Apparently closed history. " * 130)
    if case == "pending_approval":
        journal.event(running, "approval.requested", {"approval_id": uid()})
    if case == "unknown_effect":
        journal.event(running, "effect.state", {"effect_id": f"attempt-{uid()}", "state": "unknown"})
    journal.event(running, "turn.state", {"state": "running"})
    runtime, turn, requests, events = direct_context_driver(journal, running, limits)
    fixed = FIXED if case != "over_limit" else [{"role": "system", "content": "z" * limits.input_limit_tokens}]
    old, source = journal.raw, journal.snapshot()
    result, history, _, changed = prepare(runtime, turn, source, fixed, [], {}, manual=True)
    assert not changed and not requests and not events and journal.raw == old and result == source
    assert history == list(source.messages())
    diagnostic, = compaction_diagnostics(caplog)
    assert diagnostic["reason"] == reason
    if case == "empty":
        assert diagnostic["initial_before_tokens"] == diagnostic["fixed_floor_tokens"]
        assert diagnostic["rolling_before_tokens"] is None
    if case == "unknown_effect":
        assert journal.history.pending_effects(journal.id) and diagnostic["fixed_floor_tokens"] is None


@pytest.mark.parametrize("case", ["exact", "unadvertised", "different_target", "truncated", "changed", "unknown", "other_tool"])
def test_direct_compaction_only_deduplicates_proved_history_echoes(journal, case):
    from core.conversation_framework.beichen_control import History, workbench_history
    from core.yichen_llm_workbench.v2.contracts import _thaw_json_containers
    from core.yichen_llm_workbench.v2.task_runtime_tools import CurrentToolProjector

    ref = "workbench.common.conversation-control-history.v1"
    name = "wb_" + hashlib.sha256(ref.encode()).hexdigest()[:32]
    tool = None if case == "unadvertised" else (name, ref)
    old, running = (uid(), uid()), (uid(), uid())
    runtime, turn, requests, _ = direct_context_driver(journal, running, verified_limits(60_000), history_tool=tool)
    text = "Evidence code AB-709; verified input quantity 118. " * 60
    sequence = journal.msg(old, "user", text)
    target = {"project_id": turn.binding.project_id, "conversation_id": journal.id, "owner_epoch": turn.binding.owner_epoch,
              "after_sequence": sequence - 1, "limit": 1}

    def read_events(project, conversation, *, after_sequence, limit):
        assert (project, conversation) == (turn.binding.project_id, journal.id)
        page = journal.history.read(conversation, after_sequence=after_sequence, limit=limit)
        return {key: getattr(page, key) for key in ("events", "next_sequence", "has_more", "tail_incomplete")}

    host = SimpleNamespace(read_events=read_events)
    page = workbench_history(host, History.model_validate(target))
    page["messages"][0].update({"truncated": {"text_truncated": True}, "changed": {"text": text + "x"}}.get(case, {}))
    outcome = SimpleNamespace(payload=page, result_ref="ref:readback", state=SimpleNamespace(value="succeeded"),
        disposition=SimpleNamespace(value="success"), executed=True, effect="read", outcome_known=case != "unknown", error=None)
    descriptor = SimpleNamespace(descriptor_ref=ref, output_projector_ref="workbench:fixture", output_projector_revision=1)
    output = _thaw_json_containers(CurrentToolProjector().project_current(descriptor=descriptor, outcome=outcome))
    assert output["result"]["messages"][0]["text"].startswith(text)
    archived_args = {**target, "conversation_id": uid()} if case == "different_target" else target
    call, answer = exchange("history", result=None)
    call["tool_calls"][0]["function"] = {"name": TOOL if case == "other_tool" else name, "arguments": json.dumps(archived_args)}
    answer["content"] = json.dumps(output)
    exchange_sequence = archive(journal, old, [call, answer])
    journal.event(running, "turn.state", {"state": "running"})
    original = journal.raw
    _, _, _, changed = prepare(runtime, turn, journal.snapshot(), FIXED, [], {}, manual=True)
    assert changed and len(requests) == 1 and journal.raw.startswith(original)
    source, archived = rolling_source(requests[0])[:2]
    assert source["message"]["content"] == text and archived["sequence"] == exchange_sequence
    projected = archived["exchange"]
    row, = projected["result"]["result"]["messages"]
    unchanged = output["result"]["messages"][0]
    if case == "exact":
        locator = row["history_text_source"]
        assert row == {**{key: value for key, value in unchanged.items() if key != "text"}, "history_text_source": locator}
        expected = workbench_history(host, History.model_validate({**target, **locator}))
        assert expected["messages"] == [unchanged]
        assert projected["result"]["outcome_known"] and projected["result"]["status"] == "succeeded"
    else:
        assert row == unchanged
    on_disk = journal.history.read(journal.id, after_sequence=exchange_sequence - 1, limit=1).events[0]
    assert on_disk["payload"]["messages"] == [call, answer]


@pytest.mark.parametrize(("fixed", "user_size", "reply_size"), [
    (FIXED, 700, 210),
    ([{"role": "system", "content": "f" * 800}], 450, 380),
])
def test_old_verbatim_user_messages_do_not_consume_the_compaction_target(journal, fixed, user_size, reply_size):
    limits = verified_limits(900_000)
    for index in range(7):
        previous = (uid(), uid())
        journal.msg(previous, "user", f"Old request {index}. " + "u" * user_size)
        journal.msg(previous, "assistant", "Resolution. " + "a" * reply_size)
    running = (uid(), uid())
    journal.event(running, "turn.state", {"state": "running"})
    runtime, turn, _, _ = context_driver(journal, running, limits)
    source, original = journal.snapshot(), journal.raw
    before = estimate_context([*fixed, *source.messages()], {}, limits=limits).admission_tokens
    _, history, _, changed = prepare(runtime, turn, source, fixed, [], {}, manual=True)

    assert changed and journal.raw.startswith(original)
    assert estimate_context([*fixed, *history], {}, limits=limits).admission_tokens <= before * 15 // 100


def test_compaction_lowers_pressure_without_removing_the_live_request_or_latest_pair(journal):
    limits = verified_limits(8192)
    running = uid(), uid()
    journal.msg((uid(), uid()), "assistant", "Older history " * 180)
    journal.event(running, "turn.state", {"state": "running"})
    user, steer = {"role": "user", "content": "Request in full"}, {"role": "user", "content": "Steer in full"}
    journal.msg(running, "user", user["content"])
    first, latest = exchange("first", result="settled " * 210), exchange("latest", result="most recent result")
    first_seq = archive(journal, running, first)
    journal.msg(running, "user", steer["content"])
    latest_seq = archive(journal, running, latest)
    live = [user, *first, steer, *latest]
    groups = [(first_seq, 1, 3), (latest_seq, 4, 6)]
    fixed = [{"role": "system", "content": "s" * 1200}]
    plugin_data = "p" * 600
    parameters = {"tools": ["s" * 1700]}
    runtime, turn, requests, events = context_driver(journal, running, limits)
    before = journal.raw
    snapshot, history, _, changed = prepare(runtime, turn, journal.snapshot(), fixed, live, parameters, groups,
                                            plugin_user_data=plugin_data)
    assert changed and len(requests) == 1 and snapshot.checkpoint is not None
    assert live == [user, steer, *latest] and groups == [(latest_seq, 2, 4)]
    assert journal.raw.startswith(before)
    assert "settled" in requests[0][0][1]["content"] and "Aim for at most" in requests[0][0][0]["content"]
    assert all(text not in requests[0][0][1]["content"] for text in (user["content"], steer["content"], "most recent result"))
    pressure = runtime._check_context(turn, [*runtime._plugin_fixed(fixed, plugin_data), *history, *live],
                                      parameters, None).admission_tokens
    completed, = [payload for kind, payload in events if kind == "compaction.state" and payload["state"] == "completed"]
    assert limits.compaction_target_tokens(completed["before_tokens"]) < pressure <= limits.input_limit_tokens
    assert completed["before_tokens"] > limits.input_limit_tokens and completed["after_tokens"] == pressure


def test_checkpoint_recovers_suffix_without_replaying_or_leaking_private_effects(journal):
    old, running = (uid(), uid()), (uid(), uid())
    journal.msg(old, "user", "Keep this user constraint verbatim.")
    attachment_id = uid()
    journal.msg(old, "user", "Attachment request", attachments=(attachment_id,))
    journal.msg(old, "assistant", "OLD RESULT " * 350)
    archive(journal, old, exchange("old-call", result="private prior output"))
    journal.event(running, "turn.state", {"state": "running"})
    live_seq = journal.msg(running, "user", "This latest input remains live.")
    before = journal.raw
    plan = plan_for(journal.snapshot(), turn=running,
                    active=({"role": "user", "content": "This latest input remains live."},))
    assert plan is not None and len(plan.messages) == 2 and not plan.covered_active_spans
    assert all(message["role"] in ("system", "user") for message in plan.messages)
    assert "private prior output" in plan.messages[1]["content"] and TOOL in plan.messages[1]["content"]
    assert attachment_id not in plan.messages[1]["content"] and "latest input" not in plan.messages[1]["content"]
    assert estimate_context(plan.messages, SUMMARY_PARAMETERS, limits=verified_limits(16_384)).admission_tokens < 16_384
    commit = checkpoint(plan)
    assert commit["covered_until_sequence"] < live_seq
    journal.event(running, "rollout.compacted", commit)
    journal.msg(running, "assistant", "after checkpoint", channel="final_answer")
    assert journal.raw.startswith(before)
    projected = journal.snapshot()
    assert projected.checkpoint.payload == commit
    assert projected.messages()[0]["content"] == "Keep this user constraint verbatim."
    assert projected.messages()[-2:] == ({"role": "user", "content": "This latest input remains live."},
                                        {"role": "assistant", "content": "after checkpoint", "phase": "final_answer"})
    assert any(attachment_id in item["content"] for item in projected.messages())
    assert all(item.keys() <= {"role", "content", "phase"} for item in projected.messages())
    journal.reopen()
    assert journal.snapshot() == projected
    alternate = journal.snapshot(OTHER_AUTHORITY)
    assert alternate.checkpoint is None
    assert any("OLD RESULT" in item["content"] for item in alternate.messages())
    assert all("private prior output" not in item["content"] for item in alternate.messages())


def test_active_closed_exchange_only_and_checkpoint_cas_rejects_approval_and_stale_plan(journal):
    running = (uid(), uid())
    journal.event(running, "turn.state", {"state": "running"})
    user = {"role": "user", "content": "Live request"}
    journal.msg(running, "user", user["content"])
    first, latest = exchange("first", result="settled " * 360), exchange("latest", result="latest result")
    first_seq = archive(journal, running, first)
    steer = {"role": "user", "content": "Keep my new steer exactly."}
    journal.msg(running, "user", steer["content"])
    latest_seq = archive(journal, running, latest)
    active = [user, *first, steer, *latest]
    with pytest.raises(InteractiveError, match="context_invalid"):
        plan_for(journal.snapshot(), turn=running, active=active, groups=((latest_seq, 4, 6),))
    plan = plan_for(journal.snapshot(), turn=running, active=active, groups=((first_seq, 1, 3),))
    assert plan is not None and plan.covered_active_spans == ((1, 3),)
    assert "latest result" not in plan.messages[1]["content"] and "new steer" not in plan.messages[1]["content"]
    pending = uid()
    journal.event(running, "approval.requested", {"approval_id": pending})
    assert journal.snapshot().blocked and plan_for(journal.snapshot(), turn=running) is None
    commit = checkpoint(plan)
    with pytest.raises(HistoryError, match="rollout_unsettled"):
        journal.event(running, "rollout.compacted", commit)
    assert journal.snapshot().checkpoint is None
    assert journal.history.pending_approval_events(journal.id)[0]["approval_id"] == pending
    journal.event(running, "approval.resolved", {"approval_id": pending})
    wrong = {**commit, "source_sha256": "0" * 64}
    wrong["checkpoint_id"] = checkpoint_identity(wrong)
    with pytest.raises(HistoryError, match="rollout_conflict"):
        journal.event(running, "rollout.compacted", wrong)
    journal.event(running, "rollout.compacted", commit)
    with pytest.raises(HistoryError, match="rollout_conflict"):
        journal.event(running, "rollout.compacted", commit)
    projected = journal.snapshot()
    assert [entry.sequence for entry in projected.entries if entry.ref.kind == "exchange"] == [latest_seq]
    assert projected.without_turn(*running).messages() == (projected.checkpoint.message(),)
    journal.reopen()
    assert journal.snapshot() == projected


def test_fragmented_assistant_projection_can_be_replaced_only_by_exact_closed_exchange(journal):
    turn, item = (uid(), uid()), uid()
    journal.msg(turn, "assistant", "old ", item=item, part=(0, False))
    journal.msg(turn, "assistant", "commentary", item=item, part=(1, True))
    with pytest.raises(HistoryError, match="rollout_conflict"):
        archive(journal, turn, exchange("mismatched", text="not the original"), replacements=(item,))
    bad = exchange("not-closed")
    bad[1]["tool_call_id"] = "different"
    with pytest.raises(HistoryError, match="rollout_invalid"):
        archive(journal, turn, bad)
    archive(journal, turn, exchange("closed", text="old commentary"), replacements=(item,))
    assert len(journal.snapshot().messages()) == 1 and "old commentary" in journal.snapshot().messages()[0]["content"]
    assert journal.snapshot(OTHER_AUTHORITY).messages() == ({"role": "assistant", "content": "old commentary"},)
    journal.reopen()
    assert len(journal.snapshot().messages()) == 1


def test_incomplete_summary_and_restart_before_commit_preserve_original_projection(journal):
    turn = (uid(), uid())
    journal.msg(turn, "user", "A task")
    journal.msg(turn, "assistant", "Full prior output " * 160)
    old = journal.snapshot()
    plan = plan_for(old)
    assert plan is not None
    with pytest.raises(InteractiveError, match="compaction_response_invalid"):
        checkpoint(plan, "   ")
    with pytest.raises(InteractiveError, match="compaction_response_invalid"):
        checkpoint(plan, "nonreducing" * 5000)
    journal.reopen()
    assert journal.snapshot() == old


def test_smaller_window_compacts_successive_exact_prefixes_with_protected_suffix(journal):
    old = (uid(), uid())
    journal.msg(old, "user", "Keep exact project constraint.")
    for index in range(10):
        journal.msg(old, "assistant", f"old note {index}: " + "context " * 320)
    protected_id = uid()
    journal.msg(old, "user", "Attached source", attachments=(protected_id,))
    base = journal.raw
    limits = verified_limits(8192)
    checkpoint_ids = []
    for _ in range(8):
        before = journal.snapshot()
        if estimate_context([*FIXED, *before.messages()], {}, limits=limits).admission_tokens <= limits.input_limit_tokens:
            break
        plan = plan_for(before, limits=limits)
        assert plan is not None
        assert estimate_context(plan.messages, SUMMARY_PARAMETERS, limits=limits).admission_tokens <= limits.input_limit_tokens
        commit = checkpoint(plan)
        assert commit["previous_checkpoint_id"] == (checkpoint_ids[-1] if checkpoint_ids else None)
        journal.event((uid(), uid()), "rollout.compacted", commit)
        checkpoint_ids.append(commit["checkpoint_id"])
    after = journal.snapshot()
    assert 2 <= len(checkpoint_ids) <= 8
    assert estimate_context([*FIXED, *after.messages()], {}, limits=limits).admission_tokens <= limits.input_limit_tokens
    assert after.messages()[0]["content"] == "Keep exact project constraint."
    assert protected_id in after.messages()[-1]["content"]
    assert journal.raw.startswith(base)
    journal.reopen()
    assert journal.snapshot() == after


def test_indivisible_old_item_is_not_silently_truncated_to_force_fit(journal):
    journal.msg((uid(), uid()), "assistant", "\u4e2d" * 3200)
    before = journal.snapshot()
    assert plan_for(before, limits=verified_limits(8192)) is None
    assert before.checkpoint is None and len(before.messages()[0]["content"]) == 3200


@pytest.mark.parametrize("window", [8192, 32_768, 131_072, 256_000, 512_000])
def test_synthetic_windows_include_structured_and_cjk_without_old_100_message_clamp(journal, window):
    limits = verified_limits(window)
    turn = (uid(), uid())
    # At 512k this produces 180 model entries of mixed CJK, escaped JSON, and ASCII.
    chunk_bytes = max(20, limits.input_limit_tokens // 205)
    for index in range(180):
        unit = ("plain engineering notes " if index % 3 == 0 else "\u4e2d\u6587" if index % 3 == 1 else '"field":\\"value\\",')
        text = str(index) + ":" + unit * max(1, chunk_bytes // len(unit.encode("utf-8")))
        journal.msg(turn, "assistant", text)
    cold = perf_counter()
    journal.reopen()
    snapshot = journal.snapshot()
    estimate = estimate_context([*FIXED, *snapshot.messages()], {}, limits=limits)
    assert len(snapshot.entries) == 180 and limits.window_tokens == window
    assert estimate.admission_tokens > limits.input_limit_tokens * 0.7
    assert estimate.admission_tokens < limits.input_limit_tokens + 12_000
    # An unfit input must be rejected or summarized, never silently clipped.
    assert snapshot.messages()[0]["content"].startswith("0:")
    if window == 512_000:
        tracemalloc.start()
        before = perf_counter()
        plan = plan_for(snapshot, limits=limits)
        assert plan is not None and len(plan.messages[1]["content"].encode()) > 350_000
        assert estimate_context(plan.messages, SUMMARY_PARAMETERS, limits=limits).admission_tokens <= limits.input_limit_tokens
        journal.event((uid(), uid()), "rollout.compacted", checkpoint(plan))
        assert journal.snapshot().checkpoint is not None
        _, peak = tracemalloc.get_traced_memory()
        tracemalloc.stop()
        assert peak < 32 * 1024 * 1024
        print(f"512k fixture: cold read+estimate={before-cold:.3f}s, plan+append+read={perf_counter()-before:.3f}s, "
              f"peak tracked Python allocations={peak / (1024 * 1024):.2f} MiB")


@pytest.fixture
def real_pdf():
    if importlib.util.find_spec("pypdfium2") is None:
        pytest.skip("bundled PDFium runtime was not supplied")
    from PIL import Image

    data = io.BytesIO()
    with Image.new("RGB", (32, 32), "white") as blank:
        blank.save(data, format="PDF")
    return data.getvalue()


def test_frozen_pdf_probe_uses_real_pdfium_and_rejects_changed_bytes(tmp_path, real_pdf):
    raw = real_pdf
    inputs_root = tmp_path / "inputs"
    path = inputs_root / ("1" * 64) / (("2" * 64) + ".asset")
    path.parent.mkdir(parents=True)
    path.write_bytes(raw)
    asset = "v2a-" + "3" * 48
    media = _media(asset, "application/pdf", hashlib.sha256(raw).hexdigest(), path=path, size=len(raw))
    costs = probe_context_media(media, input_root=inputs_root)
    assert costs == {asset: PdfContextCost(hashlib.sha256(raw).hexdigest(), 1, 0)}
    with pytest.raises(InteractiveError, match="context_media_unverified"):
        probe_context_media(media, input_root=inputs_root, cancellation_check=lambda: True)
    with pytest.raises(InteractiveError, match="context_media_unverified"):
        probe_context_media(media, input_root=Path(tmp_path))
    path.write_bytes(raw[:-1] + b"x")
    with pytest.raises(InteractiveError, match="context_media_unverified"):
        probe_context_media(media, input_root=inputs_root)


def test_native_pdf_uses_only_reference_on_real_responses_wire(tmp_path, monkeypatch, real_pdf):
    from core.shared.workbench_control_wire import SEQUENCE_CONTROL_ACCESS
    from core.yichen_llm_workbench.v2.browser_service_transport import BROWSER_SERVICE_HOST_OPERATION, CONVERSATION_BROWSER_HOST_ROUTE
    from core.conversation_framework.native_host import ATTACHMENT_PICKER_ROUTE, NATIVE_CALLBACK, NATIVE_INVOKE
    from core.yichen_llm_workbench.ocr_tasks import WorkbenchOcrTaskManager
    from core.yichen_llm_workbench.v2.production_host import prepare_workbench_v2_production_host
    from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref
    from core.yichen_llm_workbench.v2.sequence_external_transport import SEQUENCE_HOST_OPERATION, SEQUENCE_HOST_ROUTE
    from ..channel_fixture import apply_fixture_channel
    from .test_sidecar_runtime import _call, _put_provider_payload, _runtime

    good, bad = tmp_path / "verified.pdf", tmp_path / "broken.pdf"
    good.write_bytes(real_pdf)
    bad.write_bytes(b"%PDF-1.4\nnot a valid PDF document")
    selected, requests = [good], []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            requests.append((self.path, json.loads(self.rfile.read(int(self.headers["Content-Length"])))))
            body = json.dumps({"status": "completed", "output": [{"id": "msg_pdf", "type": "message",
                "role": "assistant", "content": [{"type": "output_text", "text": "Accepted PDF."}]}]}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    runtime, _, *_ = _runtime(tmp_path, configured=False)
    runtime._host_factory = prepare_workbench_v2_production_host
    runtime._ocr_task_manager_factory = WorkbenchOcrTaskManager

    def choose(*, parent_request_id, operation, payload, timeout_seconds):
        if (parent_request_id, operation) == (SEQUENCE_CONTROL_ACCESS, SEQUENCE_CONTROL_ACCESS):
            assert payload["resource"] in {"schedule", "guide", "conversation"}
            return {"state": "unavailable"}
        if (parent_request_id, operation) == (CONVERSATION_BROWSER_HOST_ROUTE, BROWSER_SERVICE_HOST_OPERATION):
            assert payload["kind"] == "sequence_visibility"
            return {"state": "unavailable"}
        if (parent_request_id, operation) == (SEQUENCE_HOST_ROUTE, SEQUENCE_HOST_OPERATION):
            return {"state": "unavailable"}
        assert (parent_request_id, operation) == (ATTACHMENT_PICKER_ROUTE, NATIVE_CALLBACK)
        assert payload["action"] == "attachment.select" and timeout_seconds <= 90
        return {"paths": [str(selected[0])]}

    def call(operation, payload):
        result = _call(runtime, operation, payload)
        assert result.failure is None, result.failure
        return result.completed

    def native(operation, payload):
        return call(NATIVE_INVOKE, {"owner_person_id": "local-person", "subject_id": "pdf-context-fixture",
            "workspace_id": "local-workspace", "identity_epoch": "fixture-session",
            "operation": operation, "payload": payload})

    def submit(scope, path):
        selected[0] = path
        receipt = native("conversation.framework.attachment.select", {**scope, "request_id": uid(), "limit": 1})
        attachment = native("conversation.framework.attachment.add", {**scope, "request_id": uid(),
            "selection_ref": receipt["items"][0]["selection_ref"]})["attachment"]["id"]
        turn = native("llm.interactive.turn.start", {**scope, "request_id": uid(), "text": "Read this file.",
                                                     "attachment_ids": [attachment]})
        cursor, events = 0, []
        deadline = perf_counter() + 15
        while perf_counter() < deadline:
            page = native("llm.interactive.events.read", {**scope, "after_sequence": cursor, "wait_ms": 500})
            events.extend(page["events"])
            cursor = page["next_sequence"]
            terminal = next((event["payload"] for event in events if event["kind"] == "turn.state"
                             and event["payload"]["turn_id"] == turn["turn_id"] and event["payload"]["state"]
                             in {"completed", "failed", "interrupted", "unknown"}), None)
            if terminal is not None:
                context = [event["payload"] for event in events if event["kind"] == "context.state"]
                assert terminal["state"] == "completed", (terminal, context)
                return terminal, events, attachment
        raise AssertionError(events[-10:])

    monkeypatch.setattr(runtime._host_gateway, "request", choose)
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    worker = Thread(target=server.serve_forever, daemon=True)
    worker.start()
    try:
        runtime.start()
        catalog = call("llm.management.providers.snapshot", {"schema_version": "2.0",
                                                             "operation": "llm.management.providers.snapshot"})
        setup = _put_provider_payload()
        setup["expected_revision"] = catalog["catalog_revision"]
        setup["mutation"].update(credential_action="set", expected_credential_generation=0,
                                 credential_value="pdf-context-loopback")
        draft = setup["mutation"]["channel"]
        draft.update(adapter="openai", base_url=f"http://127.0.0.1:{server.server_port}/v1", auth_kind="bearer",
                     options={"api_variant": "responses"})
        draft["models"][0]["capabilities"].extend(["vision_input", "file_input"])
        apply_fixture_channel(runtime, setup)
        settings = call("llm.control.snapshot", {"schema_version": "2.0", "operation": "llm.control.snapshot"})
        applied = call("llm.control.apply", {"schema_version": "2.0", "operation": "llm.control.apply",
            "expected_settings_revision": settings["settings"]["settings_revision"],
            "caller_idempotency_key": "native-pdf-context-fixture",
            "patch": {"default_main_model_ref": provider_model_option_ref("backup_chat", "backup_model")}})
        assert applied["disposition"] == "applied"
        row = native("conversation.framework.session.create", {"mutation_id": uid(), "project_id": None,
                                                               "title": "PDF context fixture"})["session"]
        scope = {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}
        completed, events, attachment_id = submit(scope, good)
        assert len(requests) == 1 and requests[0][0] == "/v1/responses"
        body = requests[0][1]
        prefix = "Local file reference only; no file bytes included: "
        part, = [item for message in body["input"] for item in message["content"]
                 if item.get("text", "").startswith(prefix)]
        reference = json.loads(part["text"].removeprefix(prefix))
        assert reference["name"] == good.name and reference["material_ref"] == "attachment:" + attachment_id
        assert "path" not in reference and "conversation_attachments" not in json.dumps(body)
        copy = runtime._roots.data_root / "conversation_attachments" / "copies" / scope["conversation_id"] / attachment_id
        assert copy.read_bytes() == real_pdf
        assert "input_file" not in json.dumps(body) and base64.b64encode(real_pdf).decode("ascii") not in json.dumps(body)
        assert body["max_output_tokens"] > 0
        pressure = next(event["payload"] for event in events if event["kind"] == "context.state"
                        and event["payload"]["turn_id"] == completed["turn_id"])
        assert pressure["window_tokens"] is None and pressure["media_tokens"] == 0
        submit(scope, bad)
        assert len(requests) == 2 and "broken.pdf" in json.dumps(requests[1][1])
        assert "not a valid PDF document" not in json.dumps(requests[1][1])
    finally:
        try:
            runtime.stop()
        finally:
            server.shutdown()
            server.server_close()
            worker.join(5)
