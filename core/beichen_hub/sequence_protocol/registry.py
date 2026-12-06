from __future__ import annotations

import threading
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from typing import Any, Protocol

from ..contracts import (
    AbilityGroup,
    AbilityProtocol,
    AbilityProtocolCatalogSnapshot,
    ProtocolDisclosure,
)
from ..errors import (
    HUB_SEQUENCE_PROTOCOL_REGISTRY_INVALID,
    HUB_SEQUENCE_PROTOCOL_REGISTRY_NOT_RUNNING,
    HUB_SEQUENCE_PROTOCOL_UNKNOWN,
    HubRuntimeError,
)
from .protocol_pin import ProtocolVersionPin, protocol_content_hash


class AbilityProtocolProvider(Protocol):
    provider_id: str

    def load(self) -> tuple[AbilityProtocol, ...]:
        ...


class StaticAbilityProtocolProvider:
    def __init__(
        self,
        provider_id: str,
        protocols: tuple[AbilityProtocol, ...],
    ) -> None:
        if not provider_id.strip():
            raise ValueError("provider_id cannot be empty")
        self.provider_id = provider_id
        self._protocols = protocols

    def load(self) -> tuple[AbilityProtocol, ...]:
        return self._protocols


class RuntimeAbilityProtocolProvider:
    def __init__(self, provider_id: str = "runtime") -> None:
        if not provider_id.strip():
            raise ValueError("provider_id cannot be empty")
        self.provider_id = provider_id
        self._lock = threading.RLock()
        self._protocols: dict[str, AbilityProtocol] = {}

    def load(self) -> tuple[AbilityProtocol, ...]:
        with self._lock:
            return tuple(
                self._protocols[key]
                for key in sorted(self._protocols)
            )

    def register(self, protocol: AbilityProtocol) -> None:
        with self._lock:
            if protocol.protocol_id in self._protocols:
                raise HubRuntimeError(
                    HUB_SEQUENCE_PROTOCOL_REGISTRY_INVALID,
                    "Ability protocol IDs must be unique.",
                )
            self._protocols[protocol.protocol_id] = protocol

    def unregister(self, protocol_id: str) -> None:
        with self._lock:
            self._protocols.pop(protocol_id, None)


@dataclass(frozen=True, slots=True)
class _RegistryGeneration:
    generation: int
    protocols: Mapping[str, AbilityProtocol]
    groups: Mapping[str, AbilityGroup]
    owners: Mapping[str, AbilityProtocolProvider]


class AbilityProtocolRegistry:
    component_name = "sequence_protocol_registry"

    def __init__(
        self,
        *,
        providers: tuple[AbilityProtocolProvider, ...] = (),
        groups: tuple[AbilityGroup, ...] = (),
    ) -> None:
        self._providers = providers
        self._configured_groups = groups
        self._lock = threading.RLock()
        self._started = False
        self._generation = 0
        self._current: _RegistryGeneration | None = None
        self._last_reload_error: str | None = None

    @property
    def generation(self) -> int:
        with self._lock:
            return self._generation

    def start(self) -> None:
        with self._lock:
            if self._started:
                return
        self.reload()
        with self._lock:
            self._started = True

    def stop(self) -> None:
        with self._lock:
            self._started = False

    def reload(self) -> int:
        try:
            protocols, owners = self._load_protocols()
            groups = self._load_groups(protocols)
        except Exception as exc:
            with self._lock:
                self._last_reload_error = (
                    exc.code
                    if isinstance(exc, HubRuntimeError)
                    else type(exc).__name__
                )
            raise
        with self._lock:
            generation = self._generation + 1
            self._current = _RegistryGeneration(
                generation=generation,
                protocols=protocols,
                groups=groups,
                owners=owners,
            )
            self._generation = generation
            self._last_reload_error = None
            return generation

    def snapshot(
        self,
        *,
        include_on_request: bool = False,
    ) -> AbilityProtocolCatalogSnapshot:
        current = self._require_current()
        protocols = [
            protocol.summary()
            for protocol in current.protocols.values()
            if self._is_active(current, protocol.protocol_id)
            and (include_on_request or protocol.disclosure == ProtocolDisclosure.CORE)
        ]
        groups = [
            group
            for group in current.groups.values()
            if all(self._is_active(current, identifier) for identifier in group.protocol_ids)
            and (include_on_request or group.disclosure == ProtocolDisclosure.CORE)
        ]
        return AbilityProtocolCatalogSnapshot.create(
            generation=current.generation,
            protocols=protocols,
            groups=groups,
        )

    def list_protocols(
        self,
        *,
        include_on_request: bool = True,
    ) -> tuple[AbilityProtocol, ...]:
        current = self._require_current()
        return tuple(
            protocol
            for protocol in current.protocols.values()
            if self._is_active(current, protocol.protocol_id)
            and (include_on_request or protocol.disclosure == ProtocolDisclosure.CORE)
        )

    def get(self, protocol_id: str) -> AbilityProtocol:
        current = self._require_current()
        identifier = protocol_id.strip()
        protocol = current.protocols.get(identifier)
        if protocol is not None and self._is_active(current, protocol.protocol_id):
            return protocol
        exact_name_matches = [
            item
            for item in current.protocols.values()
            if item.protocol_name == identifier and self._is_active(current, item.protocol_id)
        ]
        if len(exact_name_matches) == 1:
            return exact_name_matches[0]
        folded = identifier.casefold()
        folded_name_matches = [
            item
            for item in current.protocols.values()
            if item.protocol_name.casefold() == folded and self._is_active(current, item.protocol_id)
        ]
        if len(folded_name_matches) == 1:
            return folded_name_matches[0]
        raise HubRuntimeError(
            HUB_SEQUENCE_PROTOCOL_UNKNOWN,
            "The requested ability protocol is not registered.",
        )

    def get_exact(self, pin: ProtocolVersionPin) -> AbilityProtocol:
        current = self._require_current()
        head = current.protocols.get(pin.ref_id)
        if head is None or not self._is_active(current, pin.ref_id):
            raise HubRuntimeError(
                HUB_SEQUENCE_PROTOCOL_UNKNOWN,
                "The pinned ability protocol is no longer registered.",
            )
        candidate = head if head.version == pin.version else None
        if candidate is None:
            get_version = getattr(current.owners[pin.ref_id], "get_version", None)
            if callable(get_version):
                candidate = get_version(pin.ref_id, pin.version)
        return self._check_pin(candidate, pin)

    def get_current_exact(self, pin: ProtocolVersionPin) -> AbilityProtocol:
        """Resolve one immutable current head, not an accepted historical version."""
        current = self._require_current()
        protocol = current.protocols.get(pin.ref_id)
        if protocol is None or not self._is_active(current, pin.ref_id):
            raise HubRuntimeError(
                HUB_SEQUENCE_PROTOCOL_UNKNOWN,
                "The disclosed ability protocol is no longer registered; disclose it again before a new call.",
            )
        try:
            return self._check_pin(protocol, pin)
        except HubRuntimeError as exc:
            raise HubRuntimeError(
                HUB_SEQUENCE_PROTOCOL_UNKNOWN,
                "The disclosed ability protocol content has changed; disclose its current exact version again.",
            ) from exc

    def read_accepted(self, pin: ProtocolVersionPin) -> AbilityProtocol:
        """Read immutable history, never grant a new invocation admission."""
        current = self._require_current()
        head = current.protocols.get(pin.ref_id)
        candidate = head if head is not None and head.version == pin.version else None
        if candidate is None:
            for provider in self._providers:
                get_version = getattr(provider, "get_version", None)
                if callable(get_version):
                    candidate = get_version(pin.ref_id, pin.version)
                    if candidate is not None:
                        break
        return self._check_pin(candidate, pin)

    def _check_pin(self, candidate: AbilityProtocol | None, pin: ProtocolVersionPin) -> AbilityProtocol:
        if (
            candidate is None
            or candidate.protocol_id != pin.ref_id
            or candidate.version != pin.version
            or self.content_hash(candidate) != pin.definition_hash
        ):
            raise HubRuntimeError(
                HUB_SEQUENCE_PROTOCOL_UNKNOWN,
                "The exact ability protocol version and content pin are unavailable.",
            )
        return candidate

    def begin_invocation(self, protocol: AbilityProtocol, begin: Callable[[], None]) -> None:
        current = self._require_current()
        owner = current.owners.get(protocol.protocol_id)
        if owner is None:
            raise HubRuntimeError(HUB_SEQUENCE_PROTOCOL_UNKNOWN, "The protocol has no current admission owner.")
        admit = getattr(owner, "begin_invocation", None)
        if callable(admit):
            admit(protocol.protocol_id, begin)
        else:
            begin()

    @staticmethod
    def _is_active(current: _RegistryGeneration, protocol_id: str) -> bool:
        owner = current.owners.get(protocol_id)
        if owner is None:
            return False
        is_active = getattr(owner, "is_active", None)
        return bool(is_active(protocol_id)) if callable(is_active) else True

    def content_hash(self, protocol: AbilityProtocol) -> str:
        for provider in self._providers:
            get_hash = getattr(provider, "content_hash", None)
            if callable(get_hash):
                value = get_hash(protocol.protocol_id, protocol.version)
                if value is not None:
                    accepted = provider.get_version(protocol.protocol_id, protocol.version)
                    if accepted is None or accepted != protocol:
                        raise ValueError("Only this provider's immutable accepted content can exclude its local registration receipt")
                    return value
        return protocol_content_hash(protocol)

    def pin(self, protocol: AbilityProtocol) -> ProtocolVersionPin:
        return ProtocolVersionPin(ref_id=protocol.protocol_id, version=protocol.version,
                                  definition_hash=self.content_hash(protocol))

    def health(self) -> Mapping[str, Any]:
        with self._lock:
            current = self._current
            return {
                "status": (
                    "healthy"
                    if self._started and self._last_reload_error is None
                    else "degraded"
                    if self._started
                    else "stopped"
                ),
                "generation": self._generation,
                "registered_protocols": (
                    len(current.protocols) if current is not None else 0
                ),
                "registered_groups": (
                    len(current.groups) if current is not None else 0
                ),
                "last_reload_error": self._last_reload_error,
            }

    def _load_protocols(self) -> tuple[Mapping[str, AbilityProtocol], Mapping[str, AbilityProtocolProvider]]:
        protocols: dict[str, AbilityProtocol] = {}
        owners: dict[str, AbilityProtocolProvider] = {}
        for provider in self._providers:
            try:
                loaded = provider.load()
            except Exception as exc:
                raise HubRuntimeError(
                    HUB_SEQUENCE_PROTOCOL_REGISTRY_INVALID,
                    f"Ability protocol provider {provider.provider_id} failed to load.",
                ) from exc
            for protocol in loaded:
                if protocol.protocol_id in protocols:
                    raise HubRuntimeError(
                        HUB_SEQUENCE_PROTOCOL_REGISTRY_INVALID,
                        "Ability protocol IDs must be unique.",
                    )
                protocols[protocol.protocol_id] = protocol
                owners[protocol.protocol_id] = provider
        return dict(sorted(protocols.items())), owners

    def _load_groups(
        self,
        protocols: Mapping[str, AbilityProtocol],
    ) -> Mapping[str, AbilityGroup]:
        groups: dict[str, AbilityGroup] = {}
        for group in self._configured_groups:
            if group.group_id in groups:
                raise HubRuntimeError(
                    HUB_SEQUENCE_PROTOCOL_REGISTRY_INVALID,
                    "Ability protocol group IDs must be unique.",
                )
            missing = set(group.protocol_ids) - set(protocols)
            if missing:
                raise HubRuntimeError(
                    HUB_SEQUENCE_PROTOCOL_REGISTRY_INVALID,
                    "Ability protocol groups referenced unknown protocols.",
                )
            groups[group.group_id] = group

        return dict(sorted(groups.items()))

    def _require_current(self) -> _RegistryGeneration:
        with self._lock:
            if not self._started or self._current is None:
                raise HubRuntimeError(
                    HUB_SEQUENCE_PROTOCOL_REGISTRY_NOT_RUNNING,
                    "The sequence protocol registry is not running.",
                )
            return self._current
