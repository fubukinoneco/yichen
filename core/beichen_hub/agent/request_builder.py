from __future__ import annotations

from dataclasses import dataclass

from core.llm_core import (
    ArtifactPolicy,
    ChannelConfig,
    LLMInput,
    LLMParameters,
    LLMRequest,
    LLMRoute,
    ModelSpec,
    Operation,
    ToolChoice,
    ToolChoiceMode,
)
from core.llm_core.context_window_options import configured_context_window, official_openai_context

from ..contracts import InboundEvent, PromptAssembly, RunId
from ..errors import HUB_AGENT_PROTOCOL_INVALID, HubRuntimeError


@dataclass(frozen=True, slots=True)
class AgentRouteOutputLimit:
    tokens: int | None = None
    completion_tokens_alias: bool = False
    also_set_max_tokens: bool = False


def agent_route_output_limit(channel: ChannelConfig, model: ModelSpec) -> AgentRouteOutputLimit:
    defaults = model.default_parameters
    limits = [defaults.get("max_tokens"), configured_context_window(channel.options, model.model_id)]
    completion_alias = False
    if channel.adapter in {"openai", "volcengine"}:
        responses = channel.options.get("api_variant") == "responses"
        alias = "max_output_tokens" if responses else "max_completion_tokens"
        limits.append(defaults.get(alias))
        completion_alias = not responses and alias in defaults
    if proof := official_openai_context(channel, model):
        limits.append(proof["max_output_tokens"])
    if channel.adapter == "ollama":
        options = defaults.get("options")
        if isinstance(options, dict):
            limits.extend((options.get("num_predict"), options.get("num_ctx")))
    if channel.adapter == "llama_cpp":
        size = channel.options.get("context_size", 2048)
        if isinstance(size, str) and size.isascii() and size.isdecimal() and len(size) <= 5:
            size = int(size)
        if type(size) is int and 512 <= size <= 32768:
            limits.append(size)
        options = defaults.get("provider_options")
        if isinstance(options, dict):
            limits.append(options.get("max_tokens"))
    return AgentRouteOutputLimit(
        tokens=min((value for value in limits if type(value) is int and value > 0), default=None),
        completion_tokens_alias=completion_alias,
        also_set_max_tokens=completion_alias and "max_tokens" in defaults,
    )


def build_agent_request(
    *,
    root_event: InboundEvent,
    run_id: RunId,
    assembly: PromptAssembly,
    max_output_tokens: int | None = None,
    model_route: LLMRoute | None = None,
    route_output_limit: AgentRouteOutputLimit | None = None,
) -> LLMRequest:
    if max_output_tokens is not None and max_output_tokens <= 0:
        raise HubRuntimeError(
            HUB_AGENT_PROTOCOL_INVALID,
            "An explicit model output token limit must be positive.",
        )
    provider_options = {}
    if max_output_tokens is not None and route_output_limit is not None:
        if route_output_limit.tokens is not None:
            max_output_tokens = min(max_output_tokens, route_output_limit.tokens)
        if route_output_limit.completion_tokens_alias:
            # Some Chat Completions routes already use this alternate wire field.
            # Its model default otherwise takes precedence over max_tokens.
            provider_options["max_completion_tokens"] = max_output_tokens
            if not route_output_limit.also_set_max_tokens:
                max_output_tokens = None
    route = model_route
    if route is None:
        execution = root_event.execution
        legacy_route = execution.model_route if execution is not None else None
        if legacy_route is not None:
            route = LLMRoute(
                channel_id=legacy_route.channel_id,
                model_id=legacy_route.model_id,
            )
    if route is None:
        raise HubRuntimeError(
            HUB_AGENT_PROTOCOL_INVALID,
            "The agent run does not have a model route.",
        )
    return LLMRequest(
        trace_id=run_id,
        route=route,
        operation=Operation.CHAT,
        stream=False,
        input=LLMInput(messages=assembly.messages),
        parameters=LLMParameters(
            artifact_policy=ArtifactPolicy.DOWNLOAD,
            max_tokens=max_output_tokens,
            provider_options=provider_options,
            temperature=0.7,
            top_p=0.9,
        ),
        tools=assembly.snapshot.capability_catalog.tools,
        tool_choice=ToolChoice(mode=ToolChoiceMode.AUTO),
        metadata={
            "beichen_run_id": run_id,
            "beichen_logical_work_thread_id": (
                assembly.snapshot.logical_work_thread.thread_id
                if assembly.snapshot.logical_work_thread is not None
                else None
            ),
            "beichen_logical_work_thread_generation": (
                assembly.snapshot.logical_work_thread.generation
                if assembly.snapshot.logical_work_thread is not None
                else None
            ),
            "beichen_snapshot_id": assembly.snapshot.snapshot_id,
            "beichen_prompt_bundle_hash": (assembly.snapshot.prompt_bundle_hash),
            "beichen_catalog_generation": (
                assembly.snapshot.capability_catalog.generation
            ),
            "beichen_catalog_hash": (assembly.snapshot.capability_catalog.catalog_hash),
            "beichen_personality_generation": (
                assembly.snapshot.model_binding.personality_generation
                if assembly.snapshot.model_binding is not None
                else None
            ),
            "beichen_model_configuration_revision": (
                assembly.snapshot.model_binding.configuration_revision
                if assembly.snapshot.model_binding is not None
                else None
            ),
        },
    )
