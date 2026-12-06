from __future__ import annotations

from typing import Iterable, Protocol

from ..contracts import CapabilityDefinition, CapabilityExposureMode, InboundEvent, RunId


class ScopedDefinitionDisclosure(Protocol):
    """Composition-owned qualification, never event metadata or model arguments."""

    def __call__(
        self, *, capability_id: str, run_id: RunId, root_event: InboundEvent | None,
    ) -> bool: ...


class ScopedDefinitionSetDisclosure(Protocol):
    """Optional freeze-only optimization, not a generic authorization source."""

    def qualified_definitions(
        self, *, capability_ids: tuple[str, ...], run_id: RunId, root_event: InboundEvent | None,
    ) -> frozenset[str]: ...


def contextual_definition_allowed(
    disclosure: ScopedDefinitionDisclosure | None,
    *, definition: CapabilityDefinition, run_id: RunId, root_event: InboundEvent | None,
) -> bool:
    if disclosure is None or definition.exposure_mode != CapabilityExposureMode.CONTEXTUAL:
        return False
    try:
        return disclosure(
            capability_id=definition.capability_id, run_id=run_id, root_event=root_event,
        ) is True
    except Exception:
        return False


def contextual_definitions_allowed(
    disclosure: ScopedDefinitionDisclosure | None,
    *, definitions: Iterable[CapabilityDefinition], run_id: RunId, root_event: InboundEvent | None,
) -> frozenset[str]:
    contextual = tuple({
        definition.capability_id: definition for definition in definitions
        if definition.exposure_mode == CapabilityExposureMode.CONTEXTUAL
    }.values())
    if disclosure is None or not contextual:
        return frozenset()
    try:
        qualify_set = getattr(disclosure, "qualified_definitions", None)
        if callable(qualify_set):
            requested = tuple(definition.capability_id for definition in contextual)
            allowed = qualify_set(capability_ids=requested, run_id=run_id, root_event=root_event)
            return allowed if isinstance(allowed, frozenset) and allowed.issubset(requested) else frozenset()
    except Exception:
        return frozenset()
    # Existing scalar compositions retain their original per-definition checks.
    return frozenset(definition.capability_id for definition in contextual if contextual_definition_allowed(
        disclosure, definition=definition, run_id=run_id, root_event=root_event,
    ))
