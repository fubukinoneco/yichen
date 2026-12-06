from __future__ import annotations

import threading
from collections import OrderedDict
from collections.abc import Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from jsonschema import Draft202012Validator  # type: ignore[import-untyped]
from pydantic import ValidationError

from ..contracts import (
    CapabilityCatalogSnapshot,
    CapabilityDefinition,
    CapabilityKind,
    ControlMode,
    ResolvedWorkMode,
)
from ..errors import (
    HUB_CAPABILITY_CATALOG_MISMATCH,
    HUB_CAPABILITY_CATALOG_STALE,
    HUB_CAPABILITY_CONTROL_MODE_UNSUPPORTED,
    HUB_CAPABILITY_CONFIG_INVALID,
    HUB_CAPABILITY_REGISTRY_INVALID,
    HUB_CAPABILITY_REGISTRY_NOT_RUNNING,
    HUB_CAPABILITY_UNKNOWN,
    HubRuntimeError,
)
from ..prompting.persona_store import PersonaStateStore
from ..tool_failure_diagnostics import failure_output
from .config import (
    CapabilityConfigStore,
    CapabilitiesConfig,
    CapabilityOverride,
)
from .packages import (
    BECHEN_CAPABILITY_PACKAGES,
    metadata_for_capability,
    visible_packages,
)
from .provider import CapabilityProvider, CapabilityRegistration
from .labels import capability_display_name
from .disclosure_directory import CapabilityDisclosureDirectory


@dataclass(frozen=True, slots=True)
class _RegistryGeneration:
    generation: int
    registrations: Mapping[str, CapabilityRegistration]


class CapabilityRegistry:
    component_name = "capability_registry"

    def __init__(
        self,
        *,
        providers: tuple[CapabilityProvider, ...],
        persona_store: PersonaStateStore,
        config: CapabilitiesConfig | None = None,
        config_dir: str | Path | None = None,
        disclosure_directory: CapabilityDisclosureDirectory | None = None,
    ) -> None:
        if config is not None and config_dir is not None:
            raise ValueError("config and config_dir cannot both be provided")
        self._providers = providers
        self._persona_store = persona_store
        self._fixed_config = config
        self._config_store = CapabilityConfigStore(config_dir)
        self._lock = threading.RLock()
        self._started = False
        self._generation = 0
        self._current_config: CapabilitiesConfig | None = None
        self._history: OrderedDict[int, _RegistryGeneration] = OrderedDict()
        self._last_reload_error: str | None = None
        self.disclosure_directory = disclosure_directory
        if disclosure_directory is not None:
            disclosure_directory.inventory = self.directory_inventory

    @property
    def config(self) -> CapabilitiesConfig:
        with self._lock:
            if self._current_config is None:
                raise HubRuntimeError(
                    HUB_CAPABILITY_REGISTRY_NOT_RUNNING,
                    "The capability registry is not running.",
                )
            return self._current_config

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
            config = self._fixed_config or self._config_store.load()
            registrations = self._load_registrations(config)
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
            self._history[generation] = _RegistryGeneration(
                generation=generation,
                registrations={
                    item.definition.capability_id: item
                    for item in registrations
                },
            )
            while len(self._history) > config.generation_history_limit:
                self._history.popitem(last=False)
            self._generation = generation
            self._current_config = config
            self._last_reload_error = None
            return generation

    def snapshot(
        self,
        work_mode: ResolvedWorkMode,
        control_mode: ControlMode,
    ) -> CapabilityCatalogSnapshot:
        if control_mode == ControlMode.FULL_SYSTEM:
            raise HubRuntimeError(
                HUB_CAPABILITY_CONTROL_MODE_UNSUPPORTED,
                "Full-system control is not available in the first stage.",
            )
        with self._lock:
            if not self._started or self._generation not in self._history:
                raise HubRuntimeError(
                    HUB_CAPABILITY_REGISTRY_NOT_RUNNING,
                    "The capability registry is not running.",
                )
            generation = self._history[self._generation]
            definitions = [
                registration.definition
                for registration in generation.registrations.values()
                if self._visible(
                    registration.definition,
                    work_mode.definition.mode_id,
                    control_mode,
                )
            ]
        packages = visible_packages(definitions, BECHEN_CAPABILITY_PACKAGES)
        return CapabilityCatalogSnapshot.create(
            generation=generation.generation,
            work_mode_id=work_mode.definition.mode_id,
            control_mode=control_mode,
            capabilities=definitions,
            packages=packages,
            provider_capability_ids=[
                item.capability_id
                for item in definitions
            ],
            disclosure_directory=(self.disclosure_directory.project(definitions)
                                  if self.disclosure_directory is not None else None),
        )

    def directory_inventory(self, context: Any = None) -> tuple[CapabilityDefinition, ...]:
        with self._lock:
            current = self._history.get(self._generation)
            if not self._started or current is None:
                raise HubRuntimeError(HUB_CAPABILITY_REGISTRY_NOT_RUNNING, "The capability registry is not running.")
            return tuple(item.definition for item in current.registrations.values()
                         if context is None or self._visible(item.definition,
                             context.work_mode.definition.mode_id, context.control_mode))

    def resolve(
        self,
        catalog: CapabilityCatalogSnapshot,
        llm_name: str,
    ) -> CapabilityRegistration:
        with self._lock:
            generation = self._history.get(catalog.generation)
            if generation is None:
                raise HubRuntimeError(
                    HUB_CAPABILITY_CATALOG_STALE,
                    "The capability catalog generation is no longer available.",
                    details=failure_output("catalog", "catalog_generation_unavailable"),
                )
            catalog_definition = next(
                (
                    item
                    for item in catalog.capabilities
                    if item.llm_name == llm_name
                ),
                None,
            )
            if catalog_definition is None:
                raise HubRuntimeError(
                    HUB_CAPABILITY_UNKNOWN,
                    "The requested capability was not present in the current visible catalog.",
                    details=failure_output("catalog", "not_in_visible_catalog"),
                )
            if catalog_definition.capability_id not in set(
                catalog.provider_capability_ids
            ):
                raise HubRuntimeError(
                    HUB_CAPABILITY_UNKNOWN,
                    "The requested capability was not disclosed to this invocation. "
                    "No execution or approval decision was attempted for this call.",
                    details=failure_output(
                        "disclosure", catalog.d3_omissions.get(catalog_definition.capability_id, "unknown"),
                    ),
                )
            registration = generation.registrations.get(
                catalog_definition.capability_id
            )
            if registration is None:
                raise HubRuntimeError(
                    HUB_CAPABILITY_CATALOG_MISMATCH,
                    "The capability catalog no longer matches its generation.",
                    details=failure_output("catalog", "definition_invalid"),
                )
            if registration.definition != catalog_definition:
                raise HubRuntimeError(
                    HUB_CAPABILITY_CATALOG_MISMATCH,
                    "The capability definition did not match its generation.",
                    details=failure_output("catalog", "definition_invalid"),
                )
            if not self._visible(
                registration.definition,
                catalog.work_mode_id,
                catalog.control_mode,
            ):
                raise HubRuntimeError(
                    HUB_CAPABILITY_CATALOG_MISMATCH,
                    "The capability was not visible in the catalog context.",
                    details=failure_output("catalog", "scope_mismatch"),
                )
            return registration

    def health(self) -> Mapping[str, Any]:
        with self._lock:
            current = self._history.get(self._generation)
            return {
                "status": (
                    "healthy"
                    if self._started and self._last_reload_error is None
                    else (
                        "degraded"
                        if self._started
                        else "stopped"
                    )
                ),
                "generation": self._generation,
                "registered_capabilities": (
                    len(current.registrations)
                    if current is not None
                    else 0
                ),
                "retained_generations": len(self._history),
                "last_reload_error": self._last_reload_error,
            }

    def inspection_snapshot(self) -> dict[str, Any]:
        """Return a bounded, schema-free admin projection of the local tree."""
        with self._lock:
            current = self._history.get(self._generation)
            if not self._started or current is None:
                raise HubRuntimeError(
                    HUB_CAPABILITY_REGISTRY_NOT_RUNNING,
                    "The capability registry is not running.",
                )
            definitions = tuple(
                registration.definition
                for registration in current.registrations.values()
            )
            generation = current.generation
        packages = visible_packages(definitions, BECHEN_CAPABILITY_PACKAGES)
        directory = (self.disclosure_directory.project(definitions)
                     if self.disclosure_directory is not None else None)
        display_packages = directory.packages if directory is not None else packages
        placements = {item.capability_id: item for item in directory.tools} if directory is not None else {}
        package_order = {item.package_id: index for index, item in enumerate(display_packages)}
        tool_order = {item.capability_id: index for index, item in enumerate(directory.tools)} if directory is not None else {}
        return {
            "generation": generation,
            "registered_capabilities": len(definitions),
            "d0_capability_ids": sorted(
                item.capability_id for item in definitions if item.foundational
            ),
            "packages": [
                {
                    "package_id": item.package_id,
                    "parent_package_id": item.parent_package_id,
                    "display_name": item.display_name,
                    "description": item.description,
                    **({"directory_order": package_order[item.package_id]} if directory is not None else {}),
                }
                for item in display_packages
            ],
            "tools": [
                {
                    "capability_id": item.capability_id,
                    "llm_name": item.llm_name,
                    "display_name": capability_display_name(item),
                    "description": item.description,
                    "package_id": placements[item.capability_id].package_id if item.capability_id in placements else item.package_id,
                    "behavior_path": list(placements[item.capability_id].behavior_path if item.capability_id in placements else item.behavior_path),
                    "exposure_mode": item.exposure_mode.value,
                    "access_profile": item.access_profile.value,
                    "side_effect": item.side_effect.value,
                    "enabled": item.enabled,
                    "llm_callable": item.llm_callable,
                    "canonical_action_ref": item.canonical_action_ref,
                    "prerequisite_kind": item.prerequisite_kind,
                    "definition_hash": item.definition_hash,
                    **({"directory_order": tool_order[item.capability_id],
                        "execution_package_id": item.package_id,
                        "execution_behavior_path": list(item.behavior_path)}
                       if item.capability_id in placements else {}),
                }
                for item in sorted(
                    definitions,
                    key=lambda definition: definition.capability_id,
                )
            ],
            "disclosure_directory": directory.model_dump(mode="json") if directory is not None else None,
        }

    def _load_registrations(
        self,
        config: CapabilitiesConfig,
    ) -> tuple[CapabilityRegistration, ...]:
        loaded: list[CapabilityRegistration] = []
        for provider in self._providers:
            try:
                loaded.extend(provider.load())
            except Exception as exc:
                raise HubRuntimeError(
                    HUB_CAPABILITY_REGISTRY_INVALID,
                    f"Capability provider {provider.provider_id} failed to load.",
                ) from exc

        ids: set[str] = set()
        names: set[str] = set()
        result: list[CapabilityRegistration] = []
        for registration in loaded:
            definition = self._apply_override(
                registration.definition,
                config.overrides.get(
                    registration.definition.capability_id
                ),
            )
            definition = CapabilityDefinition.model_validate(
                {
                    **definition.model_dump(mode="python"),
                    **metadata_for_capability(definition),
                }
            )
            if (
                definition.exposure_mode.value == "discoverable"
                and not definition.behavior_path
                and not definition.foundational
            ):
                raise HubRuntimeError(
                    HUB_CAPABILITY_REGISTRY_INVALID,
                    "Discoverable capabilities require one behavior path.",
                )
            if (
                definition.exposure_mode.value == "disabled"
                and (definition.enabled or definition.llm_callable)
            ):
                raise HubRuntimeError(
                    HUB_CAPABILITY_REGISTRY_INVALID,
                    "Disabled capabilities cannot remain callable.",
                )
            if definition.capability_id in ids:
                raise HubRuntimeError(
                    HUB_CAPABILITY_REGISTRY_INVALID,
                    "Capability IDs must be unique.",
                )
            if definition.llm_name in names:
                raise HubRuntimeError(
                    HUB_CAPABILITY_REGISTRY_INVALID,
                    "Capability LLM names must be unique.",
                )
            self._validate_schema(definition)
            ids.add(definition.capability_id)
            names.add(definition.llm_name)
            result.append(
                CapabilityRegistration(
                    definition=definition,
                    handler=registration.handler,
                    guard=registration.guard,
                    manual_confirmation_only=registration.manual_confirmation_only,
                )
            )

        if set(config.overrides) - ids:
            raise HubRuntimeError(
                HUB_CAPABILITY_CONFIG_INVALID,
                "Capability overrides referenced unknown capability IDs.",
            )
        return tuple(
            sorted(
                result,
                key=lambda item: item.definition.capability_id,
            )
        )

    def _visible(
        self,
        definition: CapabilityDefinition,
        work_mode_id: int,
        control_mode: ControlMode,
    ) -> bool:
        if not definition.enabled or not definition.llm_callable:
            return False
        if control_mode not in definition.allowed_control_modes:
            return False
        if definition.foundational:
            return True
        return self._persona_store.capability_allowed(
            work_mode_id,
            CapabilityKind.TOOL,
            definition.capability_id,
        )

    @staticmethod
    def _apply_override(
        definition: CapabilityDefinition,
        override: CapabilityOverride | None,
    ) -> CapabilityDefinition:
        if override is None:
            return definition
        updates = {
            key: value
            for key, value in override.model_dump().items()
            if value is not None
        }
        try:
            return CapabilityDefinition.model_validate(
                {
                    **definition.model_dump(mode="python"),
                    **updates,
                }
            )
        except ValidationError as exc:
            raise HubRuntimeError(
                HUB_CAPABILITY_CONFIG_INVALID,
                "A capability override was invalid.",
            ) from exc

    @staticmethod
    def _validate_schema(definition: CapabilityDefinition) -> None:
        try:
            Draft202012Validator.check_schema(definition.input_schema)
            if definition.output_schema is not None:
                Draft202012Validator.check_schema(
                    definition.output_schema
                )
        except Exception as exc:
            raise HubRuntimeError(
                HUB_CAPABILITY_REGISTRY_INVALID,
                f"Capability {definition.capability_id} has an invalid schema.",
            ) from exc
