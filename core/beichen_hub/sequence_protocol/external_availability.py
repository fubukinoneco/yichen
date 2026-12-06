"""Live availability metadata for the two fixed external Sequence exports."""

from __future__ import annotations

from collections.abc import Callable

from .caller_access import CallerAccessFlags, CallerAccessTarget
from .external_contract import CHART_DESIGN_ID, MEDIA_PLAN_ID


_PROTOCOL_IDS = frozenset({CHART_DESIGN_ID, MEDIA_PLAN_ID})
_CHART_GROUP_ID = 'beichen.tools.data_chart'
_SURFACES = frozenset({'discovery', 'use'})


class _FixedExternalAvailability:
    def __init__(self, runtime_state, protocol_registry) -> None:
        self._registry = protocol_registry
        self._store = runtime_state.create_sequence_caller_access_store(
            resolve_defaults=self._resolve_defaults,
        )

    def _registered(self, protocol_id: str) -> bool:
        if protocol_id not in _PROTOCOL_IDS:
            return False
        try:
            current = self._registry.get(protocol_id)
            return current is not None and current.protocol_id == protocol_id
        except Exception:
            return False

    def _resolve_defaults(self, target: CallerAccessTarget) -> CallerAccessFlags | None:
        if target.kind in {'skill', 'ability'} and target.id in _PROTOCOL_IDS:
            registered = self._registered(target.id)
        elif target.kind == 'tool_group' and target.id == _CHART_GROUP_ID:
            registered = self._registered(CHART_DESIGN_ID)
        else:
            return None
        if not registered:
            return None
        return CallerAccessFlags(beichen=True, workbench=True)

    def allows(self, protocol_id: str, surface: str) -> bool:
        try:
            if protocol_id not in _PROTOCOL_IDS or surface not in _SURFACES:
                return False
            # These names refer to the same installed protocol. An override
            # denying either spelling must not be bypassed by the other.
            targets = [CallerAccessTarget(kind='skill', id=protocol_id),
                       CallerAccessTarget(kind='ability', id=protocol_id)]
            if protocol_id == CHART_DESIGN_ID:
                targets.append(CallerAccessTarget(kind='tool_group', id=_CHART_GROUP_ID))
            # The media projection is OUTPUT-only. Its description of optional
            # chart work is not execution of, or a dependency on, chart tools.
            inspections = tuple(self._store.inspect(target) for target in targets)
            revision = inspections[0].revision
            # Do not combine allows read across different persisted revisions.
            # Workbench discovery and use depend on workbench, not beichen.
            return all(item.revision == revision and item.flags is not None
                       and item.flags.workbench is True for item in inspections)
        except Exception:
            return False


def create_external_sequence_availability(
    runtime_state, protocol_registry,
) -> Callable[[str, str], bool]:
    """Bind a read-only callback to the host's persisted availability store.

    This adds no edit or permission-grant path. Native scoped checks remain
    separate, and the external owner remains responsible for release pins.
    Neither this callback nor its defaults resolver enters an owner lock.
    """
    return _FixedExternalAvailability(runtime_state, protocol_registry).allows
