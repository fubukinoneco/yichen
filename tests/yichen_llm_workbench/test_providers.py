from __future__ import annotations

import json
import threading
import time
from collections.abc import Callable
from contextlib import contextmanager

import httpx
import pytest

from core.yichen_llm_workbench import providers as providers_module
from core.yichen_llm_workbench.contracts import (
    INTERNAL_NATIVE_WEB_SEARCH_KEY,
    INTERNAL_NATIVE_TOOL_STATE_KEY,
    ChannelConfig,
    ChannelsConfig,
    JobRequest,
    ModelSpec,
    Operation,
    RuntimeConfig,
)
from core.yichen_llm_workbench.providers import (
    ProviderClient,
    ProviderExecutionError,
    _is_loopback_url,
    _request_generation_timeout_seconds,
    merged_provider_parameters,
)
from core.yichen_llm_workbench.runtime import WorkbenchRuntime


def _model() -> ModelSpec:
    return ModelSpec(
        model_id="chat",
        provider_model="gpt-test",
        operations={Operation.CHAT},
    )


def _request() -> JobRequest:
    return JobRequest(
        job_id="job",
        step_id="step",
        channel_id="openai",
        model_id="chat",
        operation=Operation.CHAT,
        input={
            "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}]
        },
        parameters={
            "max_tokens": 4096,
            "features": {"web_search": True},
        },
    )


def test_provider_execution_error_survives_generator_context_manager() -> None:
    @contextmanager
    def boundary():
        yield

    error = ProviderExecutionError("llm.test", "provider failed")
    with pytest.raises(ProviderExecutionError) as captured:
        with boundary():
            raise error

    assert captured.value is error
    assert error.__traceback__ is not None


def test_chat_messages_preserve_only_trusted_native_tool_round_trip() -> None:
    messages = [
        {"role": "user", "content": "run"},
        {
            "role": "assistant",
            "content": None,
            "tool_calls": [
                {
                    "id": "call-1",
                    "type": "function",
                    "function": {
                        "name": "resource_stage1_boundary_read",
                        "arguments": '{"base_revision":1}',
                    },
                }
            ],
        },
        {
            "role": "tool",
            "tool_call_id": "call-1",
            "content": '{"status":"succeeded"}',
        },
    ]

    with pytest.raises(ProviderExecutionError, match="tool state"):
        ProviderClient._chat_messages(messages)

    assert (
        ProviderClient._chat_messages(
            messages,
            allow_tool_state=True,
        )
        == messages
    )


def test_chat_completions_forwards_internal_single_tool_call_control() -> None:
    tools = [
        {
            "type": "function",
            "function": {
                "name": "resource_stage1_boundary_read",
                "description": "Read the frozen Stage1 boundary context.",
                "parameters": {"type": "object", "additionalProperties": False},
            },
        }
    ]

    def handler(request: httpx.Request) -> httpx.Response:
        payload = json.loads(request.content)
        assert payload["tools"] == tools
        assert payload["parallel_tool_calls"] is False
        assert INTERNAL_NATIVE_TOOL_STATE_KEY not in payload
        return httpx.Response(
            200,
            json={
                "choices": [
                    {
                        "message": {"role": "assistant", "content": "done"},
                        "finish_reason": "stop",
                    }
                ]
            },
        )

    channel = ChannelConfig(
        channel_id="openai",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://compatible.example/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
        options={"api_variant": "openai_chat_completions"},
    )
    request = _request().model_copy(
        update={
            "input": {
                "messages": [{"role": "user", "content": "read"}],
                INTERNAL_NATIVE_TOOL_STATE_KEY: True,
            },
            "parameters": {
                "tools": tools,
                "parallel_tool_calls": False,
            },
        }
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
    )
    try:
        result = client.execute(request, _model())
    finally:
        client.close()

    assert result["data"]["text"] == "done"


@pytest.mark.parametrize(("base_url", "interactive", "initial", "expected"), [
    ("https://api.openai.com/v1", True, None, False),
    ("https://api.openai.com/v1", True, True, False),
    ("https://api.openai.com/v1", True, False, False),
    ("https://api.openai.com/v1", False, True, True),
    ("https://compatible.example/v1", True, None, None),
    ("https://compatible.example/v1", True, True, True),
])
def test_chat_single_proposal_is_enforced_only_on_supported_interactive_route(base_url, interactive, initial, expected):
    from core.yichen_llm_workbench.v2.agent_runtime.provider_items import InteractiveWireOptions

    tools = [{"type": "function", "function": {"name": "read", "parameters": {"type": "object"}}}]
    channel = ChannelConfig(channel_id="openai", provider_id="openai", adapter="openai", enabled=True,
        base_url=base_url, auth_kind="bearer", api_key="sk-test", models=[_model()],
        options={"api_variant": "openai_chat_completions"})
    request = _request().model_copy(update={
        "input": {"messages": [{"role": "user", "content": "read"}], INTERNAL_NATIVE_TOOL_STATE_KEY: True},
        "parameters": {"tools": tools, **({} if initial is None else {"parallel_tool_calls": initial})},
    })
    seen = []

    def handler(http_request):
        payload = json.loads(http_request.content)
        seen.append(payload)
        assert payload["tools"] == tools
        if expected is None:
            assert "parallel_tool_calls" not in payload
        else:
            assert payload["parallel_tool_calls"] is expected
        if payload.get("stream"):
            frame = {"id": "fixture", "choices": [{"index": 0, "delta": {"content": "done"}, "finish_reason": "stop"}]}
            return httpx.Response(200, text=f"data: {json.dumps(frame)}\n\ndata: [DONE]\n\n",
                                  headers={"content-type": "text/event-stream"})
        return httpx.Response(200, json={"choices": [{"message": {"content": "done"}, "finish_reason": "stop"}]})

    client = ProviderClient(channel, RuntimeConfig(), transport=httpx.MockTransport(handler))
    try:
        if interactive:
            def observe(_kind, _payload):
                pass
            observe.interactive = InteractiveWireOptions(output_limit=None, expose_items=False, compact=False)
            client.bind_wire_observer(observe)
        assert client.execute(request, _model())["data"]["text"] == "done"
        assert len(seen) == 1
    finally:
        client.close()


@pytest.mark.parametrize(
    ("model_parameters", "request_parameters", "expected"),
    [
        ({}, {}, None),
        ({"max_output_tokens": 2048}, {}, None),
        ({"num_predict": 2048}, {"num_predict": 262_144}, None),
        ({"max_output_tokens": 2048}, {"max_tokens": 262_144}, None),
        ({"max_tokens": 2048}, {"max_output_tokens": 262_144}, None),
    ],
)
def test_output_token_parameter_precedence(
    model_parameters: dict[str, int],
    request_parameters: dict[str, int],
    expected: int | None,
) -> None:
    model = _model().model_copy(
        update={"default_parameters": model_parameters},
    )
    request = _request().model_copy(update={"parameters": request_parameters})

    parameters = merged_provider_parameters(model, request)

    if expected is None:
        assert "max_tokens" not in parameters
    else:
        assert parameters["max_tokens"] == expected
    assert "max_output_tokens" not in parameters
    assert "num_predict" not in parameters


def test_provider_usage_request_controls_are_never_transmitted() -> None:
    model = _model().model_copy(
        update={
            "default_parameters": {
                "usage": True,
                "include_usage": True,
                "return_usage": True,
                "stream_options": {"include_usage": True},
                "temperature": 0.25,
            }
        },
    )
    request = _request().model_copy(
        update={
            "parameters": {
                "usage": {"requested": True},
                "stream_options": {"include_usage": True},
            }
        }
    )

    assert merged_provider_parameters(model, request) == {"temperature": 0.25}


def test_provider_context_length_rejection_is_returned_without_route_guessing() -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            400,
            json={
                "error": {
                    "code": "context_length_exceeded",
                    "message": "maximum context length exceeded",
                }
            },
        )

    channel = ChannelConfig(
        channel_id="managed",
        provider_id="compatible",
        adapter="openai",
        enabled=True,
        base_url="https://compatible.example/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
        options={"api_variant": "openai_chat_completions"},
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
    )
    try:
        with pytest.raises(ProviderExecutionError) as captured:
            client.execute(_request(), _model())
    finally:
        client.close()

    assert captured.value.code == "llm.provider_context_length_unsupported"
    assert captured.value.retryable is False
    assert "Lower the Workbench context width" in captured.value.message


def test_request_thinking_override_is_local_and_preserves_model_defaults() -> None:
    model = _model().model_copy(
        update={
            "default_parameters": {
                "temperature": 0.2,
                "think": True,
            }
        }
    )
    request = _request().model_copy(
        update={
            "parameters": {
                "max_tokens": 4096,
                "temperature": 0.7,
                "provider_options": {"think": False},
            }
        }
    )

    overridden = merged_provider_parameters(model, request)
    subsequent = merged_provider_parameters(
        model,
        _request().model_copy(update={"parameters": {"max_tokens": 4096}}),
    )

    assert overridden["temperature"] == 0.7
    assert overridden["think"] is False
    assert subsequent["temperature"] == 0.2
    assert subsequent["think"] is True
    assert model.default_parameters == {"temperature": 0.2, "think": True}


def test_explicit_null_removes_inherited_provider_structure_controls() -> None:
    model = _model().model_copy(
        update={
            "default_parameters": {
                "temperature": 0.2,
                "response_format": {"type": "json_object"},
                "tools": [{"type": "function", "function": {"name": "legacy"}}],
                "tool_choice": "required",
                "max_tokens": 4096,
            }
        }
    )
    request = _request().model_copy(
        update={
            "parameters": {
                "response_format": None,
                "tools": None,
                "tool_choice": None,
            }
        }
    )

    merged = merged_provider_parameters(model, request)

    assert merged == {"temperature": 0.2}
    assert model.default_parameters["response_format"] == {"type": "json_object"}


@pytest.mark.parametrize(
    ("response_format", "expected"),
    [
        ("json_object", {"type": "json_object"}),
        (
            {
                "type": "json_schema",
                "json_schema": {
                    "name": "resource_fact",
                    "strict": True,
                    "schema": {"type": "object"},
                },
            },
            {
                "type": "json_schema",
                "json_schema": {
                    "name": "resource_fact",
                    "strict": True,
                    "schema": {"type": "object"},
                },
            },
        ),
    ],
)
def test_chat_completions_normalizes_only_string_json_object_response_format(
    response_format: object,
    expected: dict[str, object],
) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        payload = json.loads(request.content)
        assert request.url.path == "/v1/chat/completions"
        assert payload["response_format"] == expected
        assert all(
            key not in payload
            for key in (
                "features",
                "think",
                "keep_alive",
                "enable_search",
                "search_options",
                "web_search_options",
                "include",
                "tools",
            )
        )
        return httpx.Response(
            200,
            json={
                "choices": [
                    {
                        "message": {"role": "assistant", "content": "{}"},
                        "finish_reason": "stop",
                    }
                ]
            },
        )

    channel = ChannelConfig(
        channel_id="openai",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://compatible.example/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
        options={"api_variant": "openai_chat_completions"},
    )
    request = _request().model_copy(
        update={
            "parameters": {
                **_request().parameters,
                "response_format": response_format,
                "features": {"web_search": True, "thinking": False},
                "provider_options": {"think": False, "keep_alive": "5m"},
            }
        }
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
    )
    try:
        result = client.execute(request, _model())
    finally:
        client.close()

    assert result["data"]["text"] == "{}"


def test_openai_responses_preserves_sources_without_enabling_workbench_search() -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        assert request.url.path == "/v1/responses"
        assert request.headers["Authorization"] == "Bearer sk-test"
        assert request.extensions["timeout"] == {
            "connect": 120.0,
            "read": 1800.0,
            "write": 120.0,
            "pool": 120.0,
        }
        payload = json.loads(request.content)
        assert "tools" not in payload
        assert "web_search_options" not in payload
        assert "include" not in payload
        assert "max_output_tokens" not in payload
        assert payload["text"] == {"format": {"type": "json_object"}}
        assert "max_tokens" not in payload
        assert "think" not in payload
        assert "keep_alive" not in payload
        return httpx.Response(
            200,
            json={
                "id": "response-1",
                "status": "completed",
                "output": [
                    {
                        "type": "message",
                        "content": [
                            {
                                "type": "output_text",
                                "text": "answer",
                                "annotations": [
                                    {
                                        "url": "https://example.com/source",
                                        "title": "Source",
                                    }
                                ],
                            }
                        ],
                    }
                ],
                "usage": {"input_tokens": 2, "output_tokens": 3, "total_tokens": 5},
            },
        )

    channel = ChannelConfig(
        channel_id="openai",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://api.openai.com/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
        options={"api_variant": "responses"},
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
    )
    request = _request().model_copy(
        update={
            "parameters": {
                **_request().parameters,
                "response_format": "json_object",
                "features": {"web_search": True, "thinking": False},
                "provider_options": {
                    "think": False,
                    "keep_alive": "5m",
                    # Bypass model validation to exercise the provider's final
                    # defense: remote search controls are stripped.
                    "web_search_options": {"type": "computer_use_preview"},
                },
            }
        }
    )
    try:
        result = client.execute(request, _model())
    finally:
        client.close()

    assert result["data"]["text"] == "answer"
    assert result["data"]["web_sources"] == [
        {"url": "https://example.com/source", "title": "Source"}
    ]
    assert "native_search_calls" not in result["data"]


def test_openai_native_search_coexists_with_function_tools_and_reports_evidence() -> (
    None
):
    function_tool = {
        "type": "function",
        "function": {
            "name": "submit_stage2_node_result",
            "description": "Submit the completed resource node.",
            "parameters": {"type": "object", "additionalProperties": False},
        },
    }

    def handler(request: httpx.Request) -> httpx.Response:
        assert request.url.path == "/v1/responses"
        payload = json.loads(request.content)
        assert payload["tools"] == [
            {
                "type": "function",
                "name": "submit_stage2_node_result",
                "description": "Submit the completed resource node.",
                "parameters": {
                    "type": "object", "additionalProperties": False,
                    "properties": {}, "required": [],
                },
                "strict": True,
            },
            {"type": "web_search"},
        ]
        assert payload["parallel_tool_calls"] is False
        assert INTERNAL_NATIVE_WEB_SEARCH_KEY not in payload
        return httpx.Response(
            200,
            json={
                "id": "resp-native-search",
                "status": "completed",
                "output": [
                    {
                        "type": "web_search_call",
                        "status": "completed",
                        "action": {
                            "type": "search",
                            "query": "CPU-Z developer",
                            "sources": [
                                {
                                    "url": "https://www.cpuid.com/softwares/cpu-z.html",
                                    "title": "CPU-Z",
                                }
                            ],
                        },
                    },
                    {
                        "type": "message",
                        "content": [{"type": "output_text", "text": "CPUID"}],
                    },
                ],
            },
        )

    channel = ChannelConfig(
        channel_id="openai",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://api.openai.com/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
    )
    request = _request().model_copy(
        update={
            "input": {
                "messages": [{"role": "user", "content": "search"}],
                INTERNAL_NATIVE_TOOL_STATE_KEY: True,
                INTERNAL_NATIVE_WEB_SEARCH_KEY: "openai_responses",
            },
            "parameters": {
                "tools": [function_tool],
                "parallel_tool_calls": False,
            },
        }
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
    )
    try:
        result = client.execute(request, _model())
    finally:
        client.close()

    assert result["data"]["native_web_search"] == {
        "status": "succeeded",
        "provider": "openai_responses",
        "sources": [
            {
                "url": "https://www.cpuid.com/softwares/cpu-z.html",
                "title": "CPU-Z",
            }
        ],
        "result_count": 1,
    }


def test_openai_native_search_requires_completed_call_evidence() -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            200,
            json={
                "id": "resp-no-search-call",
                "status": "completed",
                "output": [
                    {
                        "type": "message",
                        "content": [
                            {
                                "type": "output_text",
                                "text": "answer",
                                "annotations": [
                                    {"url": "https://example.com", "title": "Example"}
                                ],
                            }
                        ],
                    }
                ],
            },
        )

    channel = ChannelConfig(
        channel_id="openai",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://api.openai.com/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
    )
    request = _request().model_copy(
        update={
            "input": {
                "messages": [{"role": "user", "content": "search"}],
                INTERNAL_NATIVE_WEB_SEARCH_KEY: "openai_responses",
            }
        }
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
    )
    try:
        result = client.execute(request, _model())
    finally:
        client.close()

    assert "native_web_search" not in result["data"]
    assert result["data"]["web_sources"] == [
        {"url": "https://example.com", "title": "Example"}
    ]


def test_openai_responses_native_tool_round_trip_uses_responses_shapes() -> None:
    chat_tools = [
        {
            "type": "function",
            "function": {
                "name": "resource_stage1_boundary_read",
                "description": "Read the frozen Stage1 boundary context.",
                "parameters": {
                    "type": "object",
                    "properties": {"base_revision": {"type": "integer"}},
                    "required": ["base_revision"],
                    "additionalProperties": False,
                },
                "strict": True,
                "internal_note": "must not reach the provider",
            },
            "internal_wrapper": "must not reach the provider",
        }
    ]
    responses_tools = [
        {
            "type": "function",
            "name": "resource_stage1_boundary_read",
            "description": "Read the frozen Stage1 boundary context.",
            "parameters": {
                "type": "object",
                "properties": {"base_revision": {"type": "integer"}},
                "required": ["base_revision"],
                "additionalProperties": False,
            },
            "strict": True,
        }
    ]
    payloads: list[dict[str, object]] = []

    def handler(request: httpx.Request) -> httpx.Response:
        assert request.url.path == "/v1/responses"
        payload = json.loads(request.content)
        payloads.append(payload)
        assert payload["tools"] == responses_tools
        assert payload["parallel_tool_calls"] is False
        assert INTERNAL_NATIVE_TOOL_STATE_KEY not in payload
        assert "features" not in payload
        assert "max_tokens" not in payload
        assert "function" not in payload["tools"][0]
        if len(payloads) == 1:
            assert payload["input"] == [
                {
                    "role": "user",
                    "content": [{"type": "input_text", "text": "read"}],
                }
            ]
            return httpx.Response(
                200,
                json={
                    "id": "response-tool-call",
                    "status": "completed",
                    "output": [
                        {
                            "type": "function_call",
                            "id": "fc-1",
                            "call_id": "call-1",
                            "name": "resource_stage1_boundary_read",
                            "arguments": '{"base_revision":1}',
                            "status": "completed",
                        }
                    ],
                },
            )
        assert payload["input"] == [
            {
                "role": "user",
                "content": [{"type": "input_text", "text": "read"}],
            },
            {
                "role": "assistant",
                "content": [{"type": "input_text", "text": "Inspecting boundary."}],
            },
            {
                "type": "function_call",
                "call_id": "call-1",
                "name": "resource_stage1_boundary_read",
                "arguments": '{"base_revision":1}',
            },
            {
                "type": "function_call_output",
                "call_id": "call-1",
                "output": '{"status":"succeeded"}',
            },
        ]
        return httpx.Response(
            200,
            json={
                "id": "response-final",
                "status": "completed",
                "output": [
                    {
                        "type": "message",
                        "content": [{"type": "output_text", "text": "done"}],
                    }
                ],
            },
        )

    channel = ChannelConfig(
        channel_id="openai",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://api.openai.com/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
        options={"api_variant": "responses"},
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
    )
    first_request = _request().model_copy(
        update={
            "input": {
                "messages": [{"role": "user", "content": "read"}],
                INTERNAL_NATIVE_TOOL_STATE_KEY: True,
            },
            "parameters": {
                "max_tokens": 4096,
                "features": {"thinking": False},
                "tools": chat_tools,
                "parallel_tool_calls": False,
            },
        }
    )
    try:
        first = client.execute(first_request, _model())
        second = client.execute(
            first_request.model_copy(
                update={
                    "input": {
                        "messages": [
                            {"role": "user", "content": "read"},
                            {
                                "role": "assistant",
                                "content": "Inspecting boundary.",
                                "tool_calls": [
                                    {
                                        "id": "call-1",
                                        "type": "function",
                                        "function": {
                                            "name": "resource_stage1_boundary_read",
                                            "arguments": '{"base_revision":1}',
                                        },
                                    }
                                ],
                            },
                            {
                                "role": "tool",
                                "tool_call_id": "call-1",
                                "content": '{"status":"succeeded"}',
                            },
                        ],
                        INTERNAL_NATIVE_TOOL_STATE_KEY: True,
                    }
                }
            ),
            _model(),
        )
    finally:
        client.close()

    assert first["data"]["tool_calls"] == [
        {
            "call_id": "call-1",
            "name": "resource_stage1_boundary_read",
            "arguments": '{"base_revision":1}',
        }
    ]
    assert second["data"]["text"] == "done"
    assert len(payloads) == 2


def test_responses_tool_state_requires_internal_trust() -> None:
    messages = [
        {"role": "user", "content": "read"},
        {
            "role": "assistant",
            "content": None,
            "tool_calls": [
                {
                    "id": "call-1",
                    "type": "function",
                    "function": {
                        "name": "resource_stage1_boundary_read",
                        "arguments": "{}",
                    },
                }
            ],
        },
    ]

    with pytest.raises(ProviderExecutionError, match="tool state"):
        ProviderClient._responses_input(messages)

    external_payload = _request().model_dump(mode="python")
    external_payload["input"][INTERNAL_NATIVE_TOOL_STATE_KEY] = True
    with pytest.raises(ValueError, match="tool controls"):
        JobRequest.model_validate(external_payload)

    external_payload = _request().model_dump(mode="python")
    external_payload["parameters"]["tools"] = []
    with pytest.raises(ValueError, match="tool controls"):
        JobRequest.model_validate(external_payload)

    channel = ChannelConfig(
        channel_id="openai",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://api.openai.com/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
        options={"api_variant": "responses"},
    )

    def reject_network_call(_request: httpx.Request) -> httpx.Response:
        raise AssertionError("untrusted tool controls reached the provider")

    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(reject_network_call),
    )
    bypassed_validation = _request().model_copy(
        update={
            "parameters": {
                "tools": [],
                "parallel_tool_calls": False,
            }
        }
    )
    try:
        with pytest.raises(ProviderExecutionError, match="reserved"):
            client.execute(bypassed_validation, _model())
    finally:
        client.close()


@pytest.mark.parametrize(
    "key",
    [
        "timeout_ms",
        "agent_session_timeout_seconds",
        "provider_turn_timeout_seconds",
        "generation_read_timeout_seconds",
        "request_timeout_seconds",
    ],
)
def test_public_toolbox_request_cannot_set_workbench_scheduling(key: str) -> None:
    payload = _request().model_dump(mode="python")
    payload["parameters"] = {key: 30_000}
    with pytest.raises(ValueError, match="scheduling controls"):
        JobRequest.model_validate(payload)

    payload["parameters"] = {"provider_options": {key: 30_000}}
    with pytest.raises(ValueError, match="request fields"):
        JobRequest.model_validate(payload)


def test_non_chat_provider_timeout_is_workbench_owned() -> None:
    payload = _request().model_dump(mode="python")
    payload.update(
        {
            "operation": "embedding",
            "input": {"texts": ["one", "two"]},
            "parameters": {},
        }
    )
    public_request = JobRequest.model_validate(payload)
    assert _request_generation_timeout_seconds(public_request, 45.0) == 45.0

    internal_provider_request = public_request.model_copy(
        update={"parameters": {"timeout_ms": 20_000}}
    )
    assert _request_generation_timeout_seconds(internal_provider_request, 45.0) == 20.0


def test_compatible_responses_does_not_enable_provider_search() -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        assert request.url.path == "/api/plan/v3/responses"
        payload = json.loads(request.content)
        assert "tools" not in payload
        assert "include" not in payload
        assert "web_search_options" not in payload
        assert "max_tokens" not in payload
        assert "max_output_tokens" not in payload
        return httpx.Response(
            200,
            json={
                "id": "response-1",
                "status": "completed",
                "output": [
                    {
                        "type": "message",
                        "content": [{"type": "output_text", "text": "answer"}],
                    }
                ],
            },
        )

    channel = ChannelConfig(
        channel_id="volcano-plan",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://ark.cn-beijing.volces.com/api/plan/v3",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
        options={"api_variant": "responses"},
    )
    request = _request().model_copy(
        update={
            "channel_id": "volcano-plan",
            "parameters": {
                "features": {"web_search": True},
            },
        }
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
    )
    try:
        result = client.execute(request, _model())
    finally:
        client.close()

    assert result["data"]["text"] == "answer"


def test_generation_read_timeout_uses_configured_bound() -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        assert request.extensions["timeout"] == {
            "connect": 300.0,
            "read": 900.0,
            "write": 300.0,
            "pool": 300.0,
        }
        return httpx.Response(
            200,
            json={
                "choices": [
                    {
                        "message": {"role": "assistant", "content": "answer"},
                        "finish_reason": "stop",
                    }
                ]
            },
        )

    channel = ChannelConfig(
        channel_id="openai",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://compatible.example/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
        options={"api_variant": "openai_chat_completions"},
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(
            request_timeout_seconds=300,
            generation_read_timeout_seconds=900,
        ),
        transport=httpx.MockTransport(handler),
    )
    try:
        result = client.execute(_request(), _model())
    finally:
        client.close()

    assert result["data"]["text"] == "answer"


def test_request_timeout_ms_controls_generation_without_reaching_provider_payload() -> (
    None
):
    def handler(request: httpx.Request) -> httpx.Response:
        assert request.extensions["timeout"] == {
            "connect": 30.0,
            "read": 45.0,
            "write": 30.0,
            "pool": 30.0,
        }
        payload = json.loads(request.content)
        assert "timeout_ms" not in payload
        return httpx.Response(
            200,
            json={
                "choices": [
                    {
                        "message": {"role": "assistant", "content": "answer"},
                        "finish_reason": "stop",
                    }
                ]
            },
        )

    channel = ChannelConfig(
        channel_id="openai",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://compatible.example/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
        options={"api_variant": "openai_chat_completions"},
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(
            request_timeout_seconds=30,
            generation_read_timeout_seconds=900,
        ),
        transport=httpx.MockTransport(handler),
    )
    request = _request().model_copy(
        update={"parameters": {"max_tokens": 4096, "timeout_ms": 45_000}},
    )
    try:
        result = client.execute(request, _model())
    finally:
        client.close()

    assert result["data"]["text"] == "answer"


def test_internal_provider_timeout_accepts_the_full_agent_budget_range() -> None:
    maximum = _request().model_copy(
        update={"parameters": {"timeout_ms": 7_200_000}},
    )
    assert _request_generation_timeout_seconds(maximum, 30.0) == 7_200.0

    excessive = maximum.model_copy(
        update={"parameters": {"timeout_ms": 7_200_001}},
    )
    with pytest.raises(ProviderExecutionError, match="7200000"):
        _request_generation_timeout_seconds(excessive, 30.0)


def test_invalid_request_timeout_does_not_poison_provider_client() -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            200,
            json={
                "choices": [
                    {
                        "message": {"role": "assistant", "content": "answer"},
                        "finish_reason": "stop",
                    }
                ]
            },
        )

    channel = ChannelConfig(
        channel_id="openai",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://compatible.example/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
    )
    invalid = _request().model_copy(
        update={"parameters": {"timeout_ms": "forever"}},
    )
    try:
        with pytest.raises(ProviderExecutionError) as captured:
            client.execute(invalid, _model())
        result = client.execute(_request(), _model())
    finally:
        client.close()

    assert captured.value.code == "llm.request_invalid"
    assert result["data"]["text"] == "answer"


@pytest.mark.parametrize(
    ("response", "expected_code"),
    [
        ([], "llm.provider_response_invalid.not_object"),
        ({}, "llm.provider_response_invalid.no_choices"),
        (
            {"choices": [{}]},
            "llm.provider_response_invalid.no_message",
        ),
    ],
)
def test_chat_completion_invalid_response_uses_stable_safe_subcode(
    response: object,
    expected_code: str,
) -> None:
    channel = ChannelConfig(
        channel_id="openai",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://compatible.example/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
        options={"api_variant": "openai_chat_completions"},
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(max_retries=3),
        transport=httpx.MockTransport(
            lambda _request: httpx.Response(200, json=response),
        ),
    )
    try:
        with pytest.raises(ProviderExecutionError) as captured:
            client.execute(_request(), _model())
    finally:
        client.close()

    assert captured.value.code == expected_code
    assert captured.value.retryable is False
    assert "secret-provider-body" not in captured.value.message


def test_chat_json_response_limit_accepts_boundary_and_rejects_larger_200(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    channel = ChannelConfig(
        channel_id="openai",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://compatible.example/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
        options={"api_variant": "openai_chat_completions"},
    )
    encoded = json.dumps(
        {
            "choices": [
                {
                    "message": {"role": "assistant", "content": "boundary"},
                    "finish_reason": "stop",
                }
            ]
        },
        separators=(",", ":"),
    ).encode("utf-8")
    monkeypatch.setattr(
        providers_module,
        "_CHAT_JSON_RESPONSE_LIMIT_BYTES",
        len(encoded),
    )

    def client_for(content: bytes) -> ProviderClient:
        return ProviderClient(
            channel,
            RuntimeConfig(),
            transport=httpx.MockTransport(
                lambda _request: httpx.Response(
                    200,
                    content=content,
                    headers={"content-type": "application/json; charset=utf-8"},
                )
            ),
        )

    boundary = client_for(encoded)
    try:
        assert boundary.execute(_request(), _model())["data"]["text"] == "boundary"
    finally:
        boundary.close()

    oversized = client_for(encoded + b" ")
    try:
        with pytest.raises(ProviderExecutionError) as captured:
            oversized.execute(_request(), _model())
    finally:
        oversized.close()
    assert captured.value.code == "llm.provider_response_too_large"
    assert captured.value.retryable is False


@pytest.mark.parametrize(
    ("content", "headers", "expected_code"),
    [
        (
            b'\x7b"choices":[]\x7d',
            {"content-type": "text/plain"},
            "llm.provider_response_invalid.content_type",
        ),
        (
            b'\x7b"choices":[\xff]\x7d',
            {"content-type": "application/json"},
            "llm.provider_response_invalid.encoding",
        ),
        (
            b'{not-json}',
            {"content-type": "application/json"},
            "llm.provider_response_invalid.json",
        ),
    ],
)
def test_success_response_json_envelope_fails_closed(
    content: bytes,
    headers: dict[str, str],
    expected_code: str,
) -> None:
    channel = ChannelConfig(
        channel_id="openai",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://compatible.example/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
        options={"api_variant": "openai_chat_completions"},
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(max_retries=3),
        transport=httpx.MockTransport(
            lambda _request: httpx.Response(200, content=content, headers=headers)
        ),
    )
    try:
        with pytest.raises(ProviderExecutionError) as captured:
            client.execute(_request(), _model())
    finally:
        client.close()

    assert captured.value.code == expected_code
    assert captured.value.retryable is False


def test_responses_invalid_response_uses_no_output_subcode() -> None:
    channel = ChannelConfig(
        channel_id="openai",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://api.openai.com/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
        options={"api_variant": "responses"},
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(max_retries=3),
        transport=httpx.MockTransport(
            lambda _request: httpx.Response(
                200,
                json={
                    "status": "completed",
                    "output": [],
                    "provider_debug": "secret-provider-body",
                },
            ),
        ),
    )
    try:
        with pytest.raises(ProviderExecutionError) as captured:
            client.execute(_request(), _model())
    finally:
        client.close()

    assert captured.value.code == "llm.provider_response_invalid.no_output"
    assert captured.value.retryable is False
    assert "secret-provider-body" not in captured.value.message


@pytest.mark.parametrize(
    ("status", "expected_code"),
    [
        ("failed", "llm.provider_response_failed"),
        ("incomplete", "llm.provider_response_incomplete"),
        ("cancelled", "llm.provider_response_cancelled"),
        ("queued", "llm.provider_response_nonterminal"),
        ("in_progress", "llm.provider_response_nonterminal"),
    ],
)
def test_responses_non_completed_status_rejects_partial_output(
    status: str,
    expected_code: str,
) -> None:
    calls = 0

    def handler(_request: httpx.Request) -> httpx.Response:
        nonlocal calls
        calls += 1
        return httpx.Response(
            200,
            json={
                "id": "response-partial",
                "status": status,
                "output_text": "partial output must not escape",
                "output": [
                    {
                        "type": "message",
                        "content": [
                            {
                                "type": "output_text",
                                "text": "partial output must not escape",
                            }
                        ],
                    }
                ],
            },
        )

    channel = ChannelConfig(
        channel_id="openai",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://api.openai.com/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
        options={"api_variant": "responses"},
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(max_retries=3),
        transport=httpx.MockTransport(handler),
    )
    try:
        with pytest.raises(ProviderExecutionError) as captured:
            client.execute(_request(), _model())
    finally:
        client.close()

    assert captured.value.code == expected_code
    assert captured.value.retryable is False
    assert "partial output" not in captured.value.message
    assert calls == 1


@pytest.mark.parametrize("status", [None, "succeeded", 1])
def test_official_responses_requires_a_known_status(status: object) -> None:
    response: dict[str, object] = {
        "output": [
            {
                "type": "message",
                "content": [{"type": "output_text", "text": "answer"}],
            }
        ]
    }
    if status is not None:
        response["status"] = status
    channel = ChannelConfig(
        channel_id="openai",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://api.openai.com/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
        options={"api_variant": "responses"},
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(
            lambda _request: httpx.Response(200, json=response),
        ),
    )
    try:
        with pytest.raises(ProviderExecutionError) as captured:
            client.execute(_request(), _model())
    finally:
        client.close()

    assert captured.value.code == "llm.provider_response_invalid.status"
    assert captured.value.retryable is False


def test_compatible_responses_allows_legacy_missing_status() -> None:
    channel = ChannelConfig(
        channel_id="compatible",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://compatible.example/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
        options={"api_variant": "responses"},
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(
            lambda _request: httpx.Response(
                200,
                json={
                    "id": "legacy-compatible-response",
                    "output": [
                        {
                            "type": "message",
                            "content": [
                                {"type": "output_text", "text": "answer"}
                            ],
                        }
                    ],
                },
            ),
        ),
    )
    request = _request().model_copy(update={"channel_id": "compatible"})
    try:
        result = client.execute(request, _model())
    finally:
        client.close()

    assert result["data"]["text"] == "answer"
    assert result["data"]["status"] is None


def test_responses_background_mode_is_rejected_before_provider_call() -> None:
    called = threading.Event()

    def handler(_request: httpx.Request) -> httpx.Response:
        called.set()
        raise AssertionError("background request reached the provider")

    channel = ChannelConfig(
        channel_id="openai",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://api.openai.com/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
        options={"api_variant": "responses"},
    )
    request = _request().model_copy(
        update={"parameters": {"provider_options": {"background": True}}},
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
    )
    try:
        with pytest.raises(ProviderExecutionError) as captured:
            client.execute(request, _model())
    finally:
        client.close()

    assert captured.value.code == "llm.background_not_supported"
    assert captured.value.retryable is False
    assert not called.is_set()


def test_non_generation_request_keeps_bounded_read_timeout() -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        assert request.extensions["timeout"] == {
            "connect": 120.0,
            "read": 120.0,
            "write": 120.0,
            "pool": 120.0,
        }
        payload = json.loads(request.content)
        assert "max_tokens" not in payload
        assert "max_output_tokens" not in payload
        return httpx.Response(
            200,
            json={"data": [{"embedding": [0.1, 0.2]}]},
        )

    model = ModelSpec(
        model_id="embedding",
        provider_model="embedding-test",
        operations={Operation.EMBEDDING},
    )
    channel = ChannelConfig(
        channel_id="openai",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://compatible.example/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[model],
        options={"api_variant": "openai_chat_completions"},
    )
    request = JobRequest(
        job_id="embedding-job",
        step_id="embedding-step",
        channel_id="openai",
        model_id="embedding",
        operation=Operation.EMBEDDING,
        input={"texts": ["hello"]},
        parameters={},
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
    )
    try:
        result = client.execute(request, model)
    finally:
        client.close()

    assert result["data"]["embeddings"] == [[0.1, 0.2]]


class _CancellationBlockingTransport(httpx.BaseTransport):
    def __init__(self) -> None:
        self.entered = threading.Event()
        self.closed = threading.Event()

    def handle_request(self, request: httpx.Request) -> httpx.Response:
        self.entered.set()
        if not self.closed.wait(timeout=2):
            raise AssertionError("remote request was not interrupted")
        raise httpx.ReadError("request transport closed", request=request)

    def close(self) -> None:
        self.closed.set()


class _RetryThenSilentTransport(httpx.BaseTransport):
    def __init__(self) -> None:
        self.calls = 0
        self.closed = threading.Event()
        self.silent_request_entered = threading.Event()

    def handle_request(self, request: httpx.Request) -> httpx.Response:
        self.calls += 1
        if self.calls == 1:
            return httpx.Response(
                503,
                json={"error": {"message": "retry once"}},
                request=request,
            )
        self.silent_request_entered.set()
        if not self.closed.wait(timeout=2):
            raise AssertionError("silent generation exceeded its total timeout")
        raise httpx.ReadError("request transport closed", request=request)

    def close(self) -> None:
        self.closed.set()


class _ContinuousChunkStream(httpx.SyncByteStream):
    def __init__(self, transport: "_ContinuousChunkTransport") -> None:
        self._transport = transport

    def __iter__(self):
        yield b'{"choices": ['
        while not self._transport.closed.wait(0.01):
            self._transport.chunk_count += 1
            yield b" "

    def close(self) -> None:
        self._transport.closed.set()


class _ContinuousChunkTransport(httpx.BaseTransport):
    def __init__(self) -> None:
        self.calls = 0
        self.chunk_count = 0
        self.closed = threading.Event()

    def handle_request(self, request: httpx.Request) -> httpx.Response:
        self.calls += 1
        return httpx.Response(
            200,
            headers={"content-type": "application/json"},
            stream=_ContinuousChunkStream(self),
            request=request,
        )

    def close(self) -> None:
        self.closed.set()


def test_generation_job_does_not_hide_a_second_physical_provider_call() -> None:
    transport = _RetryThenSilentTransport()
    channel = ChannelConfig(
        channel_id="openai",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://compatible.example/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
        options={"api_variant": "openai_chat_completions"},
    )
    runtime = WorkbenchRuntime(
        RuntimeConfig(
            worker_threads=1,
            request_timeout_seconds=1,
            generation_read_timeout_seconds=0.4,
            max_retries=3,
        ),
        ChannelsConfig(channels=[channel]),
        provider_factory=lambda configured_channel, configured_runtime: ProviderClient(
            configured_channel,
            configured_runtime,
            transport=transport,
        ),
    )
    started_at = time.monotonic()
    runtime.start()
    try:
        runtime.submit(_request())
        deadline = time.monotonic() + 2
        while True:
            result = runtime.poll("job", "step")
            if result["state"] == "failed":
                break
            assert time.monotonic() < deadline
            time.sleep(0.01)

        assert not transport.silent_request_entered.is_set()
        assert transport.calls == 1
        assert time.monotonic() - started_at < 1
        assert result["error"]["code"] == "llm.provider_request_failed"
        assert result["error"]["retryability"] == "automatic"
    finally:
        runtime.stop()


def test_continuous_chunks_cannot_extend_generation_past_total_timeout() -> None:
    transport = _ContinuousChunkTransport()
    channel = ChannelConfig(
        channel_id="openai",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://compatible.example/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
        options={"api_variant": "openai_chat_completions"},
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(
            request_timeout_seconds=1,
            generation_read_timeout_seconds=0.12,
            max_retries=3,
        ),
        transport=transport,
    )
    started_at = time.monotonic()
    try:
        with pytest.raises(ProviderExecutionError) as captured:
            client.execute(_request(), _model())
    finally:
        client.close()

    assert captured.value.code == "llm.provider_generation_timeout"
    assert captured.value.retryable is True
    assert transport.calls == 1
    assert transport.chunk_count >= 3
    assert time.monotonic() - started_at < 1


def test_stream_true_is_rejected_before_non_streaming_provider_call() -> None:
    called = threading.Event()

    def handler(_request: httpx.Request) -> httpx.Response:
        called.set()
        raise AssertionError("streaming request reached the provider")

    channel = ChannelConfig(
        channel_id="openai",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://compatible.example/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
        options={"api_variant": "openai_chat_completions"},
    )
    request = _request().model_copy(
        update={"parameters": {"stream": True}},
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
    )
    try:
        with pytest.raises(ProviderExecutionError) as captured:
            client.execute(request, _model())
    finally:
        client.close()

    assert captured.value.code == "llm.streaming_not_supported"
    assert captured.value.retryable is False
    assert not called.is_set()


def test_long_remote_chat_remains_cancellable() -> None:
    transport = _CancellationBlockingTransport()
    channel = ChannelConfig(
        channel_id="openai",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://compatible.example/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
        options={"api_variant": "openai_chat_completions"},
    )
    cancellation = threading.Event()
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=transport,
    )
    client.bind_execution_context("invocation", cancellation)
    failures: list[BaseException] = []
    worker = threading.Thread(
        target=lambda: _capture_failure(
            failures,
            lambda: client.execute(
                _request().model_copy(update={"parameters": {}}),
                _model(),
            ),
        )
    )
    worker.start()
    assert transport.entered.wait(timeout=1)

    cancellation.set()
    worker.join(timeout=2)

    try:
        assert not worker.is_alive()
        assert len(failures) == 1
        assert isinstance(failures[0], ProviderExecutionError)
        assert failures[0].code == "llm.request_cancelled"
    finally:
        client.close()


def _capture_failure(
    failures: list[BaseException],
    action: Callable[[], object],
) -> None:
    try:
        action()
    except BaseException as error:
        failures.append(error)


def test_qwen_search_feature_is_not_translated_but_channel_sources_are_preserved() -> (
    None
):
    def handler(request: httpx.Request) -> httpx.Response:
        payload = json.loads(request.content)
        assert "enable_search" not in payload
        assert "search_options" not in payload
        assert "features" not in payload
        return httpx.Response(
            200,
            json={
                "choices": [
                    {
                        "message": {
                            "role": "assistant",
                            "content": "answer",
                            "search_info": {
                                "request_id": "search-1",
                                "query": "CPU-Z developer",
                                "search_results": [
                                    {
                                        "title": "CPU-Z",
                                        "url": "https://www.cpuid.com/softwares/cpu-z.html",
                                    }
                                ],
                            },
                        },
                        "finish_reason": "stop",
                    }
                ]
            },
        )

    channel = ChannelConfig(
        channel_id="qwen",
        provider_id="qwen",
        adapter="qwen",
        enabled=True,
        base_url="https://dashscope.example/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
    )
    request = _request().model_copy(
        update={"channel_id": "qwen"},
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
    )
    try:
        result = client.execute(request, _model())
    finally:
        client.close()

    assert result["data"]["text"] == "answer"
    assert result["data"]["web_sources"] == [
        {
            "url": "https://www.cpuid.com/softwares/cpu-z.html",
            "title": "CPU-Z",
        }
    ]
    assert "native_search_calls" not in result["data"]


def test_qwen_native_search_forces_official_search_and_preserves_functions() -> None:
    function_tool = {
        "type": "function",
        "function": {
            "name": "submit_stage2_node_result",
            "description": "Submit a node.",
            "parameters": {"type": "object"},
        },
    }

    def handler(request: httpx.Request) -> httpx.Response:
        assert request.url.path == "/compatible-mode/v1/chat/completions"
        payload = json.loads(request.content)
        assert payload["enable_search"] is True
        assert payload["search_options"] == {"forced_search": True}
        assert payload["tools"] == [function_tool]
        assert payload["parallel_tool_calls"] is False
        return httpx.Response(
            200,
            json={
                "id": "qwen-search",
                "choices": [
                    {
                        "message": {"role": "assistant", "content": "answer"},
                        "finish_reason": "stop",
                    }
                ],
            },
        )

    channel = ChannelConfig(
        channel_id="qwen",
        provider_id="qwen",
        adapter="qwen",
        enabled=True,
        base_url="https://dashscope.aliyuncs.com/compatible-mode/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
    )
    request = _request().model_copy(
        update={
            "channel_id": "qwen",
            "input": {
                "messages": [{"role": "user", "content": "search"}],
                INTERNAL_NATIVE_TOOL_STATE_KEY: True,
                INTERNAL_NATIVE_WEB_SEARCH_KEY: "qwen_chat",
            },
            "parameters": {
                "tools": [function_tool],
                "parallel_tool_calls": False,
            },
        }
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
    )
    try:
        result = client.execute(request, _model())
    finally:
        client.close()

    assert result["data"]["native_web_search"] == {
        "status": "succeeded",
        "provider": "qwen_chat",
        "sources": [],
        "result_count": 0,
    }


@pytest.mark.parametrize(
    ("web_search", "expected_status", "expected_count"),
    [
        (
            [
                {
                    "link": "https://example.com/glm-source",
                    "title": "GLM source",
                }
            ],
            "succeeded",
            1,
        ),
        ([], "no_results", 0),
    ],
)
def test_glm_native_search_appends_official_tool_and_normalizes_results(
    web_search: list[dict[str, str]],
    expected_status: str,
    expected_count: int,
) -> None:
    function_tool = {
        "type": "function",
        "function": {
            "name": "submit_stage2_node_result",
            "description": "Submit a node.",
            "parameters": {"type": "object"},
        },
    }

    def handler(request: httpx.Request) -> httpx.Response:
        assert request.url.path == "/api/paas/v4/chat/completions"
        payload = json.loads(request.content)
        assert payload["tools"] == [
            function_tool,
            {
                "type": "web_search",
                "web_search": {
                    "enable": True,
                    "search_engine": "search_pro",
                    "search_result": True,
                },
            },
        ]
        assert payload["tool_choice"] == "auto"
        return httpx.Response(
            200,
            json={
                "id": "glm-search",
                "web_search": web_search,
                "choices": [
                    {
                        "message": {"role": "assistant", "content": "answer"},
                        "finish_reason": "stop",
                    }
                ],
            },
        )

    channel = ChannelConfig(
        channel_id="glm",
        provider_id="glm",
        adapter="glm",
        enabled=True,
        base_url="https://open.bigmodel.cn/api/paas/v4",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
    )
    request = _request().model_copy(
        update={
            "channel_id": "glm",
            "input": {
                "messages": [{"role": "user", "content": "search"}],
                INTERNAL_NATIVE_TOOL_STATE_KEY: True,
                INTERNAL_NATIVE_WEB_SEARCH_KEY: "glm_chat",
            },
            "parameters": {
                "tools": [function_tool],
                "parallel_tool_calls": False,
            },
        }
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
    )
    try:
        result = client.execute(request, _model())
    finally:
        client.close()

    observation = result["data"]["native_web_search"]
    assert observation["status"] == expected_status
    assert observation["provider"] == "glm_chat"
    assert observation["result_count"] == expected_count


def test_volcengine_native_search_uses_official_responses_endpoint() -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        assert request.url.host == "ark.cn-beijing.volces.com"
        assert request.url.path == "/api/v3/responses"
        payload = json.loads(request.content)
        assert payload["tools"] == [{"type": "web_search"}]
        return httpx.Response(
            200,
            json={
                "id": "volc-search",
                "status": "completed",
                "output": [
                    {
                        "type": "web_search_call",
                        "status": "completed",
                        "action": {"type": "search", "sources": []},
                    },
                    {
                        "type": "message",
                        "content": [{"type": "output_text", "text": "answer"}],
                    },
                ],
            },
        )

    channel = ChannelConfig(
        channel_id="volcengine",
        provider_id="volcengine",
        adapter="volcengine",
        enabled=True,
        base_url="https://ark.cn-beijing.volces.com/api/v3",
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
    )
    request = _request().model_copy(
        update={
            "channel_id": "volcengine",
            "input": {
                "messages": [{"role": "user", "content": "search"}],
                INTERNAL_NATIVE_WEB_SEARCH_KEY: "volcengine_responses",
            },
        }
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
    )
    try:
        result = client.execute(request, _model())
    finally:
        client.close()

    assert result["data"]["native_web_search"] == {
        "status": "no_results",
        "provider": "volcengine_responses",
        "sources": [],
        "result_count": 0,
    }


@pytest.mark.parametrize(
    "channel",
    [
        ChannelConfig(
            channel_id="deepseek",
            provider_id="deepseek",
            adapter="deepseek",
            enabled=True,
            base_url="https://api.deepseek.com",
            auth_kind="bearer",
            api_key="sk-test",
            models=[_model()],
        ),
        ChannelConfig(
            channel_id="custom",
            provider_id="openai",
            adapter="openai",
            enabled=True,
            base_url="https://compatible.example/v1",
            auth_kind="bearer",
            api_key="sk-test",
            models=[_model()],
        ),
        ChannelConfig(
            channel_id="openai-disabled",
            provider_id="openai",
            adapter="openai",
            enabled=True,
            native_web_search_enabled=False,
            base_url="https://api.openai.com/v1",
            auth_kind="bearer",
            api_key="sk-test",
            models=[_model()],
        ),
    ],
)
def test_native_search_internal_kind_is_rejected_for_mismatch_or_disabled(
    channel: ChannelConfig,
) -> None:
    def reject_network_call(_request: httpx.Request) -> httpx.Response:
        raise AssertionError("invalid native search reached the provider")

    request = _request().model_copy(
        update={
            "channel_id": channel.channel_id,
            "input": {
                "messages": [{"role": "user", "content": "search"}],
                INTERNAL_NATIVE_WEB_SEARCH_KEY: "openai_responses",
            },
        }
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(reject_network_call),
    )
    try:
        with pytest.raises(ProviderExecutionError, match="does not match"):
            client.execute(request, _model())
    finally:
        client.close()


@pytest.mark.parametrize(
    "channel",
    [
        ChannelConfig(
            channel_id="deepseek",
            provider_id="deepseek",
            adapter="deepseek",
            enabled=True,
            base_url="https://api.deepseek.com",
            auth_kind="bearer",
            api_key="sk-test",
            models=[_model()],
        ),
        ChannelConfig(
            channel_id="custom",
            provider_id="openai",
            adapter="openai",
            enabled=True,
            base_url="https://compatible.example/v1",
            auth_kind="bearer",
            api_key="sk-test",
            models=[_model()],
        ),
    ],
)
def test_unsupported_channel_cannot_enable_search_with_caller_parameters(
    channel: ChannelConfig,
) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        payload = json.loads(request.content)
        assert "enable_search" not in payload
        assert "search_options" not in payload
        assert "web_search_options" not in payload
        assert "tools" not in payload
        return httpx.Response(
            200,
            json={
                "choices": [
                    {
                        "message": {"role": "assistant", "content": "answer"},
                        "finish_reason": "stop",
                    }
                ]
            },
        )

    request = _request().model_copy(
        update={
            "channel_id": channel.channel_id,
            "parameters": {
                "enable_search": True,
                "search_options": {"forced_search": True},
                "web_search_options": {"type": "web_search"},
            },
        }
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
    )
    try:
        result = client.execute(request, _model())
    finally:
        client.close()

    assert result["data"]["text"] == "answer"
    assert "native_web_search" not in result["data"]


def test_public_request_cannot_inject_native_search_control() -> None:
    payload = _request().model_dump(mode="python")
    payload["input"][INTERNAL_NATIVE_WEB_SEARCH_KEY] = "openai_responses"

    with pytest.raises(ValueError, match="tool controls"):
        JobRequest.model_validate(payload)


@pytest.mark.parametrize(
    ("base_url", "options", "expected_variant"),
    [
        ("https://api.openai.com/v1", {}, "responses"),
        (
            "https://api.openai.com/v1",
            {"api_variant": "openai_chat_completions"},
            "openai_chat_completions",
        ),
        (
            "https://ark.cn-beijing.volces.com/api/coding/v3",
            {"api_variant": "responses"},
            "openai_chat_completions",
        ),
        (
            "https://openai-compatible.example.com/v1",
            {},
            "openai_chat_completions",
        ),
    ],
)
def test_openai_api_variant_normalization(
    base_url: str,
    options: dict[str, str],
    expected_variant: str,
) -> None:
    channel = ChannelConfig(
        channel_id="openai",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url=base_url,
        auth_kind="bearer",
        api_key="sk-test",
        models=[_model()],
        options=options,
    )

    assert channel.options["api_variant"] == expected_variant


def test_openai_rejects_unknown_api_variant() -> None:
    with pytest.raises(ValueError, match="api_variant"):
        ChannelConfig(
            channel_id="openai",
            provider_id="openai",
            adapter="openai",
            enabled=True,
            base_url="https://openai-compatible.example.com/v1",
            auth_kind="bearer",
            api_key="sk-test",
            models=[_model()],
            options={"api_variant": "unknown"},
        )


def test_volcengine_coding_uses_chat_completions_when_responses_was_inherited() -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        assert request.url.path == "/api/coding/v3/chat/completions"
        assert request.headers["Authorization"] == "Bearer sk-test"
        payload = json.loads(request.content)
        assert payload["model"] == "ark-code-latest"
        assert payload["messages"] == [
            {"role": "user", "content": [{"type": "text", "text": "hi"}]}
        ]
        assert "max_tokens" not in payload
        assert "max_output_tokens" not in payload
        return httpx.Response(
            200,
            json={
                "id": "chat-1",
                "choices": [
                    {
                        "message": {"role": "assistant", "content": "answer"},
                        "finish_reason": "stop",
                    }
                ],
                "usage": {
                    "prompt_tokens": 2,
                    "completion_tokens": 3,
                    "total_tokens": 5,
                },
            },
        )

    model = ModelSpec(
        model_id="ark-code-latest",
        provider_model="ark-code-latest",
        operations={Operation.CHAT},
    )
    channel = ChannelConfig(
        channel_id="huoshan",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://ark.cn-beijing.volces.com/api/coding/v3",
        auth_kind="bearer",
        api_key="sk-test",
        models=[model],
        options={"api_variant": "responses"},
    )
    request = _request().model_copy(
        update={
            "channel_id": "huoshan",
            "model_id": "ark-code-latest",
            "parameters": {},
        }
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
    )
    try:
        result = client.execute(request, model)
    finally:
        client.close()

    assert channel.options["api_variant"] == "openai_chat_completions"
    assert result["data"]["text"] == "answer"
    assert result["usage"]["total_tokens"] == 5


@pytest.mark.parametrize(
    ("response_format", "expected_format"),
    [
        ("json_object", "json"),
        ({"type": "json_object"}, "json"),
        (
            {
                "type": "json_schema",
                "json_schema": {
                    "name": "resource_fact",
                    "strict": True,
                    "schema": {
                        "type": "object",
                        "properties": {"name": {"type": "string"}},
                    },
                },
            },
            {
                "type": "object",
                "properties": {"name": {"type": "string"}},
            },
        ),
    ],
)
def test_ollama_uses_native_chat_endpoint_without_api_key(
    response_format: object,
    expected_format: object,
) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        assert request.url.path == "/api/chat"
        assert "Authorization" not in request.headers
        payload = json.loads(request.content)
        assert payload["stream"] is True
        assert payload["think"] is False
        assert payload["keep_alive"] == "5m"
        assert payload["format"] == expected_format
        assert "num_predict" not in payload.get("options", {})
        assert "max_tokens" not in payload.get("options", {})
        return httpx.Response(
            200,
            json={
                "message": {"role": "assistant", "content": "local response"},
                "done": True,
                "done_reason": "stop",
                "prompt_eval_count": 1,
                "eval_count": 2,
            },
        )

    model = ModelSpec(
        model_id="qwen",
        provider_model="qwen2.5:7b",
        operations={Operation.CHAT},
    )
    channel = ChannelConfig(
        channel_id="ollama",
        provider_id="ollama",
        adapter="ollama",
        enabled=True,
        base_url="http://localhost:11434/api",
        auth_kind="none",
        models=[model],
        options={"api_variant": "native"},
    )
    request = _request().model_copy(
        update={
            "channel_id": "ollama",
            "model_id": "qwen",
            "parameters": {
                "max_tokens": 16_384,
                "response_format": response_format,
                "features": {"thinking": False},
                "provider_options": {"keep_alive": "5m"},
            },
        }
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
    )
    try:
        result = client.execute(request, model)
    finally:
        client.close()
    assert result["data"]["text"] == "local response"
    assert result["usage"]["total_tokens"] == 3


def test_ollama_omits_num_predict_without_task_output_requirement() -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        payload = json.loads(request.content)
        assert payload["stream"] is True
        assert "max_tokens" not in payload
        assert "num_predict" not in payload.get("options", {})
        return httpx.Response(
            200,
            json={
                "message": {"role": "assistant", "content": "uncapped"},
                "done": True,
                "done_reason": "stop",
            },
        )

    model = ModelSpec(
        model_id="qwen",
        provider_model="qwen2.5:7b",
        operations={Operation.CHAT},
        default_parameters={"max_output_tokens": 2_048, "num_predict": 2_048},
    )
    channel = ChannelConfig(
        channel_id="ollama",
        provider_id="ollama",
        adapter="ollama",
        enabled=True,
        base_url="http://localhost:11434/api",
        auth_kind="none",
        models=[model],
        options={"api_variant": "native"},
    )
    request = _request().model_copy(
        update={
            "channel_id": "ollama",
            "model_id": "qwen",
            "parameters": {},
        }
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
    )
    try:
        result = client.execute(request, model)
    finally:
        client.close()

    assert result["data"]["text"] == "uncapped"


def test_ollama_stream_maps_explicit_context_rejection() -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            200,
            json={"error": "input tokens exceed the model context length"},
        )

    model = ModelSpec(
        model_id="qwen",
        provider_model="qwen2.5:7b",
        operations={Operation.CHAT},
    )
    channel = ChannelConfig(
        channel_id="ollama",
        provider_id="ollama",
        adapter="ollama",
        enabled=True,
        base_url="http://localhost:11434/api",
        auth_kind="none",
        models=[model],
        options={"api_variant": "native"},
    )
    request = _request().model_copy(
        update={"channel_id": "ollama", "model_id": "qwen", "parameters": {}}
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
    )
    try:
        with pytest.raises(ProviderExecutionError) as captured:
            client.execute(request, model)
    finally:
        client.close()

    assert captured.value.code == "llm.provider_context_length_unsupported"
    assert captured.value.retryable is False


@pytest.mark.parametrize(
    ("url", "expected"),
    [
        ("http://localhost:11434/api", True),
        ("http://127.0.0.1:11434/api", True),
        ("http://[::1]:11434/api", True),
        ("https://api.example.com/v1", False),
    ],
)
def test_loopback_provider_bypasses_environment_proxy(
    url: str,
    expected: bool,
) -> None:
    assert _is_loopback_url(url) is expected


class _OllamaLeaseCoordinator:
    def __init__(self, *, unload_status: int = 200) -> None:
        self.lock = threading.Lock()
        self.unload_calls = 0
        self.unload_status = unload_status


class _OllamaLeaseStream(httpx.SyncByteStream):
    def __init__(self, transport: "_OllamaLeaseTransport") -> None:
        self.transport = transport

    def __iter__(self):
        self.transport.entered.set()
        while True:
            if self.transport.aborted.wait(timeout=0.01):
                raise RuntimeError("Ollama stream was interrupted")
            if self.transport.release.is_set():
                yield (
                    b'{"message":{"role":"assistant","content":"done"},'
                    b'"done":true,"done_reason":"stop","eval_count":1}\n'
                )
                return

    def close(self) -> None:
        if not self.transport.release.is_set():
            self.transport.aborted.set()


class _OllamaLeaseTransport(httpx.BaseTransport):
    def __init__(
        self,
        coordinator: _OllamaLeaseCoordinator,
    ) -> None:
        self.coordinator = coordinator
        self.entered = threading.Event()
        self.release = threading.Event()
        self.aborted = threading.Event()

    def handle_request(self, request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/generate"):
            with self.coordinator.lock:
                self.coordinator.unload_calls += 1
            return httpx.Response(
                self.coordinator.unload_status,
                json={},
                request=request,
            )
        assert request.url.path.endswith("/chat")
        return httpx.Response(
            200,
            headers={"content-type": "application/x-ndjson"},
            stream=_OllamaLeaseStream(self),
            request=request,
        )

    def close(self) -> None:
        self.aborted.set()


def _ollama_lease_channel() -> ChannelConfig:
    return ChannelConfig(
        channel_id="ollama-lease",
        provider_id="ollama",
        adapter="ollama",
        enabled=True,
        base_url="http://127.0.0.1:11434/api",
        auth_kind="none",
        models=[
            ModelSpec(
                model_id="qwen",
                provider_model="qwen3.5:9b-q8_0",
                operations={Operation.CHAT},
            )
        ],
        options={"api_variant": "native"},
    )


def _ollama_lease_request(job_id: str) -> JobRequest:
    return JobRequest(
        job_id=job_id,
        step_id="step",
        channel_id="ollama-lease",
        model_id="qwen",
        operation=Operation.CHAT,
        input={"messages": [{"role": "user", "content": "wait"}]},
        parameters={
            "max_tokens": 64,
            "provider_options": {"think": False},
        },
    )


def _run_provider(
    client: ProviderClient,
    request: JobRequest,
    model: ModelSpec,
    outputs: list[dict[str, object]],
    failures: list[BaseException],
) -> None:
    try:
        outputs.append(client.execute(request, model))
    except BaseException as error:
        failures.append(error)


def test_ollama_abort_defers_unload_until_the_last_shared_lease_exits() -> None:
    coordinator = _OllamaLeaseCoordinator()
    first_transport = _OllamaLeaseTransport(coordinator)
    second_transport = _OllamaLeaseTransport(coordinator)
    channel = _ollama_lease_channel()
    model = channel.models[0]
    first = ProviderClient(channel, RuntimeConfig(), transport=first_transport)
    second = ProviderClient(channel, RuntimeConfig(), transport=second_transport)
    first_outputs: list[dict[str, object]] = []
    second_outputs: list[dict[str, object]] = []
    first_failures: list[BaseException] = []
    second_failures: list[BaseException] = []
    first_worker = threading.Thread(
        target=_run_provider,
        args=(
            first,
            _ollama_lease_request("lease-first"),
            model,
            first_outputs,
            first_failures,
        ),
    )
    second_worker = threading.Thread(
        target=_run_provider,
        args=(
            second,
            _ollama_lease_request("lease-second"),
            model,
            second_outputs,
            second_failures,
        ),
    )
    first_worker.start()
    second_worker.start()
    assert first_transport.entered.wait(timeout=1)
    assert second_transport.entered.wait(timeout=1)

    aborted = first.abort()

    assert aborted.provider_interrupted is True
    assert aborted.resources_released is False
    assert aborted.diagnostic == "llm.ollama_unload_deferred_active_leases"
    assert coordinator.unload_calls == 0

    second_transport.release.set()
    first_worker.join(timeout=2)
    second_worker.join(timeout=2)
    try:
        assert not first_worker.is_alive()
        assert not second_worker.is_alive()
        assert not first_outputs
        assert len(first_failures) == 1
        assert isinstance(first_failures[0], ProviderExecutionError)
        assert first_failures[0].code == "llm.request_cancelled"
        assert not second_failures
        assert second_outputs[0]["data"]["text"] == "done"
        assert coordinator.unload_calls == 1
    finally:
        first.close()
        second.close()


def test_terminal_ollama_abort_releases_idle_model_after_client_close() -> None:
    coordinator = _OllamaLeaseCoordinator()
    transport = _OllamaLeaseTransport(coordinator)
    channel = _ollama_lease_channel().model_copy(
        update={"base_url": "http://127.0.0.1:11435/api"}
    )
    model = channel.models[0]
    client = ProviderClient(channel, RuntimeConfig(), transport=transport)
    transport.release.set()

    output = client.execute(
        _ollama_lease_request("terminal-idle-release"),
        model,
    )
    client.close()
    first = client.abort()
    second = client.abort()

    assert output["data"]["text"] == "done"
    assert first == second
    assert first.provider_interrupted is True
    assert first.resources_released is True
    assert first.diagnostic == "llm.ollama_abort_and_unload_completed"
    assert coordinator.unload_calls == 1


def test_terminal_ollama_abort_defers_while_shared_lease_is_active() -> None:
    coordinator = _OllamaLeaseCoordinator()
    first_transport = _OllamaLeaseTransport(coordinator)
    second_transport = _OllamaLeaseTransport(coordinator)
    channel = _ollama_lease_channel().model_copy(
        update={"base_url": "http://127.0.0.1:11436/api"}
    )
    model = channel.models[0]
    first = ProviderClient(channel, RuntimeConfig(), transport=first_transport)
    second = ProviderClient(channel, RuntimeConfig(), transport=second_transport)
    second_outputs: list[dict[str, object]] = []
    second_failures: list[BaseException] = []
    second_worker = threading.Thread(
        target=_run_provider,
        args=(
            second,
            _ollama_lease_request("terminal-shared-active"),
            model,
            second_outputs,
            second_failures,
        ),
    )
    second_worker.start()
    assert second_transport.entered.wait(timeout=1)
    first_transport.release.set()

    first.execute(
        _ollama_lease_request("terminal-shared-idle"),
        model,
    )
    first.close()
    aborted = first.abort()

    assert aborted.provider_interrupted is True
    assert aborted.resources_released is False
    assert aborted.diagnostic == "llm.ollama_unload_deferred_active_leases"
    assert coordinator.unload_calls == 0

    second_transport.release.set()
    second_worker.join(timeout=2)
    try:
        assert not second_worker.is_alive()
        assert not second_failures
        assert second_outputs[0]["data"]["text"] == "done"
        assert coordinator.unload_calls == 1
    finally:
        first.close()
        second.close()


def test_terminal_ollama_abort_preserves_unload_failure_receipt() -> None:
    coordinator = _OllamaLeaseCoordinator(unload_status=503)
    transport = _OllamaLeaseTransport(coordinator)
    channel = _ollama_lease_channel().model_copy(
        update={"base_url": "http://127.0.0.1:11437/api"}
    )
    model = channel.models[0]
    client = ProviderClient(channel, RuntimeConfig(), transport=transport)
    transport.release.set()

    client.execute(
        _ollama_lease_request("terminal-unload-failure"),
        model,
    )
    client.close()
    first = client.abort()
    second = client.abort()

    assert first == second
    assert first.provider_interrupted is True
    assert first.resources_released is False
    assert first.diagnostic == "llm.ollama_unload_rejected"
    assert coordinator.unload_calls == 3


def test_ollama_abort_reports_unload_failure_without_repeating_on_idempotent_cancel() -> (
    None
):
    coordinator = _OllamaLeaseCoordinator(unload_status=503)
    transport = _OllamaLeaseTransport(coordinator)
    channel = _ollama_lease_channel()
    model = channel.models[0]
    client = ProviderClient(channel, RuntimeConfig(), transport=transport)
    outputs: list[dict[str, object]] = []
    failures: list[BaseException] = []
    worker = threading.Thread(
        target=_run_provider,
        args=(
            client,
            _ollama_lease_request("unload-failure"),
            model,
            outputs,
            failures,
        ),
    )
    worker.start()
    assert transport.entered.wait(timeout=1)

    first = client.abort()
    second = client.abort()
    worker.join(timeout=2)
    try:
        assert not worker.is_alive()
        assert first == second
        assert first.provider_interrupted is True
        assert first.resources_released is False
        assert first.diagnostic == "llm.ollama_unload_rejected"
        assert coordinator.unload_calls == 3
        assert not outputs
        assert len(failures) == 1
        assert isinstance(failures[0], ProviderExecutionError)
        assert failures[0].code == "llm.request_cancelled"
    finally:
        client.close()
