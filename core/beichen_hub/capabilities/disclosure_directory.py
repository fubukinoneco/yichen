"""Mutable display references over the existing ordinary-tool registry."""
from __future__ import annotations

from threading import RLock

import json
from collections.abc import Callable, Sequence
from typing import Annotated, Any, Literal

from pydantic import Field

from ..contracts import (
    CapabilityDefinition, CapabilityDirectorySnapshot, CapabilityDirectoryTool,
    CapabilityExposureMode, CapabilityPackage, canonical_json_hash, utc_now,
)
from ..contracts.common import ContractModel
from ..errors import HubRuntimeError
from .labels import capability_display_name
from .packages import BECHEN_CAPABILITY_PACKAGES

DIRECTORY_INVALID = "HUB-CAPABILITY-DIRECTORY-INVALID"
REVISION_CONFLICT = "HUB-CAPABILITY-DIRECTORY-REVISION-CONFLICT"
OPERATION_CONFLICT = "HUB-CAPABILITY-DIRECTORY-OPERATION-CONFLICT"
MAX_PACKAGES = 1024
MAX_TOOLS = 4096
MAX_DEPTH = 16

PackageId = Annotated[str, Field(min_length=1, max_length=128,
    pattern=r"^[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)+$")]


class CreateDirectoryPackage(ContractModel):
    kind: Literal["create_package"]
    package: CapabilityPackage


class UpdateDirectoryPackage(ContractModel):
    kind: Literal["update_package"]
    package: CapabilityPackage


class MoveDirectoryTool(ContractModel):
    kind: Literal["move_tool"]
    capability_id: PackageId
    package_id: PackageId | None


class ReorderDirectoryPackages(ContractModel):
    kind: Literal["reorder_packages"]
    parent_package_id: PackageId | None
    package_ids: list[PackageId] = Field(max_length=MAX_PACKAGES)


class ReorderDirectoryTools(ContractModel):
    kind: Literal["reorder_tools"]
    package_id: PackageId | None
    capability_ids: list[PackageId] = Field(max_length=MAX_TOOLS)


class RemoveDirectoryPackage(ContractModel):
    kind: Literal["remove_package"]
    package_id: PackageId


DirectoryChange = Annotated[
    CreateDirectoryPackage | UpdateDirectoryPackage | MoveDirectoryTool |
    ReorderDirectoryPackages | ReorderDirectoryTools | RemoveDirectoryPackage,
    Field(discriminator="kind"),
]


class DirectoryEdit(ContractModel):
    expected_revision: int = Field(ge=0, strict=True)
    changes: list[DirectoryChange] = Field(min_length=1, max_length=32)


class _DirectoryState(ContractModel):
    revision: int = Field(default=0, ge=0)
    packages: list[CapabilityPackage] = Field(default_factory=list, max_length=MAX_PACKAGES)
    removed_package_ids: list[PackageId] = Field(default_factory=list, max_length=MAX_PACKAGES)
    tool_packages: dict[PackageId, PackageId | None] = Field(default_factory=dict, max_length=MAX_TOOLS)
    package_order: dict[PackageId, int] = Field(default_factory=dict, max_length=MAX_PACKAGES)
    tool_order: dict[PackageId, int] = Field(default_factory=dict, max_length=MAX_TOOLS)


def _state(row: Any) -> _DirectoryState:
    if row is None:
        return _DirectoryState()
    payload = json.loads(row["payload_json"])
    if canonical_json_hash(payload) != row["payload_hash"]:
        raise ValueError("Directory metadata hash differs")
    result = _DirectoryState.model_validate(payload)
    if result.revision != row["revision"]:
        raise ValueError("Directory metadata revision differs")
    return result


class CapabilityDirectoryStore:
    """Only display metadata and original-operation idempotency live here."""

    def __init__(self, database: Any) -> None:
        self.database = database

    def load(self) -> _DirectoryState:
        return _state(self.database.read_one(
            "SELECT revision, payload_json, payload_hash FROM capability_directory_state WHERE singleton = 1"))

    def edit(self, *, operation_id: str, run_id: str, edit: DirectoryEdit,
             change: Callable[[_DirectoryState], _DirectoryState]) -> dict[str, Any]:
        fingerprint = canonical_json_hash(edit.model_dump(mode="json"))
        with self.database.transaction() as connection:
            previous = connection.execute(
                "SELECT run_id, fingerprint, result_json FROM capability_directory_operations WHERE operation_id = ?",
                (operation_id,),
            ).fetchone()
            if previous is not None:
                if previous["run_id"] != run_id or previous["fingerprint"] != fingerprint:
                    raise HubRuntimeError(OPERATION_CONFLICT, "The original directory operation has different input.")
                return json.loads(previous["result_json"])
            current = _state(connection.execute(
                "SELECT revision, payload_json, payload_hash FROM capability_directory_state WHERE singleton = 1",
            ).fetchone())
            if current.revision != edit.expected_revision:
                raise HubRuntimeError(REVISION_CONFLICT, "Use the current disclosure-directory revision.")
            updated = change(current)
            changed = updated.model_dump(exclude={"revision"}) != current.model_dump(exclude={"revision"})
            updated = updated.model_copy(update={"revision": current.revision + int(changed)})
            payload = updated.model_dump(mode="json")
            metadata_hash = canonical_json_hash(payload)
            timestamp = utc_now().isoformat()
            result = {"operation_id": operation_id, "revision": updated.revision,
                      "metadata_hash": metadata_hash, "changed": changed, "committed_at": timestamp,
                      "execution_definitions_changed": False, "execution_registry_reloaded": False}
            connection.execute(
                "INSERT INTO capability_directory_state(singleton, revision, payload_json, payload_hash) VALUES (1, ?, ?, ?) "
                "ON CONFLICT(singleton) DO UPDATE SET revision=excluded.revision, payload_json=excluded.payload_json, payload_hash=excluded.payload_hash",
                (updated.revision, json.dumps(payload, ensure_ascii=False, sort_keys=True), metadata_hash),
            )
            connection.execute(
                "INSERT INTO capability_directory_operations(operation_id, run_id, fingerprint, result_json, committed_at) VALUES (?, ?, ?, ?, ?)",
                (operation_id, run_id, fingerprint, json.dumps(result, sort_keys=True), timestamp),
            )
        return result


def _packages(state: _DirectoryState) -> dict[str, CapabilityPackage]:
    by_id = {item.package_id: item for item in BECHEN_CAPABILITY_PACKAGES}
    by_id.update({item.package_id: item for item in state.packages})
    for identifier in state.removed_package_ids:
        by_id.pop(identifier, None)
    return by_id


def _validate_state(state: _DirectoryState) -> dict[str, CapabilityPackage]:
    by_id = _packages(state)
    if len(by_id) > MAX_PACKAGES or len({item.package_id for item in state.packages}) != len(state.packages):
        raise ValueError("Directory package budget or identity is invalid")
    if len(set(state.removed_package_ids)) != len(state.removed_package_ids):
        raise ValueError("Directory removal references repeat")
    for package in by_id.values():
        seen: set[str] = set()
        cursor: str | None = package.package_id
        while cursor is not None:
            if cursor not in by_id or cursor in seen or len(seen) >= MAX_DEPTH:
                raise ValueError("Directory parents must be known, acyclic and bounded")
            seen.add(cursor)
            cursor = by_id[cursor].parent_package_id
    if any(identifier is not None and identifier not in by_id for identifier in state.tool_packages.values()):
        raise ValueError("Directory tool reference has an unknown package")
    if any(type(value) is not int or value < 0 for value in [*state.package_order.values(), *state.tool_order.values()]):
        raise ValueError("Directory order is invalid")
    return by_id


def _eligible(definition: CapabilityDefinition) -> bool:
    return (definition.enabled and definition.llm_callable and not definition.foundational
            and definition.exposure_mode == CapabilityExposureMode.DISCOVERABLE)


def _placement(state: _DirectoryState, definition: CapabilityDefinition,
               packages: dict[str, CapabilityPackage]) -> str | None:
    if definition.capability_id in state.tool_packages:
        return state.tool_packages[definition.capability_id]
    cursor = definition.package_id
    defaults = {item.package_id: item for item in BECHEN_CAPABILITY_PACKAGES}
    # An empty removed default group must not hide future independent tools.
    while cursor is not None and cursor not in packages:
        cursor = defaults[cursor].parent_package_id if cursor in defaults else None
    return cursor


def project_directory(state: _DirectoryState, definitions: Sequence[CapabilityDefinition]) -> CapabilityDirectorySnapshot:
    packages = _validate_state(state)
    ordered_packages = sorted(packages.values(), key=lambda item: (state.package_order.get(item.package_id, 0), item.package_id))
    tools = []
    for definition in definitions:
        if not _eligible(definition):
            continue
        package_id = _placement(state, definition, packages)
        labels = []
        cursor = package_id
        while cursor is not None:
            labels.append(packages[cursor].display_name)
            cursor = packages[cursor].parent_package_id
        path = (*reversed(labels), capability_display_name(definition))
        tools.append(CapabilityDirectoryTool(capability_id=definition.capability_id,
                                             package_id=package_id, behavior_path=path))
    tools.sort(key=lambda item: (item.package_id or "", state.tool_order.get(item.capability_id, 0), item.capability_id))
    return CapabilityDirectorySnapshot.create(revision=state.revision, packages=ordered_packages, tools=tools)


class CapabilityDisclosureDirectory:
    def __init__(self, store: CapabilityDirectoryStore) -> None:
        self.store = store
        self.inventory: Callable[[Any], Sequence[CapabilityDefinition]] | None = None
        self.workbench_edit_fence = RLock()

    def project(self, definitions: Sequence[CapabilityDefinition]) -> CapabilityDirectorySnapshot | None:
        state = self.store.load()
        return project_directory(state, definitions) if state.revision else None

    def inspect(self, definitions: Sequence[CapabilityDefinition]) -> dict[str, Any]:
        state = self.store.load()
        return project_directory(state, definitions).model_dump(mode="json")

    def current_definitions(self, context: Any) -> Sequence[CapabilityDefinition]:
        return (self.inventory(context) if self.inventory is not None
                else context.catalog_snapshot.capabilities)

    def edit(self, arguments: dict[str, Any], context: Any) -> dict[str, Any]:
        edit = DirectoryEdit.model_validate(arguments)
        if not context.current_execution_id or context.is_cancelled():
            raise ValueError("Directory edits require the original active authorized tool operation")
        definitions = {item.capability_id: item for item in context.catalog_snapshot.capabilities}
        inventory = tuple(self.inventory(None)) if self.inventory is not None else tuple(definitions.values())
        current_visible = {item.capability_id: item for item in self.current_definitions(context)}

        def change(original: _DirectoryState) -> _DirectoryState:
            state = original.model_copy(deep=True)
            for request in edit.changes:
                packages = _validate_state(state)
                if isinstance(request, (CreateDirectoryPackage, UpdateDirectoryPackage)):
                    identifier = request.package.package_id
                    if (identifier in packages) != isinstance(request, UpdateDirectoryPackage):
                        raise ValueError("Create requires a new directory ID; update requires an existing one")
                    state.packages[:] = [item for item in state.packages if item.package_id != identifier]
                    state.packages.append(request.package)
                    state.removed_package_ids[:] = [item for item in state.removed_package_ids if item != identifier]
                elif isinstance(request, MoveDirectoryTool):
                    definition = definitions.get(request.capability_id)
                    current = current_visible.get(request.capability_id)
                    if (definition is None or current is None or not _eligible(definition)
                            or not _eligible(current) or definition.foundational or current.foundational):
                        raise ValueError("Only a currently visible ordinary tool may be regrouped; D0 and hidden tools stay unchanged")
                    if request.package_id is not None and request.package_id not in packages:
                        raise ValueError("The target disclosure package is unknown")
                    state.tool_packages[request.capability_id] = request.package_id
                    state.tool_order.pop(request.capability_id, None)
                elif isinstance(request, ReorderDirectoryPackages):
                    if request.parent_package_id is not None and request.parent_package_id not in packages:
                        raise ValueError("The ordering parent is unknown")
                    siblings = {item.package_id for item in packages.values() if item.parent_package_id == request.parent_package_id}
                    self._require_order(request.package_ids, siblings)
                    state.package_order.update({identifier: index for index, identifier in enumerate(request.package_ids)})
                elif isinstance(request, ReorderDirectoryTools):
                    if request.package_id is not None and request.package_id not in packages:
                        raise ValueError("The ordering package is unknown")
                    members = {item.capability_id for item in current_visible.values()
                               if _eligible(item) and _placement(state, item, packages) == request.package_id}
                    self._require_order(request.capability_ids, members)
                    state.tool_order.update({identifier: index for index, identifier in enumerate(request.capability_ids)})
                else:
                    if request.package_id not in packages:
                        raise ValueError("The disclosure package is unknown")
                    if (any(item.parent_package_id == request.package_id for item in packages.values())
                            or any(_placement(state, item, packages) == request.package_id for item in inventory)):
                        raise ValueError("Move members and children before removing a disclosure package; tools are never deleted")
                    state.packages[:] = [item for item in state.packages if item.package_id != request.package_id]
                    state.removed_package_ids.append(request.package_id)
                    state.package_order.pop(request.package_id, None)
                    for identifier, package_id in list(state.tool_packages.items()):
                        if package_id == request.package_id:
                            state.tool_packages.pop(identifier)
                            state.tool_order.pop(identifier, None)
                _validate_state(state)
            return _DirectoryState.model_validate(state.model_dump(mode="python"))

        with self.workbench_edit_fence:
            return self.store.edit(operation_id=str(context.current_execution_id), run_id=str(context.run_id),
                                   edit=edit, change=change)

    @staticmethod
    def _require_order(identifiers: list[str], expected: set[str]) -> None:
        if len(identifiers) != len(set(identifiers)) or set(identifiers) != expected:
            raise ValueError("Ordering requires each current member exactly once")
