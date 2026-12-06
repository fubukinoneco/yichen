from __future__ import annotations

import ast
from copy import deepcopy
import json
from pathlib import Path

import httpx
import pytest
from jsonschema import Draft202012Validator

from core.openai_wire import (
    ChatStream,
    InvalidStream,
    RESPONSES_REPLAY_KEY,
    adapt_chat_parameters,
    project_tool_schema,
)
from core.llm_core.artifacts import ArtifactManager
from core.llm_core.contracts import (
    ChannelConfig,
    ChatMessage,
    ContentPart,
    LLMInput,
    LLMParameters,
    LLMRequest,
    LLMRoute,
    MediaSettings,
    ModelSpec,
    Operation,
    RuntimeConfig,
    ToolDefinition,
)
from core.llm_core.remote_call.base import ProviderError
from core.llm_core.remote_call.http_transport import HttpTransport
from core.llm_core.remote_call.providers.openai.adapter import OpenAIAdapter
from core.llm_core.remote_call.providers.volcengine.adapter import VolcengineAdapter
from core.yichen_llm_workbench.contracts import (
    INTERNAL_NATIVE_TOOL_STATE_KEY,
    ChannelConfig as WorkbenchChannel,
    JobRequest,
    ModelSpec as WorkbenchModel,
    Operation as WorkbenchOperation,
    RuntimeConfig as WorkbenchRuntime,
)
from core.yichen_llm_workbench.providers import ProviderClient, ProviderExecutionError


@pytest.mark.parametrize("reason", ["length", "content_filter", "tool_calls"])
def test_chat_stream_partial_call_terminal_contract(reason):
    stream = ChatStream()
    calls = [{"index": 0, "function": {"name": "read"}},
             {"index": 1, "id": "call-1", "function": {"arguments": "{"}}]
    event = {"choices": [{"delta": {"content": "partial", "tool_calls": calls},
                          "finish_reason": reason}]}
    stream.feed("data: " + json.dumps(event))
    stream.feed("")
    with pytest.raises(InvalidStream, match="no terminal event"):
        stream.finish()
    stream.feed("data: [DONE]")
    stream.feed("")
    if reason == "tool_calls":
        with pytest.raises(InvalidStream, match="did not complete"):
            stream.finish()
    else:
        choice, = stream.finish()["choices"]
        assert choice["finish_reason"] == reason
        assert choice["message"]["content"] == "partial"
        assert choice["message"]["tool_calls"] == []


def _schema() -> dict:
    return {
        "type": "object",
        "properties": {
            "name": {"type": "string"},
            "target_kind": {"type": "string", "enum": ["tool", "module"]},
        },
        "required": ["name"],
        "additionalProperties": False,
    }


def _closed(properties: dict, required: list[str]) -> dict:
    return {
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": False,
    }


def _assert_strict_shape(schema: dict, *, root: bool = True) -> None:
    Draft202012Validator.check_schema(schema)
    if root:
        assert schema.get("type") == "object" and "anyOf" not in schema
    kind = schema.get("type", [])
    if kind == "object" or isinstance(kind, list) and "object" in kind:
        assert schema["additionalProperties"] is False
        assert set(schema["required"]) == set(schema.get("properties", {}))
    for value in schema.get("properties", {}).values():
        _assert_strict_shape(value, root=False)
    for value in schema.get("$defs", {}).values():
        _assert_strict_shape(value, root=False)
    for value in schema.get("anyOf", []):
        _assert_strict_shape(value, root=False)
    if isinstance(schema.get("items"), dict):
        _assert_strict_shape(schema["items"], root=False)


def test_strict_optional_wire_projection_restores_business_default_without_mutation() -> (
    None
):
    original = _schema()
    snapshot = deepcopy(original)
    projected = project_tool_schema(original, True)
    assert projected.strict is True
    _assert_strict_shape(projected.parameters)
    wire = {"name": "demo", "target_kind": None}
    assert Draft202012Validator(projected.parameters).is_valid(wire)
    restored = projected.restore_arguments(wire)
    assert restored == {"name": "demo"}
    assert restored.get("target_kind", "tool") == "tool"
    assert wire == {"name": "demo", "target_kind": None}
    assert original == snapshot
    assert (
        projected.restore_arguments({"name": "demo", "target_kind": "module"})[
            "target_kind"
        ]
        == "module"
    )


def test_strict_nested_arrays_local_refs_and_recursive_refs_preserve_required_nulls() -> (
    None
):
    child = _closed(
        {"value": {"type": "string"}, "nullable": {"type": ["string", "null"]}},
        ["nullable"],
    )
    schema = _closed(
        {"nodes": {"type": "array", "items": {"$ref": "#/$defs/node"}}}, ["nodes"]
    )
    schema["$defs"] = {"node": child}
    projected = project_tool_schema(schema, True)
    assert projected.strict
    wire = {
        "nodes": [
            {"value": None, "nullable": None},
            {"value": "kept", "nullable": "kept"},
        ]
    }
    assert Draft202012Validator(projected.parameters).is_valid(wire)
    assert projected.restore_arguments(wire) == {
        "nodes": [{"nullable": None}, {"value": "kept", "nullable": "kept"}]
    }
    recursive = _closed(
        {
            "value": {"type": "string"},
            "child": {"anyOf": [{"$ref": "#"}, {"type": "null"}]},
        },
        ["child"],
    )
    projected = project_tool_schema(recursive, True)
    assert projected.strict
    wire = {"value": None, "child": {"value": None, "child": None}}
    assert Draft202012Validator(projected.parameters).is_valid(wire)
    assert projected.restore_arguments(wire) == {"child": {"child": None}}


def test_discriminated_anyof_restores_only_the_selected_branch() -> None:
    first = _closed(
        {"kind": {"type": "string", "enum": ["first"]}, "extra": {"type": "string"}},
        ["kind"],
    )
    second = _closed(
        {
            "kind": {"type": "string", "enum": ["second"]},
            "extra": {"type": ["string", "null"]},
        },
        ["kind", "extra"],
    )
    schema = _closed({"value": {"anyOf": [first, second]}}, ["value"])
    projected = project_tool_schema(schema, True)
    assert projected.strict
    for kind, expected in [
        ("first", {"kind": "first"}),
        ("second", {"kind": "second", "extra": None}),
    ]:
        wire = {"value": {"kind": kind, "extra": None}}
        assert Draft202012Validator(projected.parameters).is_valid(wire)
        assert projected.restore_arguments(wire) == {"value": expected}


def test_numeric_union_discriminators_do_not_confuse_equal_json_numbers_with_disjoint_tags() -> (
    None
):
    first = _closed(
        {"kind": {"type": "number", "enum": [1]}, "extra": {"type": "string"}}, ["kind"]
    )
    second = _closed(
        {
            "kind": {"type": "number", "enum": [1.0]},
            "extra": {"type": ["string", "null"]},
        },
        ["kind", "extra"],
    )
    schema = _closed({"value": {"anyOf": [first, second]}}, ["value"])
    projected = project_tool_schema(schema, True)
    assert projected.strict is False and projected.parameters == schema
    arguments = {"value": {"kind": 1, "extra": None}}
    assert Draft202012Validator(schema).is_valid(arguments)
    assert projected.restore_arguments(arguments) == arguments


def test_fine_tuned_constraints_retain_original_schema_and_null_arguments_in_both_owners(
    tmp_path,
) -> None:
    schema = _closed(
        {"name": {"type": "string", "minLength": 1}, "optional": {"type": "string"}},
        ["name"],
    )
    arguments = {"name": "x", "optional": None}
    projection = project_tool_schema(schema, True, fine_tuned=True)
    assert projection.strict is False and projection.parameters == schema
    assert projection.restore_arguments(arguments) == arguments
    assert project_tool_schema(_schema(), True, fine_tuned=True).strict is True
    adapter = _adapter(tmp_path, lambda request: None, model="ft:gpt-4.1:org:model")
    request = _request().model_copy(
        update={
            "tools": [
                ToolDefinition(
                    name="describe_capability", parameters=schema, strict=True
                )
            ]
        }
    )
    try:
        wire = adapter._responses_payload(request)["tools"][0]
        assert wire["strict"] is False and wire["parameters"] == schema
        output = adapter._chat_output(
            {
                "status": "completed",
                "output": [
                    {
                        "type": "function_call",
                        "call_id": "call",
                        "name": "describe_capability",
                        "arguments": json.dumps(arguments),
                    }
                ],
            },
            request,
        )
        assert output.to_event_data()["tool_calls"][0]["arguments"] == arguments
    finally:
        adapter.close()
    spec = WorkbenchModel(
        model_id="chat",
        provider_model="ft:gpt-4.1:org:model",
        operations={WorkbenchOperation.CHAT},
    )
    channel = WorkbenchChannel(
        channel_id="test",
        provider_id="openai",
        adapter="openai",
        base_url="https://api.openai.com/v1",
        auth_kind="bearer",
        api_key="test-key",
        models=[spec],
    )
    client = ProviderClient(
        channel, WorkbenchRuntime(), transport=httpx.MockTransport(lambda request: None)
    )
    try:
        parameters = {
            "tools": [
                {
                    "type": "function",
                    "function": {
                        "name": "describe_capability",
                        "parameters": schema,
                        "strict": True,
                    },
                }
            ]
        }
        projections = client._prepare_openai_tools(parameters, spec, responses=True)
        assert parameters["tools"][0]["function"]["strict"] is False
        assert (
            projections["describe_capability"].restore_arguments(arguments) == arguments
        )
    finally:
        client.close()


def test_parameter_mapping_does_not_copy_context_or_mutate_shared_nested_options() -> (
    None
):
    payload = {
        "input": [{"image_url": "data:image/png;base64,large-context"}],
        "reasoning_effort": "high",
        "reasoning": {"summary": "auto"},
        "include": ["message.output_text.logprobs", "reasoning.encrypted_content"],
    }
    before = deepcopy(payload)
    result = adapt_chat_parameters(
        payload, model="gpt-6.1-sol", responses=True, has_tools=False
    )
    assert result["input"] is payload["input"]
    assert result["reasoning"] == {"effort": "high", "summary": "auto"}
    assert result["reasoning"] is not payload["reasoning"]
    assert result["include"] == ["reasoning.encrypted_content"]
    assert payload == before


@pytest.mark.parametrize(
    "schema",
    [
        _closed({"optional": {"type": ["string", "null"]}}, []),
        _closed(
            {
                "dictionary": {
                    "type": "object",
                    "additionalProperties": {"type": ["string", "null"]},
                }
            },
            ["dictionary"],
        ),
        _closed({"unknown": {}}, ["unknown"]),
        _closed({"union": {"allOf": [{"type": "string"}]}}, ["union"]),
        _closed(
            {
                "union": {
                    "anyOf": [
                        _closed({"same": {"type": "string"}}, []),
                        _closed({"same": {"type": ["string", "null"]}}, ["same"]),
                    ]
                }
            },
            ["union"],
        ),
        _closed({"remote": {"$ref": "https://example.invalid/schema"}}, ["remote"]),
    ],
)
def test_non_lossless_schemas_explicitly_disable_strict_without_altering_data(
    schema: dict,
) -> None:
    snapshot = deepcopy(schema)
    projected = project_tool_schema(schema, True)
    assert (
        projected.strict is False
        and projected.parameters == snapshot
        and schema == snapshot
    )
    arguments = {"optional": None, "dictionary": {"user-key": None}, "required": None}
    assert projected.restore_arguments(arguments) == arguments
    assert project_tool_schema(schema, False).parameters == schema


def test_actual_beichen_static_tool_schemas_have_submit_ready_wire_shapes() -> None:
    from core.beichen_hub.capabilities.builtins import FoundationCapabilityProvider

    class ScheduleFixture:
        def creation_policy_prompt(self) -> str:
            return ""

    placeholder = object()
    definitions = [
        item.definition
        for item in FoundationCapabilityProvider(
            placeholder,
            schedule_service=ScheduleFixture(),
            ability_protocol_service=placeholder,
            ability_protocol_runtime=placeholder,
            agent_task_service=placeholder,
            ability_protocol_author=placeholder,
        ).load()
    ]
    schemas = [item.input_schema for item in definitions]
    root = Path(__file__).parents[1] / "core" / "beichen_hub"
    # Include the literal schemas from the actual catalog owners without constructing host services.
    for path in root.rglob("*.py"):
        source = path.read_text(encoding="utf-8-sig")
        if "CapabilityDefinition(" not in source:
            continue
        for node in ast.walk(ast.parse(source)):
            if (
                not isinstance(node, ast.Call)
                or not isinstance(node.func, ast.Name)
                or node.func.id != "CapabilityDefinition"
            ):
                continue
            for keyword in node.keywords:
                if keyword.arg == "input_schema":
                    try:
                        schema = ast.literal_eval(keyword.value)
                    except (ValueError, TypeError):
                        continue
                    schemas.append(schema)
    assert len(schemas) > len(definitions) and len(definitions) > 10
    strict_count = 0
    for schema in schemas:
        original = deepcopy(schema)
        projected = project_tool_schema(schema, True)
        if projected.strict:
            strict_count += 1
            _assert_strict_shape(projected.parameters)
        else:
            assert projected.parameters == original
        assert schema == original
    describe = next(
        item
        for item in definitions
        if item.capability_id == "beichen.describe_capability"
    )
    assert project_tool_schema(describe.input_schema, describe.strict).strict is True
    assert strict_count > 0


@pytest.mark.parametrize(
    "model",
    [
        "gpt-6.1-sol",
        "gpt-6.1-sol-2026-11-01",
        "gpt-6.1-terra",
        "gpt-6.1-terra-2026-11-01",
    ],
)
@pytest.mark.parametrize("responses", [True, False])
def test_official_model_sampling_parameters_are_filtered_for_both_apis(
    model: str, responses: bool
) -> None:
    original = {
        "temperature": 0.7,
        "top_p": 0.9,
        "top_logprobs": 5,
        "logprobs": True,
        "include": ["message.output_text.logprobs", "reasoning.encrypted_content"],
        "reasoning_effort": "high",
    }
    adapted = adapt_chat_parameters(
        original, model=model, responses=responses, has_tools=False
    )
    assert not {"temperature", "top_p", "top_logprobs"} & adapted.keys()
    if responses:
        assert adapted["reasoning"]["effort"] == "high"
        assert adapted["include"] == ["reasoning.encrypted_content"]
    else:
        assert "logprobs" not in adapted and adapted["reasoning_effort"] == "high"
    assert original["temperature"] == 0.7


@pytest.mark.parametrize(
    "model,effort,allowed",
    [
        ("gpt-6.1-sol", "low", False),
        ("gpt-6.1-terra", "none", False),
        ("gpt-6-sol", "none", True),
        ("gpt-6-luna", "none", True),
        ("gpt-6-luna", "high", False),
    ],
)
def test_chat_native_tool_model_mismatch_is_explicit_and_never_switches_api(
    model: str, effort: str, allowed: bool
) -> None:
    if allowed:
        assert (
            adapt_chat_parameters(
                {"reasoning_effort": effort},
                model=model,
                responses=False,
                has_tools=True,
            )["reasoning_effort"]
            == effort
        )
    else:
        with pytest.raises(
            ValueError, match="Select Responses as the API type in channel settings"
        ):
            adapt_chat_parameters(
                {"reasoning_effort": effort},
                model=model,
                responses=False,
                has_tools=True,
            )


@pytest.mark.parametrize("model", ["gpt-6-sol", "gpt-6-luna-2026-11-01"])
def test_known_previous_gpt6_models_reject_unsupported_effort_without_changing_it(
    model: str,
) -> None:
    with pytest.raises(
        ValueError, match="does not support the configured reasoning effort"
    ):
        adapt_chat_parameters(
            {"reasoning": {"effort": "minimal"}},
            model=model, responses=True, has_tools=False,
        )


def test_terra_none_and_unrecognized_model_names_keep_valid_sampling_parameters() -> (
    None
):
    payload = {"temperature": 0.7, "top_p": 0.9, "reasoning": {"effort": "none"}}
    assert (
        adapt_chat_parameters(
            payload, model="gpt-6.1-terra", responses=True, has_tools=False
        )
        == payload
    )
    assert (
        adapt_chat_parameters(
            payload, model="gpt-6.1-sol-custom", responses=True, has_tools=True
        )
        == payload
    )
    with pytest.raises(ValueError, match="does not support reasoning effort none"):
        adapt_chat_parameters(
            payload, model="gpt-6.1-sol", responses=True, has_tools=False
        )


def _adapter(
    tmp_path,
    handler,
    *,
    variant="responses",
    base_url="https://api.openai.com/v1",
    model="gpt-6.1-sol",
    volcengine=False,
):
    runtime = RuntimeConfig(
        media=MediaSettings(
            artifact_dir=str(tmp_path / "artifacts"),
            allowed_local_roots=[str(tmp_path)],
        )
    )
    channel = ChannelConfig(
        channel_id="test",
        provider_id="custom_label",
        adapter="volcengine" if volcengine else "openai",
        enabled=True,
        auth_kind="bearer",
        api_key="test-key",
        base_url=base_url,
        options={"api_variant": variant},
        models=[
            ModelSpec(
                model_id="chat", provider_model=model, operations={Operation.CHAT}
            )
        ],
    )
    adapter = (VolcengineAdapter if volcengine else OpenAIAdapter)(
        channel, runtime, ArtifactManager(runtime.media, base_dir=tmp_path)
    )
    adapter.transport.close()
    adapter.transport = HttpTransport(
        base_url=channel.base_url,
        headers={},
        timeout_seconds=2,
        transport=httpx.MockTransport(handler),
    )
    return adapter


def _request(*, tool=True, effort="high") -> LLMRequest:
    return LLMRequest(
        route=LLMRoute(channel_id="test", model_id="chat"),
        operation=Operation.CHAT,
        input=LLMInput(
            messages=[
                ChatMessage(
                    role="user", content=[ContentPart(type="text", text="inspect")]
                )
            ]
        ),
        parameters=LLMParameters(
            temperature=0.7,
            top_p=0.9,
            provider_options={"reasoning_effort": effort, "store": False},
        ),
        tools=[
            ToolDefinition(
                name="describe_capability", parameters=_schema(), strict=True
            )
        ]
        if tool
        else [],
    )


@pytest.mark.parametrize("variant", ["responses", "openai_chat_completions"])
def test_adapter_wire_projection_and_business_inverse_cover_both_apis(
    tmp_path, variant: str
) -> None:
    def handler(request):
        payload = json.loads(request.content)
        function = (
            payload["tools"][0]
            if variant == "responses"
            else payload["tools"][0]["function"]
        )
        assert function["strict"] is True
        _assert_strict_shape(function["parameters"])
        if variant == "responses":
            return httpx.Response(
                200,
                json={
                    "status": "completed",
                    "output": [
                        {
                            "type": "function_call",
                            "call_id": "call",
                            "name": "describe_capability",
                            "arguments": '{"name":"x","target_kind":null}',
                        }
                    ],
                },
            )
        return httpx.Response(
            200,
            json={
                "choices": [
                    {
                        "finish_reason": "tool_calls",
                        "message": {
                            "tool_calls": [
                                {
                                    "id": "call",
                                    "type": "function",
                                    "function": {
                                        "name": "describe_capability",
                                        "arguments": '{"name":"x","target_kind":null}',
                                    },
                                }
                            ]
                        },
                    }
                ]
            },
        )

    adapter = _adapter(tmp_path, handler, variant=variant, model="gpt-6-sol")
    try:
        result = adapter.execute(_request(effort="none"))
        assert result.data["tool_calls"][0]["arguments"] == {"name": "x"}
    finally:
        adapter.close()


def test_adapter_stateless_reasoning_and_original_function_items_survive_tool_continuation(
    tmp_path,
) -> None:
    from datetime import datetime, timezone
    from core.beichen_hub.agent.messages import model_output_to_assistant_message
    from core.beichen_hub.contracts import (
        LLMInvocationOutcome,
        LLMInvocationResult,
        new_invocation_id,
        new_run_id,
    )
    from core.beichen_hub.model_output_adapter import adapt_chat_invocation
    from core.llm_core.contracts import EventType, LLMEvent, TimingInfo

    reasoning = {
        "id": "rs-1",
        "type": "reasoning",
        "summary": [],
        "encrypted_content": "opaque-ciphertext",
    }
    function = {
        "id": "fc-1",
        "type": "function_call",
        "call_id": "call",
        "name": "describe_capability",
        "arguments": '{"name":"x","target_kind":null}',
        "status": "completed",
    }
    outputs = [reasoning, function]
    payloads = []

    def handler(request):
        payloads.append(json.loads(request.content))
        assert (
            payloads[-1]["store"] is False
            and "previous_response_id" not in payloads[-1]
        )
        if len(payloads) == 1:
            return httpx.Response(200, json={"status": "completed", "output": outputs})
        assert payloads[-1]["input"][1:3] == outputs
        assert payloads[-1]["input"][3]["type"] == "function_call_output"
        return httpx.Response(
            200,
            json={
                "status": "completed",
                "output": [
                    {
                        "type": "message",
                        "role": "assistant",
                        "content": [{"type": "output_text", "text": "done"}],
                    }
                ],
            },
        )

    adapter = _adapter(tmp_path, handler)
    try:
        request = _request()
        first = adapter.execute(request)
        assert "reasoning" not in first.data
        now = datetime.now(timezone.utc)
        terminal = LLMEvent(
            event_type=EventType.TASK_COMPLETED,
            task_id="task",
            request_id="request",
            trace_id="trace",
            route=request.route,
            operation=Operation.CHAT,
            sequence=1,
            attempt=1,
            data=first.data,
            timing=TimingInfo(submitted_at=now, started_at=now, completed_at=now),
        )
        invocation = LLMInvocationResult(
            run_id=new_run_id(),
            invocation_id=new_invocation_id(),
            llm_task_id="task",
            request_id="request",
            outcome=LLMInvocationOutcome.COMPLETED,
            terminal_event=terminal,
            events=[terminal],
        )
        assistant = model_output_to_assistant_message(adapt_chat_invocation(invocation))
        call = assistant.tool_calls[0]
        assert call.arguments == {"name": "x"}
        assert (
            call.metadata[RESPONSES_REPLAY_KEY]["items"][0]["encrypted_content"]
            == "opaque-ciphertext"
        )
        request.input.messages.extend(
            [
                assistant,
                ChatMessage(
                    role="tool",
                    tool_call_id="call",
                    content=[ContentPart(type="text", text="{}")],
                ),
            ]
        )
        assert adapter.execute(request).data["text"] == "done"
        adapter.channel.models[0].provider_model = "gpt-6.1-terra"
        cross_model = adapter._responses_payload(request)
        assert all(item.get("type") != "reasoning" for item in cross_model["input"])
        assert "id" not in cross_model["input"][1]
    finally:
        adapter.close()


@pytest.mark.parametrize(
    "status", ["failed", "incomplete", "in_progress", "cancelled", None]
)
def test_adapter_never_accepts_http200_as_responses_completion(
    tmp_path, status
) -> None:
    def handler(request):
        return httpx.Response(200, json={"status": status, "output_text": "partial"})

    adapter = _adapter(tmp_path, handler)
    try:
        with pytest.raises(ProviderError, match="did not complete successfully"):
            adapter.execute(_request(tool=False))
    finally:
        adapter.close()


@pytest.mark.parametrize(
    "event_type,status",
    [
        ("response.incomplete", "incomplete"),
        ("response.failed", "failed"),
        ("response.completed", "incomplete"),
    ],
)
def test_adapter_stream_terminal_event_must_be_completed(
    tmp_path, event_type: str, status: str
) -> None:
    def handler(request):
        event = {
            "type": event_type,
            "response": {
                "status": status,
                "incomplete_details": {"reason": "max_output_tokens"},
            },
        }
        return httpx.Response(200, text=f"data: {json.dumps(event)}\n\n")

    adapter = _adapter(tmp_path, handler)
    try:
        with pytest.raises(ProviderError, match="did not complete successfully"):
            list(adapter.stream(_request(tool=False)))
    finally:
        adapter.close()


def test_responses_batch_replay_is_ordered_deduplicated_and_endpoint_bound(
    tmp_path,
) -> None:
    output = [
        {
            "id": "rs-1",
            "type": "reasoning",
            "summary": [],
            "encrypted_content": "opaque-1",
        },
        {
            "id": "fc-1",
            "type": "function_call",
            "call_id": "one",
            "name": "describe_capability",
            "arguments": '{"name":"a","target_kind":null}',
        },
        {
            "id": "rs-2",
            "type": "reasoning",
            "summary": [],
            "encrypted_content": "opaque-2",
        },
        {
            "id": "fc-2",
            "type": "function_call",
            "call_id": "two",
            "name": "describe_capability",
            "arguments": '{"name":"b","target_kind":null}',
        },
        {
            "id": "msg-1",
            "type": "message",
            "role": "assistant",
            "content": [{"type": "output_text", "text": "inspect both"}],
        },
    ]
    adapter = _adapter(tmp_path, lambda request: None)
    try:
        request = _request()
        parsed = adapter._chat_output(
            {"status": "completed", "output": output}, request
        )
        calls = [item.tool_call for item in parsed.items if hasattr(item, "tool_call")]
        request.input.messages.append(
            ChatMessage(
                role="assistant",
                content=[ContentPart(type="text", text="inspect both")],
                tool_calls=calls,
            )
        )
        assert adapter._responses_payload(request)["input"][1:] == output
        adapter.channel.base_url = "https://other.example/v1"
        assert all(
            "encrypted_content" not in item
            for item in adapter._responses_payload(request)["input"]
        )
    finally:
        adapter.close()


def test_proxy_schema_projection_and_volcengine_inheritance_do_not_apply_official_sampling_rules(
    tmp_path,
) -> None:
    for volcengine in [False, True]:
        adapter = _adapter(
            tmp_path,
            lambda request: None,
            base_url="https://proxy.example/v1",
            volcengine=volcengine,
        )
        try:
            payload = adapter._responses_payload(_request())
            assert payload["temperature"] == 0.7 and payload["top_p"] == 0.9
            schema = payload["tools"][0]["parameters"]
            assert schema["required"] == (
                ["name"] if volcengine else ["name", "target_kind"]
            )
        finally:
            adapter.close()


@pytest.mark.parametrize("variant", ["responses", "openai_chat_completions"])
@pytest.mark.parametrize("model", ["gpt-6.1-sol", "gpt-6.1-terra-2026-11-01"])
def test_workbench_v2_plain_chat_keeps_own_decoder_payload_and_filters_reasoning_sampling(
    variant: str, model: str
) -> None:
    def handler(request):
        payload = json.loads(request.content)
        assert (
            "tools" not in payload
            and "temperature" not in payload
            and "top_p" not in payload
        )
        assert payload["model"] == model
        if variant == "responses":
            assert (
                request.url.path == "/v1/responses"
                and payload["reasoning"]["effort"] == "high"
            )
            return httpx.Response(
                200, json={"status": "completed", "output_text": "protocol-text"}
            )
        assert (
            request.url.path == "/v1/chat/completions"
            and payload["reasoning_effort"] == "high"
        )
        return httpx.Response(
            200,
            json={
                "choices": [
                    {"message": {"content": "protocol-text"}, "finish_reason": "stop"}
                ]
            },
        )

    spec = WorkbenchModel(
        model_id="chat", provider_model=model, operations={WorkbenchOperation.CHAT}
    )
    channel = WorkbenchChannel(
        channel_id="test",
        provider_id="custom_label",
        adapter="openai",
        base_url="https://api.openai.com/v1",
        auth_kind="bearer",
        api_key="test-key",
        options={"api_variant": variant},
        models=[spec],
    )
    request = JobRequest(
        job_id="job",
        step_id="step",
        channel_id="test",
        model_id="chat",
        operation=WorkbenchOperation.CHAT,
        input={"messages": [{"role": "user", "content": "hi"}]},
        parameters={"temperature": 0.7, "top_p": 0.9, "reasoning_effort": "high"},
    )
    client = ProviderClient(
        channel, WorkbenchRuntime(), transport=httpx.MockTransport(handler)
    )
    try:
        assert client.execute(request, spec)["data"]["text"] == "protocol-text"
    finally:
        client.close()


@pytest.mark.parametrize("variant", ["responses", "openai_chat_completions"])
def test_workbench_legacy_native_tools_preserve_default_semantics_without_changing_toolchain(
    variant: str,
) -> None:
    def handler(request):
        payload = json.loads(request.content)
        function = (
            payload["tools"][0]
            if variant == "responses"
            else payload["tools"][0]["function"]
        )
        _assert_strict_shape(function["parameters"])
        if variant == "responses":
            return httpx.Response(
                200,
                json={
                    "status": "completed",
                    "output": [
                        {
                            "type": "function_call",
                            "call_id": "call",
                            "name": "describe_capability",
                            "arguments": '{"name":"x","target_kind":null}',
                        }
                    ],
                },
            )
        return httpx.Response(
            200,
            json={
                "choices": [
                    {
                        "finish_reason": "tool_calls",
                        "message": {
                            "tool_calls": [
                                {
                                    "id": "call",
                                    "type": "function",
                                    "function": {
                                        "name": "describe_capability",
                                        "arguments": '{"name":"x","target_kind":null}',
                                    },
                                }
                            ]
                        },
                    }
                ]
            },
        )

    spec = WorkbenchModel(
        model_id="chat",
        provider_model="gpt-6-sol",
        operations={WorkbenchOperation.CHAT},
    )
    channel = WorkbenchChannel(
        channel_id="test",
        provider_id="openai",
        adapter="openai",
        base_url="https://api.openai.com/v1",
        auth_kind="bearer",
        api_key="test-key",
        options={"api_variant": variant},
        models=[spec],
    )
    request = JobRequest(
        job_id="job",
        step_id="step",
        channel_id="test",
        model_id="chat",
        operation=WorkbenchOperation.CHAT,
        input={"messages": [{"role": "user", "content": "hi"}]},
    ).model_copy(
        update={
            "input": {
                "messages": [{"role": "user", "content": "hi"}],
                INTERNAL_NATIVE_TOOL_STATE_KEY: True,
            },
            "parameters": {
                "reasoning_effort": "none",
                "tools": [
                    {
                        "type": "function",
                        "function": {
                            "name": "describe_capability",
                            "description": "describe",
                            "parameters": _schema(),
                            "strict": True,
                        },
                    }
                ],
                "parallel_tool_calls": False,
            },
        }
    )
    client = ProviderClient(
        channel, WorkbenchRuntime(), transport=httpx.MockTransport(handler)
    )
    try:
        call = client.execute(request, spec)["data"]["tool_calls"][0]
        container = call.get("function", call)
        assert json.loads(container["arguments"]) == {"name": "x"}
    finally:
        client.close()


@pytest.mark.parametrize("responses", [True, False])
def test_effort_alias_mapping_supports_proxy_protocols_preserves_options_and_rejects_conflicts(
    responses: bool,
) -> None:
    for values in [
        {"reasoning_effort": "high"},
        {"reasoning": {"effort": "high"}},
        {"reasoning_effort": "high", "reasoning": {"effort": "high"}},
    ]:
        normalized = adapt_chat_parameters(
            values,
            model="custom-model",
            responses=responses,
            has_tools=False,
            official_model_rules=False,
        )
        assert normalized == (
            {"reasoning": {"effort": "high"}}
            if responses
            else {"reasoning_effort": "high"}
        )
    with pytest.raises(ValueError, match="Conflicting"):
        adapt_chat_parameters(
            {"reasoning_effort": "low", "reasoning": {"effort": "high"}},
            model="gpt-6.1-sol",
            responses=responses,
            has_tools=False,
        )
    no_effort = adapt_chat_parameters(
        {}, model="gpt-6.1-sol", responses=responses, has_tools=False
    )
    assert "reasoning_effort" not in no_effort and "reasoning" not in no_effort
    with_options = {"reasoning": {"summary": "auto", "effort": "high"}}
    if responses:
        assert (
            adapt_chat_parameters(
                with_options, model="gpt-6.1-sol", responses=True, has_tools=False
            )
            == with_options
        )
    else:
        with pytest.raises(ValueError, match="Select Responses"):
            adapt_chat_parameters(
                with_options, model="gpt-6.1-sol", responses=False, has_tools=False
            )


@pytest.mark.parametrize("model", ["gpt-6.1-sol", "gpt-6.1-terra-2026-11-01"])
def test_both_provider_owners_reject_chat_native_tool_mismatch_before_transport(
    tmp_path, model: str
) -> None:
    def forbidden_transport(request):
        pytest.fail("invalid model/API selection must not reach the provider")

    adapter = _adapter(
        tmp_path, forbidden_transport, model=model, variant="openai_chat_completions"
    )
    try:
        with pytest.raises(ProviderError, match="Select Responses"):
            adapter.execute(_request())
    finally:
        adapter.close()
    spec = WorkbenchModel(
        model_id="chat", provider_model=model, operations={WorkbenchOperation.CHAT}
    )
    channel = WorkbenchChannel(
        channel_id="test",
        provider_id="openai",
        adapter="openai",
        base_url="https://api.openai.com/v1",
        auth_kind="bearer",
        api_key="test-key",
        options={"api_variant": "openai_chat_completions"},
        models=[spec],
    )
    request = JobRequest(
        job_id="job",
        step_id="step",
        channel_id="test",
        model_id="chat",
        operation=WorkbenchOperation.CHAT,
        input={"messages": [{"role": "user", "content": "hi"}]},
    ).model_copy(
        update={
            "input": {
                "messages": [{"role": "user", "content": "hi"}],
                INTERNAL_NATIVE_TOOL_STATE_KEY: True,
            },
            "parameters": {
                "tools": [
                    {
                        "type": "function",
                        "function": {
                            "name": "describe_capability",
                            "description": "describe",
                            "parameters": _schema(),
                            "strict": True,
                        },
                    }
                ],
                "parallel_tool_calls": False,
            },
        }
    )
    client = ProviderClient(
        channel, WorkbenchRuntime(), transport=httpx.MockTransport(forbidden_transport)
    )
    try:
        with pytest.raises(ProviderExecutionError, match="Select Responses"):
            client.execute(request, spec)
    finally:
        client.close()
