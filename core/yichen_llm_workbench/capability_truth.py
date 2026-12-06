from __future__ import annotations

from .contracts import (
    LOCAL_LLAMA_ADAPTER,
    ChannelConfig,
    ChannelsConfig,
    ModelSpec,
    Operation,
)


_REMOTE_PROVIDER_OPERATIONS = frozenset(
    {
        Operation.CHAT,
        Operation.EMBEDDING,
        Operation.RERANK,
        Operation.IMAGE_GENERATION,
        Operation.VIDEO_GENERATION,
    }
)

_ADAPTER_OPERATIONS: dict[str, frozenset[Operation]] = {
    "ollama": _REMOTE_PROVIDER_OPERATIONS,
    "openai": _REMOTE_PROVIDER_OPERATIONS | {Operation.SPEECH_TO_TEXT, Operation.TEXT_TO_SPEECH},
    "deepseek": _REMOTE_PROVIDER_OPERATIONS,
    "qwen": _REMOTE_PROVIDER_OPERATIONS,
    "glm": _REMOTE_PROVIDER_OPERATIONS | {Operation.SPEECH_TO_TEXT},
    "volcengine": _REMOTE_PROVIDER_OPERATIONS,
    LOCAL_LLAMA_ADAPTER: frozenset({Operation.CHAT}),
}

_UNIMPLEMENTED_CAPABILITIES = frozenset({"streaming"})


def adapter_supported_operations(adapter: str) -> frozenset[Operation]:
    """Return operations with a concrete provider execution path."""

    return _ADAPTER_OPERATIONS.get(adapter, frozenset())


def effective_model_operations(
    channel: ChannelConfig,
    model: ModelSpec,
) -> set[Operation]:
    return set(model.operations) & set(adapter_supported_operations(channel.adapter))


def effective_model_capabilities(
    channel: ChannelConfig,
    model: ModelSpec,
) -> set[str]:
    del channel
    return set(model.capabilities) - set(_UNIMPLEMENTED_CAPABILITIES)


def project_model_for_runtime(
    channel: ChannelConfig,
    model: ModelSpec,
) -> ModelSpec:
    """Project persisted declarations onto the provider's executable surface."""

    return model.model_copy(
        deep=True,
        update={
            "operations": effective_model_operations(channel, model),
            "capabilities": effective_model_capabilities(channel, model),
        },
    )


def project_channels_for_runtime(channels: ChannelsConfig) -> ChannelsConfig:
    return channels.model_copy(
        deep=True,
        update={
            "channels": [
                channel.model_copy(
                    deep=True,
                    update={
                        "models": [
                            project_model_for_runtime(channel, model)
                            for model in channel.models
                        ]
                    },
                )
                for channel in channels.channels
            ]
        },
    )
