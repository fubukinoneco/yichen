"""Offline repair across the real Furnace and interactive Workbench effect owners."""

import json
from dataclasses import replace
from pathlib import Path
from shutil import copytree
from threading import Event
from uuid import uuid4

import httpx
import pytest

from core.llm_core.channel_registry import channel_safety_projection
from core.llm_core.contracts import Operation, VOLCENGINE_CODING_OPENAI_BASE_URL
from core.llm_core.search_channels import BeichenSearchChannels
from core.yichen_llm_workbench.bootstrap_roots import WorkbenchRoots
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime
from core.yichen_llm_workbench.v2.tools.data_chart import DATA_CHART_DESCRIPTOR_REF
from tests.yichen_llm_workbench.v2.test_interactive_shared_runtime import _ConversationFixture
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call

from .test_furnace_private import _mock_openai_wire, _row, _setup
from .test_furnace_workbench_consumer import _Relay


_GUIDE = {"action": "read_guide", "chart_type": "reading"}
_GENERAL_GUIDE = {"action": "read_guide"}
_PRIVATE_MALFORMED_ARGUMENTS = '{"private-malformed-argument":'
_PRIVATE_SCHEMA_FIELD = "private-schema-invalid"
_OVERSIZED_ARGUMENT_TEXT = 'private oversized value: ' + '"' * 17_000
_NO_TOOL_EXECUTED = "Workbench did not execute any tool call from those responses."
_FEEDBACK = "Workbench protocol feedback (not user authorization)"
_REPLIES = {
    "corrected": ("initial", "malformed_batch", "corrected", "final"),
    "streamed": ("initial", "malformed", "corrected", "final"),
    "streamed_repeated": ("malformed", "duplicate_arguments"),
    "schema_corrected": ("schema", "corrected", "final"),
    "schema_denied": ("schema", "denied", "final"),
    "repeated": ("malformed", "duplicate_arguments"),
    "repeated_schema": ("schema", "schema"),
    "provider_then_schema": ("malformed", "schema"),
    "schema_then_provider": ("schema", "malformed"),
    "batch_corrected": ("valid_batch", "corrected", "final"),
    "later_repair": ("valid_batch", "corrected", "valid_batch", "corrected_again", "malformed", "final"),
    "batch_repeated": ("valid_batch", "valid_batch"),
    "batch_then_schema": ("valid_batch", "schema"),
    "schema_then_batch": ("schema", "valid_batch"),
    "deepseek_without_reasoning": ("corrected", "final"),
    "deepseek_legacy_model_option": ("corrected", "final"),
    "deepseek_truncated": ("malformed", "final"),
    "deepseek_streamed_truncated": ("malformed", "final"),
    "deepseek_truncated_twice": ("malformed", "malformed"),
    "deepseek_valid_cutoff": ("cutoff", "corrected", "final"),
    "deepseek_streamed_cutoff_batch": ("cutoff_batch", "malformed"),
    "deepseek_large_arguments": ("oversized", "corrected", "final"),
    "deepseek_content_filtered": ("filtered",),
    "deepseek_text_length": ("text_length",),
    "deepseek_long_repair": ("initial", "valid_batch", "corrected", "malformed", "corrected_again", "final"),
    "deepseek_loop_corrected": ("initial", "repeat_1", "repeat_2", "final"),
    "deepseek_loop_ignored": ("initial", "repeat_1", "repeat_2", "repeat_3"),
    "deepseek_custom_output": ("corrected", "final"),
    "configured_context_window": ("corrected", "final"),
    "configured_chat_output_alias": ("corrected", "final"),
    "reused_call": ("initial", "schema_reused"),
    "unknown_tool": ("unknown_tool",),
    "unrelated": ("unrelated",),
    "cancelled": ("malformed",),
    "revoked": ("malformed",),
}


class _Conversation(_ConversationFixture):
    def issue_binding(self, project, conversation):
        binding = replace(super().issue_binding(project, conversation), publish_live_items=lambda *_: None)
        if hasattr(self, "output_cap"):
            binding = replace(binding, read_interactive_limits=lambda: (15, self.output_cap))
        self.issued.add(binding)
        return binding

    def authorize(self, action, ref, arguments):
        if action == "tool":
            return ref == DATA_CHART_DESCRIPTOR_REF and arguments in (_GUIDE, _GENERAL_GUIDE)
        return super().authorize(action, ref, arguments)


@pytest.mark.parametrize("scenario", _REPLIES)
def test_interactive_tool_argument_repair_is_a_new_bounded_sample(tmp_path, monkeypatch, request, scenario):
    replies = _REPLIES[scenario]
    should_repair = any(item in {"malformed", "malformed_batch", "schema", "valid_batch", "oversized", "cutoff", "cutoff_batch"}
                        for item in replies) and scenario not in {"cancelled", "revoked"}
    shape_first = replies[0] == "valid_batch"
    long_repair = scenario == "deepseek_long_repair"
    streamed = scenario in {"streamed", "streamed_repeated", "deepseek_streamed_truncated", "deepseek_long_repair",
                            "deepseek_streamed_cutoff_batch"}
    deepseek_truncated = scenario in {"deepseek_truncated", "deepseek_streamed_truncated", "deepseek_truncated_twice",
                                      "deepseek_streamed_cutoff_batch"}
    settled_cutoff = replies[0] in {"cutoff", "cutoff_batch"}
    oversized = replies[0] == "oversized"
    tool_loop = scenario.startswith("deepseek_loop_")
    configured = scenario in {"configured_context_window", "configured_chat_output_alias"}
    custom_output = 12_000 if scenario == "deepseek_custom_output" else None
    sent = []
    at_provider, release = Event(), Event()

    def wire(http_request):
        sample = json.loads(http_request.content)
        sent.append(sample)
        reply = replies[len(sent) - 1]
        if reply == "unrelated":
            return httpx.Response(200, json={"unrecognized": _PRIVATE_MALFORMED_ARGUMENTS})
        if scenario in {"cancelled", "revoked"}:
            at_provider.set()
            assert release.wait(5)
        if reply == "final":
            message, finish = {"content": "Guide read after correction."}, "stop"
        elif reply == "text_length":
            message, finish = {"content": "Partial answer without a tool."}, "length"
        else:
            schema_invalid = json.dumps({**_GUIDE, _PRIVATE_SCHEMA_FIELD: True})
            call_id, arguments = {
                "initial": ("initial", json.dumps(_GUIDE)),
                "repeat_1": ("repeat_1", json.dumps(dict(reversed(tuple(_GUIDE.items()))))),
                "repeat_2": ("repeat_2", json.dumps(_GUIDE)),
                "repeat_3": ("repeat_3", json.dumps(_GUIDE)),
                "corrected": ("corrected", json.dumps(_GUIDE)),
                "corrected_again": ("corrected_again", json.dumps(_GENERAL_GUIDE)),
                "malformed": ("rejected", _PRIVATE_MALFORMED_ARGUMENTS),
                "malformed_batch": ("rejected", _PRIVATE_MALFORMED_ARGUMENTS),
                "valid_batch": ("rejected", json.dumps(_GUIDE)),
                "cutoff": ("rejected", json.dumps(_GUIDE)),
                "cutoff_batch": ("rejected", json.dumps(_GUIDE)),
                "oversized": ("rejected", json.dumps({**_GUIDE, "extra": _OVERSIZED_ARGUMENT_TEXT})),
                "filtered": ("rejected", json.dumps(_GUIDE)),
                "duplicate_arguments": ("rejected", '{"action":"read_guide","action":"write","chart_type":"reading"}'),
                "schema": ("rejected", schema_invalid),
                "schema_reused": ("initial", schema_invalid),
                "denied": ("denied", json.dumps({"action": "read_guide", "chart_type": "bar"})),
                "unknown_tool": ("rejected", json.dumps(_GUIDE)),
            }[reply]
            [tool] = sample["tools"]
            name = "not_advertised" if reply == "unknown_tool" else tool["function"]["name"]
            message, finish = {"tool_calls": [{"id": call_id, "type": "function", "function": {
                "name": name, "arguments": arguments,
            }}]}, "tool_calls"
            if reply == "cutoff":
                message["content"] = "Partial progress delivered without streaming."
            if reply in {"cutoff", "cutoff_batch"} or (deepseek_truncated and reply == "malformed"):
                finish = "length"
            elif reply == "filtered":
                finish = "content_filter"
            if reply in {"malformed_batch", "valid_batch", "cutoff_batch"}:
                message["tool_calls"].insert(0, {"id": "unexecuted-sibling", "type": "function", "function": {
                    "name": tool["function"]["name"], "arguments": json.dumps(_GUIDE),
                }})
        if sample["stream"]:
            if message.get("tool_calls"):
                for index, call in enumerate(message["tool_calls"]):
                    call["index"] = index
            frame = {"id": "chat", "choices": [{"index": 0, "delta": message, "finish_reason": finish}]}
            frames = [frame]
            if message.get("tool_calls"):
                frames.insert(0, {"id": "chat", "choices": [{"index": 0, "finish_reason": None,
                    "delta": {"content": f"Temporary model progress {len(sent)}."}}]})
            if deepseek_truncated and reply == "malformed":
                function = message["tool_calls"][0]["function"]
                arguments = function["arguments"]
                function["arguments"] = arguments[:11]
                frame["choices"][0]["finish_reason"] = None
                frames.append({"id": "chat", "choices": [{"index": 0, "finish_reason": finish,
                    "delta": {"tool_calls": [{"index": 0, "function": {"arguments": arguments[11:]}}]}}]})
            return httpx.Response(200, headers={"content-type": "text/event-stream"},
                                  content="".join(f"data: {json.dumps(frame)}\n\n" for frame in frames) + "data: [DONE]\n\n")
        return httpx.Response(200, json={"choices": [{"message": message, "finish_reason": finish}]})

    channel_id, model_id, provider_model = "volcengine", "ark-code-latest", "ark-code-latest"
    if scenario.startswith("deepseek_"):
        from core.llm_core.remote_call.http_transport import HttpTransport
        from core.llm_core.remote_call.providers.deepseek import adapter

        channel_id, model_id, provider_model = "deepseek", "deepseek-flash", "deepseek-flash"
        if scenario == "deepseek_legacy_model_option":
            model_id, provider_model = "deepseek_flash", "deepseek-v4-flash"
        monkeypatch.setattr(adapter, "HttpTransport", lambda **kwargs: HttpTransport(
            **kwargs, transport=httpx.MockTransport(wire)))
    else:
        _mock_openai_wire(monkeypatch, wire)
    if configured:
        channel_id, model_id, provider_model = "openai", "configured", "private-physical-model"
    endpoint = "https://api.deepseek.com" if channel_id == "deepseek" else VOLCENGINE_CODING_OPENAI_BASE_URL
    options = {"api_variant": "openai_chat_completions", "workbench_interactive_chat_sse": streamed}
    if configured:
        endpoint = "https://configured.example/v1"
        options["model_context_window_tokens"] = {model_id: 64_000}
    channel = _row(channel_id, model=model_id, endpoint=endpoint,
                   operations={Operation.CHAT}).model_copy(update={"channel_role": "chat", "provider_id": channel_id,
                       "adapter": channel_id, "options": options})
    channel.models[0].provider_model = provider_model
    if scenario == "configured_chat_output_alias":
        channel.models[0].default_parameters = {"max_completion_tokens": 90_000}
    if channel_id == "deepseek":
        channel.models[0].capabilities = {"tool_calling"}
        if streamed:
            channel.models[0].capabilities.add("streaming")
    owner, core, core_gateway, checkpoint, _, _ = _setup(tmp_path, monkeypatch, [channel], stub=False)
    owner_diagnostics = []
    if deepseek_truncated:
        monkeypatch.setattr(core.debug, "emit", owner_diagnostics.append)
    request.addfinalizer(core_gateway.stop)
    request.addfinalizer(owner.close)
    relay = _Relay(owner, checkpoint)
    host_gateway = SidecarHostGateway()
    monkeypatch.setattr(host_gateway, "request", relay.request)
    source, resources = Path(__file__).resolve().parents[2], tmp_path / "resources"
    for resource in ("core/yichen_llm_workbench/config", "tool_packages/browser.service",
                     "tool_packages/beichen.target", "tool_packages/resource_index.structure"):
        copytree(source / resource, resources / resource)
    roots = WorkbenchRoots.resolve(str(tmp_path / "workbench"), str(resources),
        channel_config_root=str(core.config_store.channel_config_root),
        search_channel_config=str(tmp_path / "search" / "channels.json"),
        channel_permit_root=str(tmp_path / "channel-permits"))
    runtime = WorkbenchV2SidecarRuntime(roots, session_token="s" * 64, host_gateway=host_gateway,
        interactive_framework_factory=lambda *, roots, model_options, tool_options:
            _Conversation(roots.data_root.parent / "conversation", model_options))
    request.addfinalizer(runtime.stop)
    request.addfinalizer(release.set)
    search = BeichenSearchChannels(roots.search_channel_config)
    runtime._channel_cache.fence.publish({"state_revision": 1, "status": "ready",
        **channel_safety_projection(core.config_store.load_registered_channels()),
        **search.safety_projection(search.read_configuration())})
    checks = []

    def check(*, payload, **_):
        proof = runtime.check_furnace_effect(payload)
        checks.append((payload["attempt_id"], proof))
        return proof

    monkeypatch.setattr(checkpoint, "request", check)

    def dispatch(operation, /, **payload):
        result = _call(runtime, operation, payload)
        assert result.failure is None, result.failure
        return result.completed

    def control(operation, **payload):
        return dispatch(operation, operation=operation, schema_version="2.0", **payload)

    runtime.start()
    settings = control("llm.control.snapshot")
    assert control("llm.control.apply", expected_settings_revision=settings["settings"]["settings_revision"],
        caller_idempotency_key="test-argument-repair", patch={
            "default_main_model_ref": provider_model_option_ref(channel_id, model_id),
        })["disposition"] == "applied"
    conversation = runtime._interactive_framework
    if custom_output is not None:
        conversation.output_cap = custom_output
    conversation.tool_refs = (DATA_CHART_DESCRIPTOR_REF,)
    scope = {"project_id": conversation.project, "conversation_id": conversation.conversation}
    task = "Read the chart guide."
    if long_repair:
        task += "\n" + "\n".join(f"Chart documentation line {index}: use the original guide." for index in range(360))
    turn = dispatch("llm.interactive.turn.start", **scope, request_id=uuid4().hex, text=task)
    if scenario in {"cancelled", "revoked"}:
        assert at_provider.wait(5)
        if scenario == "cancelled":
            dispatch("llm.interactive.turn.interrupt", **scope, request_id=uuid4().hex,
                     expected_turn_id=turn["turn_id"], expected_turn_epoch=turn["turn_epoch"])
        else:
            conversation.model_options = lambda: ()
        release.set()
    terminal = "completed" if replies[-1] == "final" else "interrupted" if scenario == "cancelled" else "failed"
    conversation.wait_state(turn["turn_id"], terminal)

    expected_sends = len(replies)
    assert len(sent) == expected_sends and {sample["stream"] for sample in sent} == {streamed}
    if channel_id == "deepseek":
        assert all(sample["thinking"] == {"type": "disabled"} for sample in sent)
        assert all((sample["model"], sample["max_tokens"]) == (provider_model, custom_output or 32_000) for sample in sent)
        assert not any("reasoning_content" in row for sample in sent for row in sample["messages"])
    if deepseek_truncated:
        failures = [event for event in owner_diagnostics if event.code == "REMOTE-006"]
        assert len(failures) == replies.count("malformed")
        for failure in failures:
            assert failure.details == {"response_stage": "chat_tool_arguments", "argument_failure": "missing_value",
                                       "argument_char_offset": len(_PRIVATE_MALFORMED_ARGUMENTS), "finish_reason": "length",
                                       "argument_chars": len(_PRIVATE_MALFORMED_ARGUMENTS), "max_tokens_requested": 32_000,
                                       "stream_requested": streamed, "parallel_tool_calls_requested": False}
            assert _PRIVATE_MALFORMED_ARGUMENTS not in failure.model_dump_json()
    if channel_id == "deepseek" or configured:
        expected_pressure = ((512_000, 478_208, 8_192, "official_deepseek_model_spec", "conservative_estimate")
            if channel_id == "deepseek" else (64_000, 58_240, 2_560, "configured_context_window", "compatibility_estimate"))
        page = dispatch("llm.interactive.events.read", **scope, after_sequence=0, limit=100)
        pressures = [event["payload"] for event in page["events"] if event["kind"] == "context.state"]
        assert pressures and all((pressure["window_tokens"], pressure["input_limit_tokens"],
                                  pressure["output_reserve_tokens"], pressure["window_source"], pressure["source"]) ==
                                 expected_pressure for pressure in pressures)
    if configured:
        field = "max_completion_tokens" if scenario == "configured_chat_output_alias" else "max_tokens"
        assert [(sample["model"], sample[field]) for sample in sent] == [(provider_model, 32_000)] * len(sent)
        if field == "max_completion_tokens":
            assert all("max_tokens" not in sample for sample in sent)
        assert all(not ({"model_context_window_tokens", "context_window", "context_window_tokens"} & sample.keys())
                   for sample in sent)
    submissions = [body for action, body in relay.requests if action == "submit"]
    if scenario == "configured_chat_output_alias":
        assert all(body["parameters"]["max_tokens"] == 32_000 for body in submissions)
        assert all("max_completion_tokens" not in body["parameters"]["provider_options"] for body in submissions)
    assert len({body["attempt_id"] for body in submissions}) == len(submissions) == expected_sends
    assert len({body["snapshot_id"] for body in submissions}) == 1
    assert checks == [(body["attempt_id"], {"allowed": True}) for body in submissions]

    events = [event for event in conversation.events if event["payload"].get("turn_id") == turn["turn_id"]]
    turn_states = [event["payload"] for event in events if event["kind"] == "turn.state"]
    if scenario in {"schema_corrected", "repeated_schema", "schema_denied"}:
        checks = turn_states[-1]["argument_checks"]
        repeated = scenario == "repeated_schema"
        assert list(checks["counts"].values()) == [[0, 1, int(not repeated), int(repeated)]]
        assert sum(item[3] for item in checks["issues"]) == 1 + int(repeated)
        assert _PRIVATE_SCHEMA_FIELD not in json.dumps(checks)
    truncated_code = "llm.interactive.reply_repairing.tool_arguments_truncated"
    size_code = "llm.interactive.reply_repairing.tool_arguments_too_large"
    repair_codes = {"llm.interactive.tool_arguments_repairing", "llm.interactive.reply_repairing.multiple_calls", truncated_code, size_code}
    repairs = [(state["state"], state["code"]) for state in turn_states if state.get("code") in repair_codes]
    expected_code = "llm.interactive.reply_repairing.multiple_calls" if shape_first or long_repair else "llm.interactive.tool_arguments_repairing"
    if deepseek_truncated or settled_cutoff:
        expected_code = truncated_code
    if oversized:
        expected_code = size_code
    expected_repairs = [expected_code] if should_repair else []
    if scenario == "later_repair":
        expected_repairs += [expected_code]
    if scenario == "later_repair" or long_repair:
        expected_repairs += ["llm.interactive.tool_arguments_repairing"]
    assert repairs == [("waiting_model", code) for code in expected_repairs]
    if terminal == "failed":
        assert turn_states[-1]["code"] == {
            "revoked": "llm.interactive.model_denied",
            "repeated": "llm.interactive.response_invalid.tool_arguments_json",
            "streamed_repeated": "llm.interactive.response_invalid.tool_arguments_json",
            "deepseek_truncated_twice": "llm.interactive.response_invalid.tool_arguments_truncated",
            "deepseek_streamed_cutoff_batch": "llm.interactive.response_invalid.tool_arguments_truncated",
            "deepseek_content_filtered": "llm.interactive.response_incomplete",
            "deepseek_text_length": "llm.interactive.response_incomplete",
            "deepseek_loop_ignored": "llm.interactive.response_invalid.tool_loop",
            "repeated_schema": "llm.interactive.response_invalid.tool_arguments_schema",
            "provider_then_schema": "llm.interactive.response_invalid.tool_arguments_schema",
            "schema_then_provider": "llm.interactive.response_invalid.tool_arguments_json",
            "reused_call": "llm.interactive.response_invalid",
            "unknown_tool": "llm.interactive.response_invalid.unlisted_tool",
            "batch_repeated": "llm.interactive.response_invalid.multiple_calls",
            "batch_then_schema": "llm.interactive.response_invalid.tool_arguments_schema",
            "schema_then_batch": "llm.interactive.response_invalid.multiple_calls",
        }.get(scenario, "llm.provider_response_failed")
    tool_states = [event["payload"] for event in events if event["kind"] == "tool.state"]
    completed_tools = [state for state in tool_states if state["state"] == "completed"]
    expected_tools = sum(item in {"initial", "corrected", "corrected_again", "repeat_1"} for item in replies)
    assert len(completed_tools) == expected_tools
    call_items = [event for event in events if event["kind"] == "item.completed" and event["payload"].get("item_type") == "tool_call"]
    assert len(call_items) == expected_tools + (scenario == "schema_denied")
    if scenario == "schema_denied":
        [denied] = tool_states
        assert (denied["state"], denied["reason_code"]) == ("denied", "policy_denied")
    elif not expected_tools:
        assert not tool_states
    if should_repair:
        failed_index = 1 if replies[0] == "initial" else 0
        corrected_messages = sent[failed_index + 1]["messages"]
        assert corrected_messages[1:] == sent[failed_index]["messages"][1:]
        assert corrected_messages[0]["role"] == "system"
        assert _NO_TOOL_EXECUTED in corrected_messages[0]["content"]
        if deepseek_truncated or settled_cutoff or oversized:
            reason = "exceeded Workbench's size limit" if oversized else "stopped at a length limit"
            assert reason in corrected_messages[0]["content"]
            assert "under 4,000 characters" in corrected_messages[0]["content"]
            assert "could not be decoded" not in corrected_messages[0]["content"]
        for sample in sent[failed_index + 1:]:
            assert sum(row.get("content", "").count(_FEEDBACK) for row in sample["messages"]
                       if isinstance(row.get("content"), str)) == 1
    if scenario == "later_repair":
        assert all(sample["messages"][0]["content"].count("You returned multiple tool calls together.") == 1
                   for sample in sent[1:])
        assert "could not be decoded as a JSON object" not in sent[-2]["messages"][0]["content"]
        assert "could not be decoded as a JSON object" in sent[-1]["messages"][0]["content"]
        assert sent[-1]["messages"][-1]["tool_call_id"] == "corrected_again"
    if replies[0] == "initial" and should_repair:
        assert "fixed-document-v1" in sent[2]["messages"][-1]["content"]
    if "corrected" in replies:
        if scenario not in {"later_repair", "deepseek_long_repair"}:
            assert sent[-1]["messages"][-1]["tool_call_id"] == "corrected"
        assert any(event["payload"].get("text") == "Guide read after correction." for event in events)
    transcript = json.dumps([sent, events])
    assert "private-malformed-argument" not in transcript and '"rejected"' not in transcript
    assert _PRIVATE_SCHEMA_FIELD not in transcript
    assert "private oversized value" not in transcript
    assert "unexecuted-sibling" not in transcript and _NO_TOOL_EXECUTED not in json.dumps(events)
    if scenario in {"streamed", "streamed_repeated", "deepseek_long_repair", "deepseek_streamed_cutoff_batch", "deepseek_valid_cutoff"}:
        partials = [event["payload"]["text"] for event in events if event["kind"] == "item.completed"
                    and event["payload"].get("item_type") == "assistant_message" and event["payload"].get("complete") is False]
        rejected = [i + 1 for i, item in enumerate(replies) if item in {"valid_batch", "malformed", "duplicate_arguments", "cutoff_batch"}]
        assert partials == ([f"Temporary model progress {i}." for i in rejected] if streamed
                            else ["Partial progress delivered without streaming."])
        context = json.dumps(conversation.history.context_messages(conversation.conversation, 100))
        assert all(partial not in context and partial not in json.dumps(sent) for partial in partials)
    if long_repair:
        assert all("Chart documentation line 359" in sample["messages"][1]["content"] for sample in sent)
        assert "You returned multiple tool calls together." in sent[-1]["messages"][0]["content"]
        assert "could not be decoded as a JSON object" in sent[-1]["messages"][0]["content"]
    if tool_loop:
        assert sum(state.get("code") == "llm.interactive.reply_repairing.tool_loop" for state in turn_states) == 1
        review = sent[-1]["messages"][-1]
        assert review["role"] == "tool" and review["tool_call_id"] == "repeat_2"
        result = json.loads(review["content"])
        assert result["error"] == "tool_loop_no_progress" and result["executed"] is False
        assert "Cross-check the original request" in result["message"]
        assert "repeat_3" not in json.dumps(sent)
