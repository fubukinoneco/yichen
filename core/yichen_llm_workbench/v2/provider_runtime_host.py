from __future__ import annotations

import threading
import weakref
from pathlib import Path
from typing import Any

from ..assets import WorkbenchAssetManager
from ..contracts import (
    LOCAL_LLAMA_ADAPTER,
    ChannelConfig,
    ChannelsConfig,
    ModelSpec,
    RuntimeConfig,
)
from ..local_deploy.provider import LocalLlamaProviderClient
from ..local_deploy.supervisor import LocalLlamaSupervisor
from ..providers import ProviderClient
from ..runtime import WorkbenchRuntime, _v2_owned_runtime_is_unclaimed
from .children import child_assignment_messages_definition_sha256
from .managed_provider_wire import (
    managed_provider_wire_definition_sha256,
)
from .provider_media import (
    ManagedProviderInputMaterializer,
    ProviderInputResolver,
)
from .provider_runtime import ProviderRuntimeRouteRegistration


_HOST_PHASE_PREPARED = "prepared"
_HOST_PHASE_RUNNING = "running"
_HOST_PHASE_STOPPED = "stopped"
_HOST_PHASE_RETIRED = "retired"
_HOST_PHASE_FAILED = "failed"


class ProviderRuntimeHostError(RuntimeError):
    pass


class _ProviderRuntimeHostCleanStartAbort(ProviderRuntimeHostError):
    """Constructor-only start failure whose physical state was withdrawn."""


class _ProviderRuntimeHostPoisonedStartAbort(ProviderRuntimeHostError):
    """Constructor-only start failure with uncertain retained physical state."""


class ProviderRuntimeHost:
    """Single owner for provider execution, assets, and local llama.cpp."""

    __slots__ = (
        "_asset_manager",
        "_channels_config",
        "_data_root",
        "_local_supervisor",
        "_managed_input_materializer",
        "_model_asset_root",
        "_owner",
        "_phase",
        "_provider_factory",
        "_resource_root",
        "_route_availability_checker",
        "_route_definition_material_provider",
        "_route_registrations",
        "_runtime",
        "_runtime_config",
        "_sealed",
        "__weakref__",
    )

    def __init__(
        self,
        *,
        data_root: str | Path,
        resource_root: str | Path | None,
        model_asset_root: str | Path | None,
        runtime_config: RuntimeConfig,
        channels_config: ChannelsConfig,
        shared_channel_catalog=None,
        _ticket: object | None = None,
    ) -> None:
        object.__setattr__(self, "_sealed", False)
        if not _consume_provider_runtime_host_ticket(_ticket):
            raise ProviderRuntimeHostError("provider runtime host issuer is invalid")
        data_path = Path(data_root).resolve()
        resource_path = (
            Path(resource_root).resolve() if resource_root is not None else None
        )
        model_path = (
            Path(model_asset_root).resolve()
            if model_asset_root is not None
            else None
        )
        copied_runtime = runtime_config.model_copy(deep=True)
        copied_channels = channels_config.model_copy(deep=True)
        furnace = getattr(shared_channel_catalog, "furnace", None)
        has_local_channel = furnace is None and any(
            channel.adapter == LOCAL_LLAMA_ADAPTER
            for channel in copied_channels.channels
        )
        if has_local_channel and resource_path is None:
            raise ProviderRuntimeHostError(
                "local llama.cpp routes require a managed resource root"
            )
        if model_path is not None and resource_path is None:
            raise ProviderRuntimeHostError(
                "model asset root requires a managed resource root"
            )
        asset_manager = WorkbenchAssetManager(data_path / "assets")
        local_supervisor = (
            LocalLlamaSupervisor(
                resource_path,
                model_asset_root=model_path,
            )
            if has_local_channel and resource_path is not None
            else None
        )
        provider_factory = self._create_provider
        route_availability_checker = self._route_unavailable_reason
        route_definition_material_provider = self._route_definition_material
        runtime = WorkbenchRuntime(
            copied_runtime.model_copy(deep=True),
            copied_channels.model_copy(deep=True),
            provider_factory=provider_factory,
            route_availability_checker=route_availability_checker,
            route_definition_material_provider=route_definition_material_provider,
            shared_channel_catalog=shared_channel_catalog,
            furnace=furnace, furnace_assets=asset_manager if furnace is not None else None,
        )
        self._data_root = data_path
        self._resource_root = resource_path
        self._model_asset_root = model_path
        self._runtime_config = copied_runtime
        self._channels_config = copied_channels
        self._asset_manager = asset_manager
        self._local_supervisor = local_supervisor
        self._managed_input_materializer = ManagedProviderInputMaterializer(
            asset_manager, cleanup_stale=False,
        )
        self._provider_factory = provider_factory
        self._route_availability_checker = route_availability_checker
        self._route_definition_material_provider = (
            route_definition_material_provider
        )
        self._runtime = runtime
        self._route_registrations: (
            tuple[ProviderRuntimeRouteRegistration, ...] | None
        ) = None
        self._owner: object | None = None
        self._phase = _HOST_PHASE_PREPARED
        object.__setattr__(self, "_sealed", True)

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise ProviderRuntimeHostError("provider runtime host is immutable")
        object.__setattr__(self, name, value)

    def __copy__(self):
        raise TypeError("provider runtime host cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("provider runtime host cannot be copied")

    def __reduce__(self):
        raise TypeError("provider runtime host cannot be serialized")

    def route_definition_fingerprint(
        self,
        channel: ChannelConfig,
        model: ModelSpec,
    ) -> str:
        if self._owner is not None or self._phase != _HOST_PHASE_PREPARED:
            raise ProviderRuntimeHostError(
                "provider route definitions are frozen after kernel ownership"
            )
        return self._runtime.route_definition_fingerprint(channel, model)

    def bind_routes(
        self,
        registrations: tuple[ProviderRuntimeRouteRegistration, ...],
    ) -> None:
        if self._owner is not None or self._phase != _HOST_PHASE_PREPARED:
            raise ProviderRuntimeHostError(
                "provider routes cannot change after kernel ownership"
            )
        if self._route_registrations is not None:
            if self._route_registrations != registrations:
                raise ProviderRuntimeHostError(
                    "provider runtime host routes are already sealed"
                )
            return
        if (
            not registrations
            or any(
                type(item) is not ProviderRuntimeRouteRegistration
                for item in registrations
            )
        ):
            raise ProviderRuntimeHostError("provider runtime host routes are invalid")
        channels = {
            channel.channel_id: channel for channel in self._channels_config.channels
        }
        for registration in registrations:
            binding = registration.private_route_binding
            channel = channels.get(binding.channel_id)
            if channel is None:
                raise ProviderRuntimeHostError(
                    "provider route does not resolve to a managed channel"
                )
            models = tuple(
                model for model in channel.models if model.model_id == binding.model_id
            )
            if len(models) != 1:
                raise ProviderRuntimeHostError(
                    "provider route does not resolve to one managed model"
                )
            model = models[0]
            if (
                channel.provider_id != binding.provider_id
                or channel.adapter != binding.adapter_id
                or self._runtime.route_definition_fingerprint(channel, model)
                != binding.definition_fingerprint
            ):
                raise ProviderRuntimeHostError(
                    "provider route conflicts with the managed runtime definition"
                )
        object.__setattr__(self, "_route_registrations", registrations)

    def bind_managed_input_resolver(self, resolver: ProviderInputResolver) -> None:
        """Bind the host-specific trusted input resolver before kernel ownership."""

        if self._owner is not None or self._phase != _HOST_PHASE_PREPARED:
            raise ProviderRuntimeHostError(
                "provider input resolver is frozen after kernel ownership"
            )
        try:
            self._managed_input_materializer.bind_resolver(resolver)
        except ValueError as error:
            raise ProviderRuntimeHostError(
                "provider input resolver could not be bound"
            ) from error

    def release_managed_inputs(self, execution_id: str) -> None:
        """Release Task-owned provider copies only after terminal ACK succeeds."""

        if self._phase not in {_HOST_PHASE_RUNNING, _HOST_PHASE_STOPPED}:
            raise ProviderRuntimeHostError(
                "provider managed inputs cannot be released in this host phase"
            )
        try:
            self._managed_input_materializer.release_execution(execution_id)
        except ValueError as error:
            raise ProviderRuntimeHostError(
                "provider managed input release failed"
            ) from error

    def _create_provider(
        self,
        channel: ChannelConfig,
        runtime: RuntimeConfig,
    ) -> ProviderClient | LocalLlamaProviderClient:
        if self._runtime._furnace is not None:
            raise ProviderRuntimeHostError("production model execution belongs to Furnace")
        if channel.adapter == LOCAL_LLAMA_ADAPTER:
            supervisor = self._local_supervisor
            if supervisor is None:
                raise ProviderRuntimeHostError(
                    "local provider route lacks its shared supervisor"
                )
            return LocalLlamaProviderClient(channel, runtime, supervisor)
        return ProviderClient(
            channel,
            runtime,
            asset_manager=self._asset_manager,
        )

    def _route_unavailable_reason(
        self,
        channel: ChannelConfig,
        model: ModelSpec,
    ) -> str | None:
        if self._runtime._furnace is not None:
            return None
        if channel.adapter != LOCAL_LLAMA_ADAPTER:
            return None
        supervisor = self._local_supervisor
        if supervisor is None:
            return "llm.local.runtime_missing"
        return supervisor.route_unavailable_reason(model.model_id)

    def _route_definition_material(
        self,
        channel: ChannelConfig,
        model: ModelSpec,
    ) -> dict[str, Any]:
        material: dict[str, Any] = {
            "managed_provider_wire_sha256": managed_provider_wire_definition_sha256(),
            "child_assignment_messages_sha256": (
                child_assignment_messages_definition_sha256()
            ),
        }
        if self._runtime._furnace is not None:
            material["furnace_definition_grant"] = channel.definition_grant
            material["furnace_protocol"] = channel.protocol
            return material
        if channel.adapter != LOCAL_LLAMA_ADAPTER:
            return material
        supervisor = self._local_supervisor
        if supervisor is None:
            material["asset_manifest_error"] = "llm.local.runtime_missing"
        else:
            material["local_model"] = supervisor.route_definition_material(model.model_id)
        return material

    def _start_for_kernel(
        self,
        kernel: object,
        registrations: tuple[ProviderRuntimeRouteRegistration, ...],
    ) -> None:
        if self._owner is not None or self._phase != _HOST_PHASE_PREPARED:
            raise ProviderRuntimeHostError("provider runtime host is already owned")
        self.bind_routes(registrations)
        object.__setattr__(self, "_owner", kernel)
        supervisor = self._local_supervisor
        try:
            # Catalog preflight also prepares a host, but only the kernel start
            # owns this root and can retire input copies from a previous worker.
            self._managed_input_materializer._cleanup_stale_execution_roots()
            if supervisor is not None:
                supervisor.start()
            self._runtime.start()
        except Exception as start_error:
            cleanup_errors: list[Exception] = []
            try:
                self._runtime.stop()
            except Exception as error:
                cleanup_errors.append(error)
            if supervisor is not None:
                try:
                    self._close_local_supervisor()
                except Exception as error:
                    cleanup_errors.append(error)

            if self._constructor_start_cleanup_is_exact():
                object.__setattr__(self, "_phase", _HOST_PHASE_STOPPED)
                try:
                    self._revoke_unpublished_kernel_start(kernel)
                except Exception as error:
                    cleanup_errors.append(error)
                else:
                    raise _ProviderRuntimeHostCleanStartAbort(
                        "provider runtime host start failed after clean compensation"
                    ) from start_error

            object.__setattr__(self, "_phase", _HOST_PHASE_FAILED)
            abort = _ProviderRuntimeHostPoisonedStartAbort(
                "provider runtime host start failed and compensation is uncertain"
            )
            for error in cleanup_errors:
                abort.add_note(
                    f"cleanup error: {type(error).__name__}: {error}"
                )
            raise abort from start_error
        object.__setattr__(self, "_phase", _HOST_PHASE_RUNNING)

    def _constructor_start_cleanup_is_exact(self) -> bool:
        """Prove the unpublished runtime has no live or claimed execution state."""

        runtime = self._runtime
        try:
            with runtime._lock:
                runtime_is_stopped = bool(
                    runtime._running is False
                    and runtime._stopping is False
                    and runtime._executor is None
                    and runtime._active_workers == 0
                    and not runtime._jobs
                    and not runtime._pending_by_channel
                    and not runtime._ready_channels
                    and not runtime._ready_channel_ids
                    and not runtime._running_by_channel
                )
            if (
                not runtime_is_stopped
                or not _v2_owned_runtime_is_unclaimed(runtime)
            ):
                return False
            supervisor = self._local_supervisor
            if supervisor is None:
                return True
            with supervisor._state_lock:
                return bool(
                    supervisor._accepting is False
                    and supervisor._session is None
                    and supervisor._active_model_id is None
                    and supervisor._active_invocation_key is None
                )
        except Exception:
            return False

    def _matches_prepared_plan(
        self,
        *,
        data_root: str | Path,
        resource_root: str | Path | None,
        model_asset_root: str | Path | None,
        runtime_config: RuntimeConfig,
        channels_config: ChannelsConfig,
    ) -> bool:
        expected_resource_root = (
            Path(resource_root).resolve() if resource_root is not None else None
        )
        expected_model_root = (
            Path(model_asset_root).resolve()
            if model_asset_root is not None
            else None
        )
        return bool(
            _provider_runtime_host_is_issued(self)
            and self._owner is None
            and self._phase == _HOST_PHASE_PREPARED
            and self._data_root == Path(data_root).resolve()
            and self._resource_root == expected_resource_root
            and self._model_asset_root == expected_model_root
            and self._runtime_config == runtime_config
            and self._channels_config == channels_config
        )

    def _stop_for_kernel(self, kernel: object) -> None:
        if self._owner is not kernel:
            raise ProviderRuntimeHostError(
                "provider runtime host stop requires its owning kernel"
            )
        if self._phase == _HOST_PHASE_STOPPED:
            return
        supervisor = self._local_supervisor
        runtime_error: Exception | None = None
        try:
            if self._runtime.health().get("running") is True:
                if supervisor is None:
                    self._runtime.stop()
                else:
                    self._runtime.stop(interrupt=self._close_local_supervisor)
        except Exception as error:
            runtime_error = error
        finally:
            try:
                if supervisor is not None:
                    self._close_local_supervisor()
            except Exception as error:
                if runtime_error is None:
                    runtime_error = error
        object.__setattr__(
            self,
            "_phase",
            _HOST_PHASE_FAILED if runtime_error is not None else _HOST_PHASE_STOPPED,
        )
        if runtime_error is not None:
            raise ProviderRuntimeHostError(
                "provider runtime host shutdown was incomplete"
            ) from runtime_error

    def _publish_for_kernel(self, kernel, channels, registrations) -> None:
        if (self._owner is not kernel or self._phase != _HOST_PHASE_RUNNING
                or not _provider_runtime_host_is_issued(self)):
            raise ProviderRuntimeHostError("provider publication requires its running owner")
        if self._runtime._furnace is None and any(channel.adapter == LOCAL_LLAMA_ADAPTER for channel in channels.channels):
            if self._local_supervisor is None:
                if self._resource_root is None:
                    raise ProviderRuntimeHostError("local provider requires a resource root")
                supervisor = LocalLlamaSupervisor(
                    self._resource_root, model_asset_root=self._model_asset_root,
                )
                supervisor.start()
                object.__setattr__(self, "_local_supervisor", supervisor)
        kernel._current_provider_executor._invoke("publish_channels", channels)
        object.__setattr__(self, "_channels_config", channels.model_copy(deep=True))
        object.__setattr__(self, "_route_registrations", registrations)

    def _close_local_supervisor(self) -> dict[str, Any] | None:
        supervisor = self._local_supervisor
        if supervisor is None:
            return None
        result = supervisor.close()
        if result.get("stopped") is not True or result.get("cleanup_complete") is False:
            raise ProviderRuntimeHostError("local native process cleanup is incomplete")
        return result

    def native_process_diagnostics(self) -> dict[str, Any]:
        """Safe retained local-process facts, including after host shutdown."""

        supervisor = self._local_supervisor
        return {
            "host_phase": self._phase,
            "local": supervisor.native_process_diagnostics() if supervisor is not None else None,
        }

    def scheduling_diagnostics(self) -> dict[str, Any]:
        """Project existing queue state without exposing route or job identities."""
        return self._runtime.scheduling_diagnostics()

    def _is_exact_for(
        self,
        kernel: object,
        *,
        data_root: str | Path,
        resource_root: str | Path | None,
        model_asset_root: str | Path | None,
        runtime_config: RuntimeConfig,
        channels_config: ChannelsConfig,
    ) -> bool:
        expected_resource_root = (
            Path(resource_root).resolve() if resource_root is not None else None
        )
        expected_model_root = (
            Path(model_asset_root).resolve()
            if model_asset_root is not None
            else None
        )
        supervisor = self._local_supervisor
        runtime_material_is_exact = bool(
            self._runtime._route_availability_checker
            is self._route_availability_checker
            and self._runtime._route_definition_material_provider
            is self._route_definition_material_provider
        )
        return bool(
            _provider_runtime_host_is_issued(self)
            and self._owner is kernel
            and self._phase in {_HOST_PHASE_RUNNING, _HOST_PHASE_STOPPED}
            and self._data_root == Path(data_root).resolve()
            and self._resource_root == expected_resource_root
            and self._model_asset_root == expected_model_root
            and self._runtime_config == runtime_config
            and self._channels_config == channels_config
            and self._route_registrations is not None
            and type(self._asset_manager) is WorkbenchAssetManager
            and self._asset_manager.root == self._data_root / "assets"
            and type(self._managed_input_materializer)
            is ManagedProviderInputMaterializer
            and self._managed_input_materializer._asset_manager
            is self._asset_manager
            and (
                supervisor is None
                or (
                    type(supervisor) is LocalLlamaSupervisor
                    and supervisor.resource_root == expected_resource_root
                    and supervisor.model_asset_root == expected_model_root
                )
            )
            and runtime_material_is_exact
        )

    def _preflight_terminal_retirement(
        self,
        kernel: object,
        retirement_capability: object,
    ) -> None:
        validate = getattr(
            kernel,
            "_validate_terminal_retirement_capability",
            None,
        )
        if not callable(validate):
            raise ProviderRuntimeHostError(
                "provider runtime host retirement lacks kernel authority"
            )
        validate(retirement_capability, component="provider_host")
        if (
            not _provider_runtime_host_is_issued(self)
            or self._owner is not kernel
            or self._phase != _HOST_PHASE_STOPPED
            or self._runtime.health().get("running") is not False
            or self._route_registrations is None
        ):
            raise ProviderRuntimeHostError(
                "provider runtime host is not terminal-retirement eligible"
            )

    def _retire_terminal_kernel(
        self,
        kernel: object,
        retirement_capability: object,
    ) -> None:
        """Permanently withdraw a stopped host after shared runtime retirement."""

        self._preflight_terminal_retirement(kernel, retirement_capability)
        if not _v2_owned_runtime_is_unclaimed(self._runtime):
            raise ProviderRuntimeHostError(
                "provider runtime host still owns a shared runtime claim"
            )
        _retire_provider_runtime_host(self, kernel)
        object.__setattr__(self, "_owner", None)
        object.__setattr__(self, "_route_registrations", ())
        object.__setattr__(self, "_phase", _HOST_PHASE_RETIRED)

    def _dispose_prepared(self) -> None:
        """Withdraw an unstarted host that never acquired kernel ownership."""

        if (
            not _provider_runtime_host_is_issued(self)
            or self._owner is not None
            or self._phase != _HOST_PHASE_PREPARED
            or self._runtime.health().get("running") is not False
            or not _v2_owned_runtime_is_unclaimed(self._runtime)
        ):
            raise ProviderRuntimeHostError(
                "prepared provider runtime host disposal is invalid"
            )
        _dispose_prepared_provider_runtime_host(self)
        object.__setattr__(self, "_route_registrations", ())
        object.__setattr__(self, "_phase", _HOST_PHASE_RETIRED)

    def _revoke_unpublished_kernel_start(self, kernel: object) -> None:
        """Forget a constructor-only owner after its runtime stopped cleanly."""

        if (
            not _provider_runtime_host_is_issued(self)
            or self._owner is not kernel
            or self._phase != _HOST_PHASE_STOPPED
            or self._runtime.health().get("running") is not False
            or not _v2_owned_runtime_is_unclaimed(self._runtime)
        ):
            raise ProviderRuntimeHostError(
                "unpublished provider runtime host revocation is invalid"
            )
        _revoke_unpublished_provider_runtime_host(self, kernel)
        object.__setattr__(self, "_owner", None)
        object.__setattr__(self, "_route_registrations", ())
        object.__setattr__(self, "_phase", _HOST_PHASE_RETIRED)


def _build_provider_runtime_host_issuer():
    lock = threading.RLock()
    pending: set[int] = set()
    issued: weakref.WeakSet[ProviderRuntimeHost] = weakref.WeakSet()

    def consume(ticket: object | None) -> bool:
        if ticket is None:
            return False
        with lock:
            key = id(ticket)
            if key not in pending:
                return False
            pending.remove(key)
            return True

    def issue(
        *,
        data_root: str | Path,
        resource_root: str | Path | None,
        model_asset_root: str | Path | None,
        runtime_config: RuntimeConfig,
        channels_config: ChannelsConfig,
        shared_channel_catalog=None,
    ) -> ProviderRuntimeHost:
        ticket = object()
        with lock:
            pending.add(id(ticket))
        try:
            host = ProviderRuntimeHost(
                data_root=data_root,
                resource_root=resource_root,
                model_asset_root=model_asset_root,
                runtime_config=runtime_config,
                channels_config=channels_config,
                shared_channel_catalog=shared_channel_catalog,
                _ticket=ticket,
            )
        finally:
            with lock:
                pending.discard(id(ticket))
        with lock:
            issued.add(host)
        return host

    def is_issued(host: object) -> bool:
        with lock:
            return type(host) is ProviderRuntimeHost and host in issued

    def retire(host: object, kernel: object) -> None:
        with lock:
            if (
                type(host) is not ProviderRuntimeHost
                or host not in issued
                or host._owner is not kernel
                or host._phase != _HOST_PHASE_STOPPED
            ):
                raise ProviderRuntimeHostError(
                    "provider runtime host terminal issuer is invalid"
                )
            issued.discard(host)

    def dispose_prepared(host: object) -> None:
        with lock:
            if (
                type(host) is not ProviderRuntimeHost
                or host not in issued
                or host._owner is not None
                or host._phase != _HOST_PHASE_PREPARED
            ):
                raise ProviderRuntimeHostError(
                    "prepared provider runtime host issuer is invalid"
                )
            issued.discard(host)

    def revoke_unpublished(host: object, kernel: object) -> None:
        with lock:
            if (
                type(host) is not ProviderRuntimeHost
                or host not in issued
                or host._owner is not kernel
                or host._phase != _HOST_PHASE_STOPPED
            ):
                raise ProviderRuntimeHostError(
                    "unpublished provider runtime host issuer is invalid"
                )
            issued.discard(host)

    return (
        issue,
        consume,
        is_issued,
        retire,
        dispose_prepared,
        revoke_unpublished,
    )


(
    _prepare_provider_runtime_host,
    _consume_provider_runtime_host_ticket,
    _provider_runtime_host_is_issued,
    _retire_provider_runtime_host,
    _dispose_prepared_provider_runtime_host,
    _revoke_unpublished_provider_runtime_host,
) = _build_provider_runtime_host_issuer()


__all__ = [
    "ProviderRuntimeHost",
    "ProviderRuntimeHostError",
]
