from .config_store import ConfigStore, ConfigStoreError
from .contracts import (
    ArtifactPolicy,
    ChatOutput,
    ChatOutputItem,
    ChatMessage,
    ChannelConfig,
    ChannelsConfig,
    ContentPart,
    DebugConfig,
    ErrorInfo,
    EventType,
    LLMEvent,
    LLMInput,
    LLMParameters,
    LLMRequest,
    LLMRoute,
    MediaAsset,
    MediaSource,
    MediaSourceType,
    ModelSpec,
    Operation,
    ReasoningOutputItem,
    RuntimeConfig,
    TextOutputItem,
    TimingInfo,
    ToolCall,
    ToolCallOutputItem,
    ToolChoice,
    ToolChoiceMode,
    ToolDefinition,
    UsageInfo,
)

# Channel and wire consumers must not load the separate harness runtime.
def __getattr__(name):
    from importlib import import_module

    modules = {
        "ConnectivityResult": ".connectivity_test",
        "ConnectivityTester": ".connectivity_test",
        "MessageProcessorError": ".llm_message_processor",
        "LLMCoreRuntime": ".runtime",
    }
    module = modules.get(name)
    if module is None:
        raise AttributeError(f"module {__name__!r} has no attribute {name!r}")
    value = getattr(import_module(module, __name__), name)
    globals()[name] = value
    return value

LLM_CORE_CHINESE_NAME = "星核熔炉"

__all__ = [
    "ArtifactPolicy",
    "ChatOutput",
    "ChatOutputItem",
    "ChatMessage",
    "ChannelConfig",
    "ChannelsConfig",
    "ConfigStore",
    "ConfigStoreError",
    "ConnectivityResult",
    "ConnectivityTester",
    "ContentPart",
    "DebugConfig",
    "ErrorInfo",
    "EventType",
    "LLMCoreRuntime",
    "LLM_CORE_CHINESE_NAME",
    "LLMEvent",
    "LLMInput",
    "LLMParameters",
    "LLMRequest",
    "LLMRoute",
    "MediaAsset",
    "MediaSource",
    "MediaSourceType",
    "MessageProcessorError",
    "ModelSpec",
    "Operation",
    "ReasoningOutputItem",
    "RuntimeConfig",
    "TextOutputItem",
    "TimingInfo",
    "ToolCall",
    "ToolCallOutputItem",
    "ToolChoice",
    "ToolChoiceMode",
    "ToolDefinition",
    "UsageInfo",
]
