from __future__ import annotations

from core.llm_core import (
    ArtifactPolicy,
    LLMInput,
    LLMParameters,
    LLMRequest,
    LLMRoute,
    Operation,
    ToolChoice,
    ToolChoiceMode,
)

from ..contracts import InboundEvent, PromptAssembly, RunId
from ..errors import HUB_AGENT_PROTOCOL_INVALID, HubRuntimeError


def build_agent_request(
    *,
    root_event: InboundEvent,
    run_id: RunId,
    assembly: PromptAssembly,
    max_output_tokens: int | None = None,
    model_route: LLMRoute | None = None,
) -> LLMRequest:
    if max_output_tokens is not None and max_output_tokens <= 0:
        raise HubRuntimeError(
            HUB_AGENT_PROTOCOL_INVALID,
            "An explicit model output token limit must be positive.",
        )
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
            "beichen_allow_unadvertised_images": True,
        },
    )
