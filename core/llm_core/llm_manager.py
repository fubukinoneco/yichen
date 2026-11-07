from __future__ import annotations

import threading
from typing import Any, Callable

from .artifacts import ArtifactError, ArtifactManager
from .contracts import (
    ChannelConfig,
    ChannelsConfig,
    ErrorInfo,
    LLMRequest,
    MediaSourceType,
    ModelSpec,
    Operation,
    RuntimeConfig,
)
from .local_deploy.adapter import LocalPlaceholderAdapter
from .local_deploy.speech import LocalSpeechAdapter
from .local_deploy.sovits import GPTSoVITSMinimalAdapter
from .local_deploy.sovits_contract import SovitsPaths
from .remote_call.base import (
    ProviderAdapter,
    ProviderError,
    ProviderEvent,
    ProviderResult,
)
from .remote_call.registry import ProviderRegistry


CAPABILITY_BY_MEDIA = {
    "image": "vision_input",
    "audio": "audio_input",
    "video": "video_input",
    "file": "file_input",
}


class LLMManager:
    def __init__(
        self,
        channels_config: ChannelsConfig,
        runtime_config: RuntimeConfig,
        artifacts: ArtifactManager,
        *,
        registry: ProviderRegistry | None = None,
        sovits_paths: SovitsPaths | None = None,
    ) -> None:
        self.runtime_config = runtime_config
        self.artifacts = artifacts
        self.sovits_paths = sovits_paths
        self.registry = registry or ProviderRegistry()
        self.registry.discover()
        self._lock = threading.RLock()
        self._channels = {
            channel.channel_id: channel for channel in channels_config.channels
        }
        self._adapters: dict[str, ProviderAdapter] = {}
        for channel in channels_config.channels:
            if channel.enabled:
                self._adapters[channel.channel_id] = self._create_adapter(channel)

    def validate(self, request: LLMRequest) -> tuple[ChannelConfig, ModelSpec]:
        channel = self._channels.get(request.route.channel_id)
        if channel is None or not channel.enabled:
            raise ProviderError(
                ErrorInfo(
                    code="MANAGER-001",
                    module="MANAGER",
                    message=f"channel is missing or disabled: {request.route.channel_id}",
                )
            )
        model = next(
            (
                item
                for item in channel.models
                if item.model_id == request.route.model_id
            ),
            None,
        )
        if model is None:
            raise ProviderError(
                ErrorInfo(
                    code="MANAGER-002",
                    module="MANAGER",
                    message=f"model not found: {request.route.model_id}",
                )
            )
        if request.operation not in model.operations:
            raise ProviderError(
                ErrorInfo(
                    code="MANAGER-003",
                    module="MANAGER",
                    message=(
                        f"model {model.model_id} does not support "
                        f"{request.operation}"
                    ),
                )
            )
        if request.stream and "streaming" not in model.capabilities:
            raise ProviderError(
                ErrorInfo(
                    code="MSG-002",
                    module="MSG",
                    message=f"model {model.model_id} does not support streaming",
                )
            )
        # Empty capabilities are legacy/unspecified; explicit capability sets stay strict.
        if (
            request.tools
            and model.capabilities
            and "tool_calling" not in model.capabilities
        ):
            raise ProviderError(
                ErrorInfo(
                    code="MSG-002",
                    module="MSG",
                    message=f"model {model.model_id} does not support tool calling",
                )
            )
        if request.stream and request.tools:
            raise ProviderError(
                ErrorInfo(
                    code="MSG-002",
                    module="MSG",
                    message="streaming tool calls are reserved but not implemented",
                )
            )
        if self._requests_code_interpreter(request):
            raise ProviderError(
                ErrorInfo(
                    code="MSG-002",
                    module="MSG",
                    message="code_interpreter is reserved but not implemented",
                )
            )
        if request.operation == Operation.CHAT:
            allow_unadvertised_images = (
                request.metadata.get("beichen_allow_unadvertised_images") is True
            )
            for message in request.input.messages or []:
                for part in message.content:
                    if part.type == "text":
                        continue
                    capability = CAPABILITY_BY_MEDIA[part.type]
                    if (
                        capability not in model.capabilities
                        and not (
                            part.type == "image" and allow_unadvertised_images
                        )
                    ):
                        raise ProviderError(
                            ErrorInfo(
                                code="MSG-002",
                                module="MSG",
                                message=(
                                    f"model {model.model_id} lacks capability "
                                    f"{capability}"
                                ),
                            )
                        )
                    assert part.media is not None
                    try:
                        self.artifacts.choose_source(
                            part.media,
                            set(MediaSourceType),
                        )
                    except ArtifactError as exc:
                        raise ProviderError(
                            ErrorInfo(
                                code="MSG-001",
                                module="MSG",
                                message=str(exc),
                            )
                        ) from exc
        return channel, model

    def execute(
        self,
        request: LLMRequest,
        progress: Callable[[ProviderEvent], None] | None = None,
        resume_state: dict[str, Any] | None = None,
    ) -> ProviderResult:
        self.validate(request)
        return self._adapters[request.route.channel_id].execute(
            request,
            progress,
            resume_state,
        )

    def stream(self, request: LLMRequest):
        self.validate(request)
        return self._adapters[request.route.channel_id].stream(request)

    def reconnect(self, channel_id: str) -> None:
        with self._lock:
            adapter = self._adapters.get(channel_id)
            if adapter is not None:
                adapter.reconnect()

    def close(self) -> None:
        with self._lock:
            for adapter in self._adapters.values():
                adapter.close()

    def channel_limits(self) -> dict[str, int]:
        return {
            channel.channel_id: channel.max_concurrent
            for channel in self._channels.values()
            if channel.enabled
        }

    def health(self, *, check_sovits_runtime: bool = True) -> dict[str, Any]:
        result: dict[str, Any] = {}
        for channel_id, channel in self._channels.items():
            if not channel.enabled:
                result[channel_id] = {
                    "status": "disabled",
                    "provider_id": channel.provider_id,
                }
                continue
            try:
                adapter = self._adapters[channel_id]
                if not check_sovits_runtime and isinstance(adapter, GPTSoVITSMinimalAdapter):
                    result[channel_id] = adapter.health(check_runtime=False)
                else:
                    result[channel_id] = adapter.health()
            except Exception as exc:
                result[channel_id] = {
                    "status": "error",
                    "provider_id": channel.provider_id,
                    "error": str(exc),
                }
        return result

    def _create_adapter(self, channel: ChannelConfig) -> ProviderAdapter:
        adapter_class: type[ProviderAdapter]
        if channel.adapter == "local_placeholder":
            adapter_class = LocalPlaceholderAdapter
        elif channel.adapter == "local_speech":
            adapter_class = LocalSpeechAdapter
        elif channel.adapter == "gpt_sovits_minimal":
            return GPTSoVITSMinimalAdapter(channel, self.runtime_config, self.artifacts, paths=self.sovits_paths)
        else:
            adapter_class = self.registry.get(channel.adapter)
        return adapter_class(channel, self.runtime_config, self.artifacts)

    @staticmethod
    def _requests_code_interpreter(request: LLMRequest) -> bool:
        options = request.parameters.provider_options
        if options.get("code_interpreter"):
            return True
        for tool in options.get("tools", []):
            if isinstance(tool, dict) and tool.get("type") == "code_interpreter":
                return True
        return False
