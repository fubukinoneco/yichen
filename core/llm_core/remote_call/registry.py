from __future__ import annotations

import importlib
import json
from pathlib import Path
from typing import Type

from .base import ProviderAdapter


class ProviderRegistryError(RuntimeError):
    pass


class ProviderRegistry:
    def __init__(self, providers_dir: str | Path | None = None) -> None:
        self.providers_dir = Path(
            providers_dir or Path(__file__).with_name("providers")
        ).resolve()
        self._adapters: dict[str, Type[ProviderAdapter]] = {}
        self._manifests: dict[str, dict] = {}

    def discover(self) -> None:
        adapters: dict[str, Type[ProviderAdapter]] = {}
        manifests: dict[str, dict] = {}
        for manifest_path in sorted(self.providers_dir.glob("*/manifest.json")):
            if manifest_path.parent.name.startswith("_"):
                continue
            with manifest_path.open("r", encoding="utf-8") as handle:
                manifest = json.load(handle)
            provider_id = manifest["provider_id"]
            module = importlib.import_module(manifest["module"])
            adapter_class = getattr(module, manifest["class"])
            if not issubclass(adapter_class, ProviderAdapter):
                raise ProviderRegistryError(
                    f"{manifest['module']}.{manifest['class']} is not a ProviderAdapter"
                )
            if provider_id in adapters:
                raise ProviderRegistryError(f"duplicate provider plugin: {provider_id}")
            adapters[provider_id] = adapter_class
            manifests[provider_id] = manifest
        self._adapters = adapters
        self._manifests = manifests

    def get(self, provider_id: str) -> Type[ProviderAdapter]:
        try:
            return self._adapters[provider_id]
        except KeyError as exc:
            raise ProviderRegistryError(f"provider plugin not found: {provider_id}") from exc

    def manifests(self) -> dict[str, dict]:
        return dict(self._manifests)

