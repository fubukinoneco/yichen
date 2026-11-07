from __future__ import annotations

from collections.abc import Callable, Mapping

from ..contracts import CapabilityDefinition, CapabilitySideEffect
from .cognition_cache import FORMAL_QUARANTINE_TRIGGER, MANUAL_REPAIR_TRIGGER


RecoveryStateProvider = Callable[[], Mapping[str, object]]
SELF_REPAIR_PROBE = "beichen.xingshi.basic_store_probe"
SELF_REPAIR_RECOVER = "beichen.xingshi.basic_store_recover"
SELF_REPAIR_CAPABILITY_IDS = frozenset({SELF_REPAIR_PROBE, SELF_REPAIR_RECOVER})


def active_self_repair_state(
    provider: RecoveryStateProvider | None,
) -> Mapping[str, object] | None:
    """Read only the installed runtime owner, never event or model metadata."""
    if provider is None:
        return None
    try:
        state = provider()
        if not isinstance(state, Mapping):
            return None
        activation_id = state.get("activation_id")
        if (
            state.get("active") is not True
            or state.get("state", "active") not in ("active", "draining")
            or state.get("trigger") not in (
                FORMAL_QUARANTINE_TRIGGER,
                MANUAL_REPAIR_TRIGGER,
            )
            or not isinstance(activation_id, str)
            or not activation_id.strip()
        ):
            return None
        return dict(state)
    except Exception:
        return None


def is_self_repair_capability(definition: CapabilityDefinition) -> bool:
    if definition.capability_id == SELF_REPAIR_PROBE:
        return (
            definition.llm_name == "xingshi_basic_store_probe"
            and definition.canonical_action_ref is None
            and definition.side_effect == CapabilitySideEffect.READ
        )
    if definition.capability_id == SELF_REPAIR_RECOVER:
        return (
            definition.llm_name == "xingshi_basic_store_recover"
            and definition.canonical_action_ref == "system.maintenance"
            and definition.side_effect == CapabilitySideEffect.ADMINISTRATIVE
        )
    return False


def trusted_self_repair_event(event: object, activation_id: str) -> bool:
    """Identify an owner-generated wakeup for this activation, not its text."""
    metadata = getattr(event, "metadata", None)
    source = getattr(event, "source", None)
    actor = getattr(event, "actor", None)
    session = getattr(event, "session", None)
    return (
        isinstance(activation_id, str)
        and bool(activation_id.strip())
        and isinstance(metadata, dict)
        and metadata.get("trusted_internal_event") is True
        and metadata.get("beichen_self_repair") is True
        and metadata.get("recovery_activation_id") == activation_id
        and getattr(source, "adapter", None) == "beichen_internal"
        and getattr(source, "module_id", None) == "beichen.self_repair"
        and getattr(getattr(actor, "kind", None), "value", None) == "service"
        and getattr(actor, "external_id", None) == "beichen.self_repair"
        and getattr(getattr(session, "scope", None), "value", None) == "internal"
    )


def self_repair_event_activation(event: object) -> str | None:
    metadata = getattr(event, "metadata", None)
    activation_id = (
        metadata.get("recovery_activation_id") if isinstance(metadata, dict) else None
    )
    return (
        activation_id
        if isinstance(activation_id, str)
        and trusted_self_repair_event(event, activation_id)
        else None
    )
