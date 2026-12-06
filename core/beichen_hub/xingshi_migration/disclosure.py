from __future__ import annotations

from ..contracts import InboundEvent, RunId
from .capabilities import MIGRATION_NATIVE_OPERATIONS, MigrationHostBridge
from .request import trusted_migration_request


class MigrationScopedDisclosure:
    """Reuses the native accepted-run authority for each disclosure boundary."""

    def __init__(self, bridge: MigrationHostBridge) -> None:
        self._bridge = bridge

    def __call__(
        self, *, capability_id: str, run_id: RunId, root_event: InboundEvent | None,
    ) -> bool:
        native_operation = MIGRATION_NATIVE_OPERATIONS.get(capability_id)
        request = trusted_migration_request(root_event)
        if native_operation is None or request is None:
            return False
        # The canonical request selects the registered operation; only the
        # private bridge's current native token/run/scope can qualify it.
        result = self._bridge.request(
            str(run_id), "xingshi.migration.authorize",
            {"operation_id": request.operation_id, "requested_operation": native_operation},
        )
        return result.get("allowed") is True

    def qualified_definitions(
        self, *, capability_ids: tuple[str, ...], run_id: RunId, root_event: InboundEvent | None,
    ) -> frozenset[str]:
        request = trusted_migration_request(root_event)
        if request is None:
            return frozenset()
        selected = tuple(dict.fromkeys(name for name in capability_ids if name in MIGRATION_NATIVE_OPERATIONS))
        if not selected:
            return frozenset()
        native_names = tuple(MIGRATION_NATIVE_OPERATIONS[name] for name in selected)
        result = self._bridge.request(str(run_id), "xingshi.migration.authorize", {
            "operation_id": request.operation_id, "requested_operations": list(native_names),
        })
        allowed = result.get("allowed_operations")
        if (
            not isinstance(allowed, list) or len(allowed) > len(native_names)
            or any(not isinstance(name, str) or name not in native_names for name in allowed)
            or len(set(allowed)) != len(allowed)
        ):
            return frozenset()
        return frozenset(name for name in selected if MIGRATION_NATIVE_OPERATIONS[name] in allowed)
