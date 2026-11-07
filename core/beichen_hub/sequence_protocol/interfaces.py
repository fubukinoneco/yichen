from __future__ import annotations

import json
import os
import tempfile
import threading
from collections.abc import Iterable, Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Protocol

from ..contracts import (
    AbilityProtocol,
    ProtocolDisclosure,
    ProtocolInterfaceCard,
    ProtocolInterfaceCatalogSnapshot,
    ProtocolInterfaceKind,
    ProtocolInterfaceRef,
)
from ..errors import (
    HUB_SEQUENCE_PROTOCOL_INTERFACE_CONFLICT,
    HUB_SEQUENCE_PROTOCOL_INTERFACE_IN_USE,
    HUB_SEQUENCE_PROTOCOL_INTERFACE_REGISTRY_INVALID,
    HUB_SEQUENCE_PROTOCOL_INTERFACE_REGISTRY_NOT_RUNNING,
    HUB_SEQUENCE_PROTOCOL_INTERFACE_STORE_INVALID,
    HUB_SEQUENCE_PROTOCOL_INTERFACE_UNKNOWN,
    HubRuntimeError,
)


class ProtocolInterfaceProvider(Protocol):
    provider_id: str

    def load(self) -> tuple[ProtocolInterfaceCard, ...]:
        ...


class StaticProtocolInterfaceProvider:
    def __init__(
        self,
        provider_id: str,
        interfaces: tuple[ProtocolInterfaceCard, ...],
    ) -> None:
        if not provider_id.strip():
            raise ValueError("provider_id cannot be empty")
        self.provider_id = provider_id
        self._interfaces = interfaces

    def load(self) -> tuple[ProtocolInterfaceCard, ...]:
        return self._interfaces


class RuntimeProtocolInterfaceProvider:
    def __init__(self, provider_id: str = "runtime_interfaces") -> None:
        if not provider_id.strip():
            raise ValueError("provider_id cannot be empty")
        self.provider_id = provider_id
        self._lock = threading.RLock()
        self._interfaces: dict[
            tuple[ProtocolInterfaceKind, str],
            ProtocolInterfaceCard,
        ] = {}

    def load(self) -> tuple[ProtocolInterfaceCard, ...]:
        with self._lock:
            return tuple(
                self._interfaces[key]
                for key in sorted(
                    self._interfaces,
                    key=lambda item: (item[0].value, item[1]),
                )
            )

    def register(self, card: ProtocolInterfaceCard) -> None:
        with self._lock:
            key = (card.kind, card.ref_id)
            if key in self._interfaces:
                raise HubRuntimeError(
                    HUB_SEQUENCE_PROTOCOL_INTERFACE_CONFLICT,
                    "The interface material is already registered.",
                )
            self._interfaces[key] = card

    def unregister(
        self,
        ref: ProtocolInterfaceRef,
    ) -> ProtocolInterfaceCard | None:
        with self._lock:
            return self._interfaces.pop((ref.kind, ref.ref_id), None)


class ProtocolInterfaceFileStore:
    provider_id = "file_interfaces"

    def __init__(
        self,
        path: str | Path,
        *,
        provider_id: str = "file_interfaces",
    ) -> None:
        if not provider_id.strip():
            raise ValueError("provider_id cannot be empty")
        self.path = Path(path)
        self.provider_id = provider_id
        self._lock = threading.RLock()

    def load(self) -> tuple[ProtocolInterfaceCard, ...]:
        with self._lock:
            if not self.path.exists():
                return ()
            try:
                payload = json.loads(self.path.read_text(encoding="utf-8"))
                raw_interfaces = payload.get("interfaces", [])
                if not isinstance(raw_interfaces, list):
                    raise ValueError("interfaces must be a list")
                interfaces = [
                    ProtocolInterfaceCard.model_validate(item)
                    for item in raw_interfaces
                ]
            except Exception as exc:
                raise HubRuntimeError(
                    HUB_SEQUENCE_PROTOCOL_INTERFACE_STORE_INVALID,
                    "The protocol interface store could not be loaded.",
                ) from exc
            return tuple(
                sorted(interfaces, key=lambda item: (item.kind.value, item.ref_id))
            )

    def save(self, card: ProtocolInterfaceCard) -> ProtocolInterfaceCard:
        with self._lock:
            interfaces = list(self.load())
            key = (card.kind, card.ref_id)
            if any((item.kind, item.ref_id) == key for item in interfaces):
                raise HubRuntimeError(
                    HUB_SEQUENCE_PROTOCOL_INTERFACE_CONFLICT,
                    "The interface material is already registered.",
                )
            interfaces.append(card)
            self._write(interfaces)
            return card

    def delete(
        self,
        ref: ProtocolInterfaceRef,
    ) -> ProtocolInterfaceCard:
        with self._lock:
            interfaces = list(self.load())
            kept: list[ProtocolInterfaceCard] = []
            removed: ProtocolInterfaceCard | None = None
            for item in interfaces:
                if item.kind == ref.kind and item.ref_id == ref.ref_id:
                    removed = item
                else:
                    kept.append(item)
            if removed is None:
                raise HubRuntimeError(
                    HUB_SEQUENCE_PROTOCOL_INTERFACE_UNKNOWN,
                    "The requested protocol interface material is not managed.",
                )
            self._write(kept)
            return removed

    def _write(self, interfaces: list[ProtocolInterfaceCard]) -> None:
        ordered = sorted(interfaces, key=lambda item: (item.kind.value, item.ref_id))
        payload = {
            "schema_version": "1.0",
            "interfaces": [
                item.model_dump(mode="json")
                for item in ordered
            ],
        }
        self.path.parent.mkdir(parents=True, exist_ok=True)
        fd, temporary_name = tempfile.mkstemp(
            prefix=f".{self.path.name}.",
            suffix=".tmp",
            dir=str(self.path.parent),
            text=True,
        )
        try:
            with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as handle:
                json.dump(payload, handle, ensure_ascii=False, indent=2)
                handle.write("\n")
            os.replace(temporary_name, self.path)
        except Exception as exc:
            try:
                os.unlink(temporary_name)
            except OSError:
                pass
            raise HubRuntimeError(
                HUB_SEQUENCE_PROTOCOL_INTERFACE_STORE_INVALID,
                "The protocol interface store could not be saved.",
            ) from exc


@dataclass(frozen=True, slots=True)
class _InterfaceRegistryGeneration:
    generation: int
    interfaces: Mapping[tuple[ProtocolInterfaceKind, str], ProtocolInterfaceCard]


class ProtocolInterfaceRegistry:
    component_name = "sequence_protocol_interface_registry"

    def __init__(
        self,
        *,
        providers: tuple[ProtocolInterfaceProvider, ...] = (),
    ) -> None:
        self._providers = providers
        self._lock = threading.RLock()
        self._started = False
        self._generation = 0
        self._current: _InterfaceRegistryGeneration | None = None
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
            interfaces = self._load_interfaces()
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
            self._current = _InterfaceRegistryGeneration(
                generation=generation,
                interfaces=interfaces,
            )
            self._generation = generation
            self._last_reload_error = None
            return generation

    def snapshot(
        self,
        *,
        include_on_request: bool = True,
        kinds: Iterable[ProtocolInterfaceKind] | None = None,
        extra_interfaces: Iterable[ProtocolInterfaceCard] = (),
    ) -> ProtocolInterfaceCatalogSnapshot:
        current = self._require_current()
        allowed_kinds = set(kinds) if kinds is not None else None
        interfaces = [
            item
            for item in current.interfaces.values()
            if (
                include_on_request
                or item.disclosure == ProtocolDisclosure.CORE
            )
            and (allowed_kinds is None or item.kind in allowed_kinds)
        ]
        for item in extra_interfaces:
            if (
                include_on_request
                or item.disclosure == ProtocolDisclosure.CORE
            ) and (allowed_kinds is None or item.kind in allowed_kinds):
                interfaces.append(item)
        merged: dict[tuple[ProtocolInterfaceKind, str], ProtocolInterfaceCard]
        merged = {}
        for item in interfaces:
            key = (item.kind, item.ref_id)
            if key in merged:
                raise HubRuntimeError(
                    HUB_SEQUENCE_PROTOCOL_INTERFACE_REGISTRY_INVALID,
                    "Interface refs must be unique in the composed catalog.",
                )
            merged[key] = item
        return ProtocolInterfaceCatalogSnapshot.create(
            generation=current.generation,
            interfaces=list(merged.values()),
        )

    def list_interfaces(
        self,
        *,
        include_on_request: bool = True,
        kind: ProtocolInterfaceKind | None = None,
    ) -> tuple[ProtocolInterfaceCard, ...]:
        snapshot = self.snapshot(
            include_on_request=include_on_request,
            kinds=(kind,) if kind is not None else None,
        )
        return tuple(snapshot.interfaces)

    def get(self, ref: ProtocolInterfaceRef) -> ProtocolInterfaceCard:
        current = self._require_current()
        card = current.interfaces.get((ref.kind, ref.ref_id))
        if card is None:
            raise HubRuntimeError(
                HUB_SEQUENCE_PROTOCOL_INTERFACE_UNKNOWN,
                "The requested protocol interface material is not registered.",
            )
        return card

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
                "registered_interfaces": (
                    len(current.interfaces) if current is not None else 0
                ),
                "last_reload_error": self._last_reload_error,
            }

    def _load_interfaces(
        self,
    ) -> Mapping[tuple[ProtocolInterfaceKind, str], ProtocolInterfaceCard]:
        loaded: list[ProtocolInterfaceCard] = []
        for provider in self._providers:
            try:
                loaded.extend(provider.load())
            except Exception as exc:
                raise HubRuntimeError(
                    HUB_SEQUENCE_PROTOCOL_INTERFACE_REGISTRY_INVALID,
                    f"Interface provider {provider.provider_id} failed to load.",
                ) from exc
        interfaces: dict[
            tuple[ProtocolInterfaceKind, str],
            ProtocolInterfaceCard,
        ] = {}
        for item in loaded:
            key = (item.kind, item.ref_id)
            if key in interfaces:
                raise HubRuntimeError(
                    HUB_SEQUENCE_PROTOCOL_INTERFACE_REGISTRY_INVALID,
                    "Interface refs must be unique.",
                )
            interfaces[key] = item
        return dict(sorted(interfaces.items(), key=lambda item: item[0]))

    def _require_current(self) -> _InterfaceRegistryGeneration:
        with self._lock:
            if not self._started or self._current is None:
                raise HubRuntimeError(
                    HUB_SEQUENCE_PROTOCOL_INTERFACE_REGISTRY_NOT_RUNNING,
                    "The sequence protocol interface registry is not running.",
                )
            return self._current


class ProtocolInterfaceManager:
    def __init__(
        self,
        *,
        registry: ProtocolInterfaceRegistry,
        file_store: ProtocolInterfaceFileStore | None = None,
        runtime_provider: RuntimeProtocolInterfaceProvider | None = None,
        protocol_provider: Any | None = None,
    ) -> None:
        if file_store is None and runtime_provider is None:
            raise ValueError("file_store or runtime_provider is required")
        self.registry = registry
        self.file_store = file_store
        self.runtime_provider = runtime_provider
        self.protocol_provider = protocol_provider

    def create(self, card: ProtocolInterfaceCard) -> ProtocolInterfaceCard:
        if self._exists(card.ref()):
            raise HubRuntimeError(
                HUB_SEQUENCE_PROTOCOL_INTERFACE_CONFLICT,
                "The interface material is already registered.",
            )
        if self.file_store is not None:
            self.file_store.save(card)
            try:
                self.registry.reload()
            except Exception:
                self.file_store.delete(card.ref())
                self.registry.reload()
                raise
        elif self.runtime_provider is not None:
            self.runtime_provider.register(card)
            try:
                self.registry.reload()
            except Exception:
                self.runtime_provider.unregister(card.ref())
                self.registry.reload()
                raise
        return card

    def delete(
        self,
        ref: ProtocolInterfaceRef,
        *,
        force: bool = False,
    ) -> ProtocolInterfaceCard:
        if not force:
            self._raise_if_used(ref)
        if self.file_store is not None:
            removed = self.file_store.delete(ref)
            try:
                self.registry.reload()
            except Exception:
                self.file_store.save(removed)
                self.registry.reload()
                raise
            return removed
        if self.runtime_provider is not None:
            runtime_removed = self.runtime_provider.unregister(ref)
            if runtime_removed is None:
                raise HubRuntimeError(
                    HUB_SEQUENCE_PROTOCOL_INTERFACE_UNKNOWN,
                    "The requested protocol interface material is not managed.",
                )
            try:
                self.registry.reload()
            except Exception:
                self.runtime_provider.register(runtime_removed)
                self.registry.reload()
                raise
            return runtime_removed
        raise AssertionError("unreachable interface manager state")

    def _exists(self, ref: ProtocolInterfaceRef) -> bool:
        try:
            self.registry.get(ref)
        except HubRuntimeError as exc:
            if exc.code == HUB_SEQUENCE_PROTOCOL_INTERFACE_UNKNOWN:
                return False
            raise
        return True

    def _raise_if_used(self, ref: ProtocolInterfaceRef) -> None:
        if self.protocol_provider is None:
            return
        protocols: tuple[AbilityProtocol, ...] = self.protocol_provider.list_protocols(
            include_on_request=True
        )
        for protocol in protocols:
            if any(
                item.kind == ref.kind and item.ref_id == ref.ref_id
                for item in protocol.interface_refs()
            ):
                raise HubRuntimeError(
                    HUB_SEQUENCE_PROTOCOL_INTERFACE_IN_USE,
                    "The interface material is referenced by a registered ability protocol.",
                    details={"protocol_id": protocol.protocol_id},
                )
