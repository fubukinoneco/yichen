from __future__ import annotations

from contextlib import contextmanager
from dataclasses import dataclass, field
import hashlib
import json
import threading
from types import MappingProxyType
from typing import Any, Callable, Mapping
import weakref
from uuid import uuid4

from core.shared.provider_observation import current_model_request_collector, observe_model_route

from .artifacts import ArtifactError, ArtifactManager
from .bundled_local_channel import is_bundled_reviewer
from .channel_permit import ChannelPermitUnavailable, physical_channel_permit
from .channel_registry import channel_credential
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
from .local_deploy.llama_cpp import LocalLlamaAdapter, LocalLlamaPaths
from .local_deploy.speech import LocalSpeechAdapter
from .local_deploy.sovits import GPTSoVITSMinimalAdapter
from .local_deploy.sovits_contract import SovitsPaths
from .ocr.furnace import ADAPTER_ID as FURNACE_OCR_ADAPTER, FurnaceOcrAdapter, FurnaceOcrOwner
from .remote_call.base import (
    ProviderAdapter,
    ProviderError,
    ProviderEvent,
    ProviderResult,
    is_private_model_invocation,
)
from .remote_call.registry import ProviderRegistry


CAPABILITY_BY_MEDIA = {
    "image": "vision_input",
    "audio": "audio_input",
    "video": "video_input",
    "file": "file_input",
}


RouteKey = tuple[str, str, Operation]


@dataclass(eq=False, slots=True, weakref_slot=True)
class _ChannelVersion:
    channel: ChannelConfig = field(repr=False)
    adapter: ProviderAdapter = field(repr=False)
    authority_generation: int
    recovery_generations: tuple[int, int] | None = field(repr=False)
    version_id: str = field(default_factory=lambda: uuid4().hex)
    close: Callable[[], None] = field(init=False, repr=False)

    def __post_init__(self) -> None:
        # A retired adapter stays alive through every snapshot and physical call
        # that holds this version, independent of current catalog publication.
        self.close = weakref.finalize(self, self.adapter.close)


@dataclass(frozen=True, slots=True, eq=False)
class RouteSnapshot:
    revision: int
    _owner: object = field(repr=False)
    _routes: Mapping[RouteKey, _ChannelVersion] = field(repr=False)

    def restricting(self, keys: set[RouteKey]) -> RouteSnapshot:
        return RouteSnapshot(self.revision, self._owner,
                             MappingProxyType({key: self._routes[key] for key in keys if key in self._routes}))

    def interaction_binding(self, scope: dict[str, Any]) -> str | None:
        """Equality evidence for a human wait, never a reusable execution handle."""
        routes = []
        for (channel_id, model_id, op), version in sorted(self._routes.items()):
            if version.recovery_generations is None:
                return None
            channel = version.channel
            model = next(item for item in channel.models if item.model_id == model_id)
            routes.append((
                channel_id, model_id, op.value, version.authority_generation, version.recovery_generations,
                channel.model_dump(mode="json", exclude={"api_key", "credential_ref", "models"}),
                model.provider_model, sorted(model.operations), sorted(model.capabilities), model.default_parameters,
            ))
        if not routes:
            return None
        payload = json.dumps(["interaction-v1", scope, routes], sort_keys=True, separators=(",", ":"))
        return hashlib.sha256(payload.encode("utf-8")).hexdigest()


def channel_revoked_error() -> ErrorInfo:
    return ErrorInfo(code="MANAGER-004", module="MANAGER",
                     message="The admitted channel authorization was withdrawn.")


class LLMManager:
    def __init__(
        self,
        channels_config: ChannelsConfig,
        runtime_config: RuntimeConfig,
        artifacts: ArtifactManager,
        *,
        registry: ProviderRegistry | None = None,
        sovits_paths: SovitsPaths | None = None,
        local_llama_paths: LocalLlamaPaths | None = None,
        ocr_owner: FurnaceOcrOwner | None = None,
        shared_channel_store=None,
    ) -> None:
        self.runtime_config = runtime_config
        self.artifacts = artifacts
        self.sovits_paths = sovits_paths
        self.local_llama_paths = local_llama_paths
        self.ocr_owner = ocr_owner
        self._shared_channel_store = shared_channel_store
        self.registry = registry or ProviderRegistry()
        self.registry.discover()
        self._lock = threading.RLock()
        self._channels = {
            channel.channel_id: channel for channel in channels_config.channels
        }
        self._adapters: dict[str, ProviderAdapter] = {}
        self._versions: dict[str, _ChannelVersion] = {}
        self._owned_versions: weakref.WeakSet[_ChannelVersion] = weakref.WeakSet()
        self._snapshot_owner = object()
        self._authority_generations: dict[str, int] = {}
        self._revision = channels_config.catalog_revision
        if self._shared_channel_store is not None:
            self.publish(channels_config)
        else:
            for channel in channels_config.channels:
                if channel.enabled:
                    self._adapters[channel.channel_id] = self._create_adapter(channel)

    def publish(self, config: ChannelsConfig) -> None:
        """Replace the current catalog without replacing the executor or old definitions."""
        with self._lock:
            channels = {channel.channel_id: channel for channel in config.channels}
            if self.ocr_owner is not None:
                channels.update((channel.channel_id, channel) for channel in self.ocr_owner.channels)
            versions = {}
            for channel in channels.values():
                if not channel.enabled:
                    continue
                frozen = channel.model_copy(deep=True)
                if frozen.credential_ref:
                    frozen = frozen.model_copy(update={"api_key": channel_credential(frozen), "credential_ref": ""})
                nonce = config.channel_authority_generations.get(channel.channel_id, 0)
                # Legacy environment values can change without the registry advancing a generation.
                generations = None
                if not channel.credential_ref and (
                    channel.auth_kind == "none" or channel.channel_id in config.credential_generations
                ):
                    generations = (config.channel_generations.get(channel.channel_id, 0),
                                   config.credential_generations.get(channel.channel_id, 0))
                version = self._versions.get(channel.channel_id)
                if (version is None or version.channel != frozen or version.authority_generation != nonce
                        or version.recovery_generations != generations):
                    version = _ChannelVersion(frozen, self._create_adapter(frozen), nonce, generations)
                    self._owned_versions.add(version)
                versions[channel.channel_id] = version
            # Keep references to the old versions until after releasing the lock.
            retired = self._versions
            self._channels = channels
            self._versions = versions
            self._adapters = {key: version.adapter for key, version in versions.items()}
            self._authority_generations = dict(config.channel_authority_generations)
            self._revision = config.catalog_revision
        del retired

    def capture_routes(self, routes: tuple[RouteKey, ...] | None = None, *, approval: bool = False) -> RouteSnapshot:
        with self._lock:
            revision = self._revision
            versions = tuple(self._versions.values())
        available = {
            (channel.channel_id, model.model_id, operation): version
            for version in versions
            for channel in (version.channel,)
            if channel.auth_kind == "none" or channel.api_key
            for model in channel.models
            if (approval or not self._managed_reviewer_channel(channel))
            for operation in model.operations
            if (not approval or operation == Operation.CHAT) and version.adapter.supports(operation)
            and (operation != Operation.OCR or routes is not None)
        }
        if routes is not None:
            try:
                available = {key: available[key] for key in routes}
            except KeyError:
                raise ProviderError(ErrorInfo(code="MANAGER-003", module="MANAGER",
                    message="The requested channel, model or operation is not available.")) from None
        return RouteSnapshot(revision, self._snapshot_owner, MappingProxyType(available))

    def bound_channel(self, snapshot: RouteSnapshot, request: LLMRequest) -> _ChannelVersion:
        version = snapshot._routes.get((request.route.channel_id, request.route.model_id, request.operation))
        if snapshot._owner is not self._snapshot_owner or version is None:
            raise ProviderError(ErrorInfo(code="MANAGER-003", module="MANAGER",
                message="The route was not admitted for this execution."))
        self.validate(request, version=version)
        return version

    def live_channel(self, version: _ChannelVersion) -> ChannelConfig | None:
        channel_id = version.channel.channel_id
        with self._lock:
            current = self._channels.get(channel_id)
            if (current is None or (current.activation_explicit and not current.enabled)
                    or self._authority_generations.get(channel_id, 0) != version.authority_generation):
                return None
            return current

    def catalog_adapter(self, channel_id: str) -> ProviderAdapter | None:
        with self._lock:
            return self._adapters.get(channel_id)

    def require_registered_authority(self, version: _ChannelVersion) -> None:
        if version.channel.adapter == FURNACE_OCR_ADAPTER:
            if self.ocr_owner is None or self.live_channel(version) is None:
                raise ProviderError(channel_revoked_error())
            return
        store = self._shared_channel_store
        if store is None:
            return
        try:
            stored = store.load_registered_channels()
            channel_id = version.channel.channel_id
            row = next((item for item in stored.channels if item.channel_id == channel_id), None)
        except (OSError, ValueError, RuntimeError):
            raise ProviderError(channel_revoked_error()) from None
        if (row is None or row.activation_explicit and not row.enabled
                or stored.channel_authority_generations.get(channel_id, 0) != version.authority_generation):
            raise ProviderError(channel_revoked_error())

    def _managed_reviewer_channel(self, channel: ChannelConfig) -> bool:
        # The shared application owner lends this channel only to Workbench
        # approvals. An isolated adapter/repair runtime is not a product route.
        return self._shared_channel_store is not None and any(
            is_bundled_reviewer(adapter=channel.adapter, channel_id=channel.channel_id,
                               provider_id=channel.provider_id, model_id=model.model_id)
            for model in channel.models
        )

    def validate(self, request: LLMRequest, *, version: _ChannelVersion | None = None) -> tuple[ChannelConfig, ModelSpec]:
        channel = self._channels.get(request.route.channel_id) if version is None else version.channel
        if channel is None or not channel.enabled or (version is None and self._managed_reviewer_channel(channel)):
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
        if request.operation == Operation.OCR and (
            version is None or channel.adapter != FURNACE_OCR_ADAPTER
        ):
            raise ProviderError(channel_revoked_error())
        if model is None:
            raise ProviderError(
                ErrorInfo(
                    code="MANAGER-002",
                    module="MANAGER",
                    message=f"model not found: {request.route.model_id}",
                )
            )
        adapter = self._adapters.get(request.route.channel_id) if version is None else version.adapter
        if request.operation not in model.operations or (version is not None and not adapter.supports(request.operation)):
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
        if request.stream and request.tools and (version is None or not getattr(adapter, "streams_tools", False)):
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
        *,
        cancelled=None,
        version: _ChannelVersion | None = None,
        before_call: Callable[[], None] | None = None,
    ) -> ProviderResult:
        channel, _ = self.validate(request, version=version)
        adapter = self._adapters[request.route.channel_id] if version is None else version.adapter
        with self._channel_lease(channel, cancelled, version=version):
            with self._model_observation(request, channel):
                if before_call is not None:
                    before_call()
                return adapter.execute(request, progress, resume_state)

    def stream(self, request: LLMRequest, *, cancelled=None, version: _ChannelVersion | None = None,
               before_call: Callable[[], None] | None = None):
        channel, _ = self.validate(request, version=version)
        adapter = self._adapters[request.route.channel_id] if version is None else version.adapter

        def events():
            with self._channel_lease(channel, cancelled, version=version):
                with self._model_observation(request, channel):
                    if before_call is not None:
                        before_call()
                    yield from adapter.stream(request)

        return events()

    @staticmethod
    def _model_observation(request, channel):
        http_adapter = channel.adapter in {"openai", "deepseek", "glm", "qwen", "ollama", "volcengine", "llama_cpp"}
        observed = http_adapter and (request.operation == Operation.CHAT or is_private_model_invocation() and not (
            channel.adapter == "volcengine" and request.operation in {Operation.TEXT_TO_SPEECH, Operation.SPEECH_TO_TEXT}))
        return observe_model_route(current_model_request_collector(), channel.provider_id,
            channel.channel_id, request.route.model_id, covered=observed)

    @contextmanager
    def _channel_lease(self, channel, cancelled, *, version: _ChannelVersion | None = None):
        store = self._shared_channel_store
        if store is None:
            yield
            return
        current = channel if version is None else self.live_channel(version)
        if current is None:
            raise ProviderError(channel_revoked_error())
        try:
            with physical_channel_permit(
                store.channel_permit_root, channel.channel_id, current.max_concurrent,
                timeout_seconds=min(30.0, self.runtime_config.retry.timeout_seconds), cancelled=cancelled,
            ):
                if version is not None and self.live_channel(version) is None:
                    raise ProviderError(channel_revoked_error())
                yield
        except ChannelPermitUnavailable:
            raise ProviderError(ErrorInfo(code="QUEUE-004", module="QUEUE",
                message="The shared channel did not become available before its wait limit.")) from None

    def reconnect(self, channel_id: str) -> None:
        with self._lock:
            adapter = self._adapters.get(channel_id)
            if adapter is not None:
                adapter.reconnect()

    def close(self) -> None:
        with self._lock:
            versions = tuple(self._owned_versions)
            adapters = tuple(self._adapters.values()) if not versions else ()
        for version in versions:
            version.close()
        for adapter in adapters:
            adapter.close()

    def channel_limits(self, *, include_reviewer: bool = False) -> dict[str, int]:
        return {
            channel.channel_id: channel.max_concurrent
            for channel in self._channels.values()
            if (channel.enabled or self._shared_channel_store is not None and not channel.activation_explicit)
            and (include_reviewer or not self._managed_reviewer_channel(channel))
        }

    def health(self, *, check_sovits_runtime: bool = True) -> dict[str, Any]:
        result: dict[str, Any] = {}
        for channel_id, channel in self._channels.items():
            if self._managed_reviewer_channel(channel):
                result[channel_id] = {"status": "approval_review_only", "provider_id": channel.provider_id}
                continue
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
        if channel.adapter == FURNACE_OCR_ADAPTER:
            assert self.ocr_owner is not None
            return FurnaceOcrAdapter(channel, self.runtime_config, self.artifacts, self.ocr_owner)
        if channel.adapter in {"local_placeholder", "local_speech"}:
            speech_adapter = LocalPlaceholderAdapter if channel.adapter == "local_placeholder" else LocalSpeechAdapter
            return speech_adapter(
                channel, self.runtime_config, self.artifacts,
                model_asset_root=(None if self.sovits_paths is None else self.sovits_paths.model_asset_root),
            )
        elif channel.adapter == "gpt_sovits_minimal":
            return GPTSoVITSMinimalAdapter(channel, self.runtime_config, self.artifacts, paths=self.sovits_paths)
        elif channel.adapter == "llama_cpp":
            return LocalLlamaAdapter(channel, self.runtime_config, self.artifacts, paths=self.local_llama_paths)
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
