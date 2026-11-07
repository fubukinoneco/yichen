from __future__ import annotations

import threading
from collections.abc import Mapping, Sequence
from typing import Protocol

from ..contracts import (
    ConnectorManifest,
    ConnectorPackageCatalogSnapshot,
    ConnectorPackageSummary,
)


class ConnectorPackageProvider(Protocol):
    provider_id: str

    def load(self) -> tuple[ConnectorManifest, ...]:
        ...


class StaticConnectorPackageProvider:
    def __init__(
        self,
        provider_id: str,
        manifests: Sequence[ConnectorManifest],
    ) -> None:
        if not provider_id.strip():
            raise ValueError("provider_id cannot be empty")
        self.provider_id = provider_id
        self._manifests = tuple(manifests)

    def load(self) -> tuple[ConnectorManifest, ...]:
        return self._manifests


class ConnectorPackageRegistry:
    component_name = "connector_package_registry"

    def __init__(
        self,
        providers: tuple[ConnectorPackageProvider, ...] = (),
    ) -> None:
        self._providers = providers
        self._lock = threading.RLock()
        self._started = False
        self._generation = 0
        self._packages: dict[str, ConnectorManifest] = {}
        self._last_reload_error: str | None = None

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
        manifests: dict[str, ConnectorManifest] = {}
        try:
            for provider in self._providers:
                for manifest in provider.load():
                    if manifest.connector_id in manifests:
                        raise ValueError(
                            f"duplicate connector package: {manifest.connector_id}"
                        )
                    manifests[manifest.connector_id] = manifest
        except Exception as exc:
            with self._lock:
                self._last_reload_error = type(exc).__name__
            raise
        with self._lock:
            self._generation += 1
            self._packages = dict(
                sorted(manifests.items(), key=lambda item: item[0])
            )
            self._last_reload_error = None
            return self._generation

    def get(self, connector_id: str) -> ConnectorManifest:
        with self._lock:
            return self._packages[connector_id]

    def snapshot(self) -> ConnectorPackageCatalogSnapshot:
        with self._lock:
            return ConnectorPackageCatalogSnapshot(
                generation=self._generation,
                packages=[
                    ConnectorPackageSummary(
                        connector_id=manifest.connector_id,
                        connector_name=manifest.connector_name,
                        connector_type=manifest.connector_type,
                        connector_version=manifest.connector_version,
                        supported_platform=manifest.supported_platform,
                        trust_level=manifest.trust_level,
                    )
                    for manifest in self._packages.values()
                ],
            )

    def health(self) -> Mapping[str, object]:
        with self._lock:
            return {
                "status": (
                    "healthy"
                    if self._started and self._last_reload_error is None
                    else "degraded"
                    if self._started
                    else "stopped"
                ),
                "generation": self._generation,
                "registered_connector_packages": len(self._packages),
                "last_reload_error": self._last_reload_error,
            }
