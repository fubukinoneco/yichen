"""The local conversation authority for installed declarative plugins."""

from __future__ import annotations

from collections import OrderedDict
from collections.abc import Callable, Mapping
from contextlib import contextmanager
from contextvars import ContextVar
from copy import deepcopy
from dataclasses import dataclass, field
from hashlib import sha256
from pathlib import Path, PurePosixPath
from time import monotonic
import json
from typing import TYPE_CHECKING
from uuid import uuid4
from weakref import WeakSet

from core.yichen_llm_workbench.v2.agent_runtime.contracts import valid_object_id
from core.yichen_llm_workbench.v2.plugins.catalog import (
    MAX_PLUGINS, MAX_RECEIPTS, MAX_SELECTIONS, MAX_UPGRADE_LINEAGE,
    PluginCatalog, PluginEntry, PluginReceipt, PluginSelection, PluginUpgradeLink,
)
from core.yichen_llm_workbench.v2.plugins.manifest import MANIFEST_NAME, PluginPackage, PluginPackageError, load_package, package_from_files
from core.yichen_llm_workbench.v2.plugins.lifecycle import (
    MAX_NOTICES_PER_EVENT, PluginMaterial, PluginNotice, PluginSourceSnapshot, PluginTurnSnapshot,
    freeze_records, has_runtime_hooks, project_material,
)
from core.yichen_llm_workbench.v2.plugins.page import project_page
from core.yichen_llm_workbench.v2.prompting import AgentRole, PromptContributionScope, PromptContributionSnapshot, PromptMode

from .contracts import FrameworkActor, FrameworkError
from core.shared.official_cli_wire import OFFICIAL_CLI_PLUGIN_ID
from .plugin_delivery import PluginRepositoryArchiveReceiver
from .plugin_directories import PluginDataDirectories
from .plugin_pages import InteractivePluginPages
from .project_plugin_prompt import project_plugin_prompt
from .storage import canonical, digest
from .wire import (
    PLUGIN_COMMANDS, PLUGIN_GENERIC_CREATE, PLUGIN_MUTATIONS, PREFIX, PluginEnable, PluginGenericCreate,
    PluginImportCommit, PluginImportPreview, PluginList,
    PluginInteractiveClose, PluginInteractiveOpen, PluginInteractiveUpdate, PluginMutation, PluginMutationReceiptLookup,
    PluginComponentCheck, PluginComponentClose, PluginComponentOpen,
    PluginPage, PluginRemove, PluginSelectionRead, PluginSelectionUpdate, PluginUpgradeCommit, parse_mutation,
)

if TYPE_CHECKING:
    from core.yichen_llm_workbench.v2.plugins.interactive_page import PluginPageDefinition
    from .owner import ConversationFramework, _BindingContext


_PREVIEW_TTL = 120
_MAX_PREVIEWS = 4
_SKILL_INDEX_LIMIT = 16
_MAX_SKILL_TEXT_BYTES = 4096
_MAX_PROMPT_SNAPSHOT_INPUTS = 128
_OFFICIAL_CLI_VERSION = "1.0.0"
# Host-owned settings launchers are listed alongside ordinary packages, not lent as package material.
_OFFICIAL_CLI_ENTRY = PluginEntry(
    plugin_id=OFFICIAL_CLI_PLUGIN_ID, version=_OFFICIAL_CLI_VERSION,
    package_digest=digest([OFFICIAL_CLI_PLUGIN_ID, _OFFICIAL_CLI_VERSION]),
    display_name="官方 CLI 智能体", description="Codex、Antigravity、Claude Code",
    enabled=True, has_page=False, skill_count=0, tool_package_count=0, mcp_count=0,
    conversation_contribution_count=0, install_source="built_in",
)


@dataclass(slots=True, eq=False, weakref_slot=True)
class _AdmittedPluginMaterial:
    context: object = field(repr=False)
    turn_id: str
    role: AgentRole
    packages: tuple = field(repr=False)
    snapshot: PluginTurnSnapshot = field(repr=False)
    project_source: PluginSourceSnapshot | None = field(default=None, repr=False)
    withdrawn: set[str] = field(default_factory=set, repr=False)
    sponsor: _AdmittedPluginMaterial | None = field(default=None, repr=False)


@dataclass(slots=True, eq=False, weakref_slot=True)
class _AdmittedTaskPluginMaterial:
    actor: FrameworkActor = field(repr=False)
    entry: PluginEntry = field(repr=False)
    package: PluginPackage = field(repr=False)
    snapshot: PluginTurnSnapshot = field(repr=False)
    page_id: str
    withdrawn: bool = False
_MAX_DEPENDENCY_CHECKS = MAX_PLUGINS * 32


@dataclass(slots=True)
class _NativeRequirements:
    read_channels: Callable[[], tuple[int, int, int, Mapping[str, str]]]
    component_request: Callable[[str, dict], dict] | None = None
    mcp_current: Callable[[str, str, str], tuple[int, int] | None] | None = None
    sequence_current: Callable[[str, str, str | None], tuple[str, str, int, int] | str | None] | None = None
    channels: Mapping[str, str] | None = None
    channel_generation: tuple[int, int, int] | None = None
    checked_channels: bool = False
    components: dict | None = None
    checked_components: bool = False
    mcp_revisions: dict[tuple[str, str, str], tuple[int, int] | None] | None = None
    sequence_revisions: dict[tuple[str, str, str | None], tuple[str, str, int, int] | str | None] | None = None

    def sequence_revision(self, dependency):
        if self.sequence_current is None:
            return None
        if self.sequence_revisions is None:
            self.sequence_revisions = {}
        key = dependency.kind, dependency.ref_id, dependency.version
        if key not in self.sequence_revisions:
            if len(self.sequence_revisions) >= 8:
                return None
            try:
                value = self.sequence_current(*key)
                valid = (type(value) is tuple and len(value) == 4
                         and type(value[0]) is str and 0 < len(value[0]) <= 64
                         and type(value[1]) is str and len(value[1]) == 64
                         and all(ch in '0123456789abcdef' for ch in value[1])
                         and all(type(part) is int and 0 <= part <= 2**53 - 1 for part in value[2:]))
                self.sequence_revisions[key] = value if valid or value == 'version_mismatch' else None
            except (OSError, RuntimeError, ValueError):
                self.sequence_revisions[key] = None
        return self.sequence_revisions[key]

    def mcp_revision(self, dependency) -> tuple[int, int] | None:
        if self.mcp_current is None:
            return None
        if self.mcp_revisions is None:
            self.mcp_revisions = {}
        key = (dependency.ref_id, dependency.version, dependency.resource_sha256)
        if key not in self.mcp_revisions:
            if len(self.mcp_revisions) >= 8:
                return None
            try:
                value = self.mcp_current(*key)
                self.mcp_revisions[key] = value if (type(value) is tuple and len(value) == 2
                    and all(type(part) is int and 0 <= part <= 2**53 - 1 for part in value)) else None
            except (OSError, RuntimeError, ValueError):
                self.mcp_revisions[key] = None
        return self.mcp_revisions[key]

    def channel_version(self, ref_id: str) -> str | None:
        if not self.checked_channels:
            self.checked_channels = True
            try:
                identity_epoch, worker_generation, generation, self.channels = self.read_channels()
                self.channel_generation = (identity_epoch, worker_generation, generation)
            except (OSError, RuntimeError, ValueError):
                pass  # A connector outage cannot withdraw unrelated contributions.
        return None if self.channels is None else self.channels.get(ref_id)

    def upgrade_stamp(self):
        return (dict(self.mcp_revisions or {}), dict(self.sequence_revisions or {}), self.channel_generation,
                None if self.channels is None else dict(self.channels), deepcopy(self.components))

    def refresh(self):
        self.checked_channels, self.channels, self.channel_generation = False, None, None
        self.checked_components, self.components = False, None
        self.mcp_revisions = self.sequence_revisions = None

    def component(self, ref_id: str) -> dict | None:
        if not self.checked_components:
            self.checked_components = True
            try:
                result = None if self.component_request is None else self.component_request("catalog", {})
                if (type(result) is dict and set(result) == {"components"} and
                        type(result["components"]) is dict and len(result["components"]) <= 16):
                    self.components = result["components"]
            except (OSError, RuntimeError, ValueError):
                pass
        if self.components is None:
            return None
        value = self.components.get(ref_id)
        if (type(value) is dict and set(value) == {"version", "surfaces", "generation", "available"}
                and type(value["version"]) is str and type(value["available"]) is bool
                and (value["generation"] is None and not value["available"] or
                     type(value["generation"]) is int and 0 <= value["generation"] <= 9_007_199_254_740_991)
                and type(value["surfaces"]) is list and len(value["surfaces"]) <= 16
                and all(type(item) is str for item in value["surfaces"])):
            return value
        return None


def _effective(reason: str | None) -> dict:
    return {"effective_state": "available" if reason is None else (
                "disabled" if reason == "plugin_not_enabled" else
                "failed" if reason == "plugin_object_unavailable" else "blocked"),
            "effective_reason": reason}


def _extension_requirements(package: PluginPackage) -> dict:
    manifest = package.manifest
    return {"extension_api_version": manifest.extension_api_version,
            "data_schema_version": manifest.data_schema_version,
            "compatible_host_versions": list(manifest.compatible_host_versions),
            "requested_features": list(manifest.requested_features),
            "dependencies": [item.model_dump(mode="json") for item in manifest.dependencies],
            **({"lifecycle": [item.model_dump(mode="json") for item in manifest.lifecycle]} if manifest.lifecycle else {})}


def _declared_pages(package: PluginPackage) -> tuple[dict, ...]:
    manifest = package.manifest
    if manifest.pages:
        return tuple({"page_id": page.page_id, "slot": page.slot, "name": page.display_name,
                      "required_features": list(page.required_features),
                      "dependency_ids": list(page.dependency_ids),
                      "presentation_kind": page.presentation.kind,
                      **({"component_id": page.presentation.component_id} if page.presentation.kind == "component" else {})}
                     for page in manifest.pages)
    if manifest.page is not None or manifest.interactive_page is not None:
        return ({"page_id": "legacy", "slot": "workbench_plugin", "name": manifest.display_name,
                 "required_features": [], "dependency_ids": [],
                 "presentation_kind": "legacy_html" if manifest.page is not None else "declarative"},)
    return ()


def _preview_plugin(package: PluginPackage) -> dict:
    projection = PluginEntry.from_package(package).projection()
    if package.manifest.extension_api_version is not None:
        projection.update(_extension_requirements(package))
        projection.update(_effective("plugin_not_enabled"))
        projection["pages"] = [{**page, **_effective("plugin_not_enabled")}
                               for page in _declared_pages(package)]
    return projection


@dataclass(frozen=True, slots=True)
class _Preview:
    actor: FrameworkActor
    request_id: str
    preview_id: str | None
    package: PluginPackage | None
    revision: int
    expires: float
    repository: tuple[str, str] | None = None
    builtin: bool = False

    def projection(self) -> dict:
        if self.repository is not None:
            assert self.package is not None
            pending_id, zip_sha256 = self.repository
            return {"request_id": self.request_id, "candidate_id": self.preview_id, "revision": self.revision,
                    "status": "review_required", "pending_id": pending_id, "zip_sha256": zip_sha256,
                    "plugin": {**_preview_plugin(self.package), "install_source": "reviewed_archive"},
                    "members": [{"path": name, "sha256": sha256(content).hexdigest(), "size_bytes": len(content)}
                                for name, content in sorted(self.package.files.items())]}
        return {"request_id": self.request_id, "preview_id": self.preview_id, "revision": self.revision,
                "status": "selected" if self.package is not None else "cancelled",
                "plugin": None if self.package is None else {
                    **_preview_plugin(self.package), "install_source": self.local_source},
                }

    @property
    def local_source(self):
        return "built_in" if self.builtin else "local_directory"


class PluginConversationPort:
    """Authorize storage, selection and scope against the same root conversation."""

    def __init__(self, owner: ConversationFramework, root: Path, *, select_directory: Callable[[], Path | None] | None):
        self._owner = owner
        self._catalog = PluginCatalog(root)
        self._data_directories = PluginDataDirectories(self._catalog, guard=owner._guard, resolve_actor=owner._actor)
        self._pages = InteractivePluginPages(owner, self._catalog, resolve_page=self._interactive_page,
                                             version_stamp=self._page_activation_stamp)
        self._select_directory = select_directory
        self._previews: OrderedDict[str, _Preview] = OrderedDict()
        self._selecting = False
        self._upgrade_confirmation: Callable[[dict], bool] | None = None
        self._upgrade_confirming = False
        self._host_version: str | None = None
        self._native_requirements: ContextVar[_NativeRequirements | None] = ContextVar("plugin_native_requirements", default=None)
        self._admitted_material: WeakSet[_AdmittedPluginMaterial] = WeakSet()
        self._admitted_task_material: WeakSet[_AdmittedTaskPluginMaterial] = WeakSet()
        self.mcp = None
        self.mcp_legacy_read_only = False
        self.repository = PluginRepositoryArchiveReceiver(owner, self)

    def attach_upgrade_confirmation(self, confirm: Callable[[dict], bool] | None) -> None:
        '''Attach a trusted outer-host modal, never a renderer consent source.'''
        if confirm is not None and not callable(confirm):
            raise TypeError('upgrade confirmation must be callable')
        with self._owner._guard:
            self._upgrade_confirmation = confirm

    @contextmanager
    def native_requirements(self, host_version: str | None, read_channels: Callable[[], tuple[int, int, int, Mapping[str, str]]],
                            component_request=None, mcp_current=None, sequence_current=None):
        # The desktop puts its own compiled version in the private envelope;
        # renderer arguments and plugin manifests cannot set it.
        if host_version is not None:
            self.note_host_version(host_version)
        token = self._native_requirements.set(_NativeRequirements(read_channels, component_request, mcp_current, sequence_current))
        try:
            yield
        finally:
            self._native_requirements.reset(token)

    def note_host_version(self, version: str) -> None:
        with self._owner._guard:
            if self._host_version not in (None, version):
                raise FrameworkError("plugin_compatibility_unverified")
            self._host_version = version

    def attach_mcp(self, root, *, select_program, confirm, read_only=False):
        from core.yichen_llm_workbench.v2.plugins.mcp_registry import PluginMCPRegistry

        self.mcp_legacy_read_only = read_only
        self.mcp = PluginMCPRegistry(self._owner, root, select_program=select_program, confirm=confirm,
            load_package=self._mcp_package, current_package=self._mcp_current_package, read_only=read_only)

    def _mcp_package(self, actor, plugin_id, package_digest):
        row = self._state(actor).entries.get(plugin_id)
        if row is None or row.package_digest != package_digest:
            raise FrameworkError("plugin_revision_conflict")
        return self._catalog.package(row)

    def _mcp_current_package(self, workspace_id, subject_id, plugin_id, package_digest, enabled):
        actor = self._owner._resolve_bound_actor(subject_id, workspace_id)
        if actor is None or not actor.core_admin:
            return False
        state = self._state(actor)
        row = state.entries.get(plugin_id)
        if row is None or row.package_digest != package_digest or (enabled and not row.enabled):
            return False
        if not enabled:
            # Registration management is not permission to execute.
            return True
        try:
            package = self._catalog.package(row)
            if package.manifest.extension_api_version is None:
                return True
            return self._package_reason(actor, state, row, package,
                (row.plugin_id,), [_MAX_DEPENDENCY_CHECKS]) is None
        except (PluginPackageError, FrameworkError):
            return False

    def _dependency_reason(self, actor, state, dependency, trail, remaining):
        # No declaration manufactures registrations in another domain owner.
        evidence = self._native_requirements.get()
        if dependency.kind == "mcp":
            from .sequence_effect_lease import MCP_DESCRIPTOR_REF

            if (not self._owner._feature(actor, "tool.execute")
                    or (not actor.core_admin and MCP_DESCRIPTOR_REF not in actor.tool_refs)):
                return "plugin_access_denied"
            if dependency.resource_sha256 is None or evidence is None or evidence.mcp_revision(dependency) is None:
                return "plugin_dependency_mcp_owner_unavailable"
            return None
        if dependency.kind == "component":
            component = None if evidence is None else evidence.component(dependency.ref_id)
            if component is None:
                return ("plugin_dependency_component_owner_unavailable" if evidence is None or evidence.components is None
                        else "plugin_dependency_missing")
            if not component["available"]:
                return "plugin_dependency_not_enabled"
            if dependency.version not in (None, component["version"]):
                return "plugin_dependency_version_mismatch"
            return None
        if dependency.kind in {'tool_group', 'skill'}:
            if not self._owner._feature(actor, 'tool.execute'):
                return 'plugin_access_denied'
            current = None if evidence is None else evidence.sequence_revision(dependency)
            if current == 'version_mismatch':
                return 'plugin_dependency_version_mismatch'
            return ('plugin_dependency_' + dependency.kind + '_owner_unavailable' if current is None else None)
        if dependency.kind == 'channel':
            # The original connector catalog is local admin metadata, not model channels or a connect grant.
            if not actor.core_admin:
                return 'plugin_access_denied'
            version = None if evidence is None else evidence.channel_version(dependency.ref_id)
            return ('plugin_dependency_channel_owner_unavailable' if evidence is None or evidence.channels is None else
                    'plugin_dependency_missing' if version is None else
                    'plugin_dependency_version_mismatch' if dependency.version not in (None, version) else None)
        if dependency.kind != "plugin":
            return "plugin_dependency_" + dependency.kind + "_owner_unavailable"
        if dependency.ref_id in trail:
            return "plugin_dependency_cycle"
        if remaining[0] <= 0 or len(trail) >= MAX_PLUGINS:
            return "plugin_dependency_check_limit"
        remaining[0] -= 1
        target = state.entries.get(dependency.ref_id)
        if target is None:
            return "plugin_dependency_missing"
        if dependency.version is not None and dependency.version != target.version:
            return "plugin_dependency_version_mismatch"
        if not target.enabled:
            return "plugin_dependency_not_enabled"
        try:
            package = self._catalog.package(target)
        except PluginPackageError:
            return "plugin_dependency_unavailable"
        return self._runtime_reason(actor, state, target, package,
            trail=(*trail, target.plugin_id), remaining=remaining)

    def _package_reason(self, actor, state, row, package, trail, remaining):
        if not row.enabled:
            return "plugin_not_enabled"
        if not self._owner._feature(actor, "plugin.use"):
            return "plugin_access_denied"
        manifest = package.manifest
        if manifest.extension_api_version is None:
            return None
        if manifest.compatible_host_versions:
            if self._host_version is None:
                return "plugin_compatibility_unverified"
            if self._host_version not in manifest.compatible_host_versions:
                return "plugin_compatibility_incompatible"
        if manifest.data_schema_version != 1:
            return "plugin_data_schema_unsupported"
        if any(not self._owner._feature(actor, feature) for feature in manifest.requested_features):
            return "plugin_access_denied"
        linked = {ref for page in manifest.pages for ref in page.dependency_ids}
        for dependency in manifest.dependencies:
            if dependency.dependency_id not in linked:
                reason = self._dependency_reason(actor, state, dependency, trail, remaining)
                if reason is not None:
                    return reason
        return None

    def _page_requirements_reason(self, actor, state, package, page, trail, remaining):
        if page.slot in {"external_channel_control", "plugin_settings"} and not actor.core_admin:
            return "plugin_access_denied"
        if (not self._owner._feature(actor, "plugin.read") or any(
                not self._owner._feature(actor, feature) for feature in page.required_features)):
            return "plugin_access_denied"
        if page.presentation.kind == "component":
            evidence = self._native_requirements.get()
            component = None if evidence is None else evidence.component(page.presentation.component_id)
            if component is None:
                return "plugin_component_adapter_unavailable"
            if not component["available"]:
                return "plugin_dependency_not_enabled"
            if page.presentation.surface_id not in component["surfaces"]:
                return "plugin_component_adapter_unavailable"
        elif page.page_id not in package.page_definitions:
            return "plugin_interactive_page_unavailable"
        dependencies = {item.dependency_id: item for item in package.manifest.dependencies}
        for ref in page.dependency_ids:
            reason = self._dependency_reason(actor, state, dependencies[ref], trail, remaining)
            if reason is not None:
                return reason
        return None

    def _page_reason(self, actor, state, row, package, page_id):
        trail, remaining = (row.plugin_id,), [_MAX_DEPENDENCY_CHECKS]
        reason = self._package_reason(actor, state, row, package, trail, remaining)
        if reason is not None:
            return reason
        if page_id == "legacy":
            if not self._owner._feature(actor, "plugin.read"):
                return "plugin_access_denied"
            if (package.manifest.interactive_page is None or package.interactive_page is None
                    or "legacy" not in package.page_definitions):
                return "plugin_interactive_page_unavailable"
            return None
        page = next((item for item in package.manifest.pages if item.page_id == page_id), None)
        if page is None:
            return "plugin_interactive_page_unavailable"
        if page.presentation.kind == "component" and not row.has_component_projection:
            return "plugin_component_adapter_unavailable"
        return self._page_requirements_reason(actor, state, package, page, trail, remaining)

    def _runtime_reason(self, actor, state, row, package, *, trail=None, remaining=None):
        trail = (row.plugin_id,) if trail is None else trail
        remaining = [_MAX_DEPENDENCY_CHECKS] if remaining is None else remaining
        reason = self._package_reason(actor, state, row, package, trail, remaining)
        if reason is not None or package.manifest.extension_api_version is None:
            return reason
        # Page-linked dependencies do not withdraw independent existing local
        # material. Task-only declarations still need their actual runtime owner.
        if row.skill_count or row.conversation_contribution_count:
            return None
        if package.manifest.lifecycle:
            try:
                actual_refs = frozenset(self._owner._visible_refs(actor, tool=True))
            except (OSError, RuntimeError, ValueError):
                actual_refs = frozenset()
            if has_runtime_hooks(package.manifest.lifecycle, actual_refs):
                return None
        first_reason = "plugin_owner_admission_required"
        if self.mcp_legacy_read_only and row.mcp_count:
            first_reason = "plugin_dependency_mcp_owner_unavailable"
        if package.manifest.page is not None or package.interactive_page is not None:
            if self._owner._feature(actor, "plugin.read"):
                return None
            first_reason = "plugin_access_denied"
        for page in package.manifest.pages:
            reason = ("plugin_component_adapter_unavailable"
                      if page.presentation.kind == "component" and not row.has_component_projection
                      else self._page_requirements_reason(actor, state, package, page, trail, remaining))
            if reason is None:
                return None
            if first_reason == "plugin_owner_admission_required":
                first_reason = reason
        # Only the existing MCP registry can approve legacy mcp_configs. New
        # dependency/contribution declarations never take this registration path.
        if self.mcp is not None and row.mcp_count:
            try:
                if (self._owner._feature(actor, "tool.execute") and self.mcp.has_registration(
                        actor, row.plugin_id, row.package_digest)):
                    return None
            except (FrameworkError, OSError, ValueError, RuntimeError):
                pass
        return first_reason

    def _interactive_page(self, actor, state, row, page_id) -> tuple[str, PluginPageDefinition]:
        if self._owner._actor() != actor:
            raise FrameworkError("plugin_access_denied")
        package = self._catalog.package(row)
        reason = self._page_reason(actor, state, row, package, page_id)
        if reason is not None:
            raise FrameworkError(reason)
        if page_id == "legacy":
            actual_id = "legacy"
        else:
            declaration = next((item for item in package.manifest.pages if item.page_id == page_id), None)
            if declaration is None:
                raise FrameworkError("plugin_interactive_page_unavailable")
            actual_id = declaration.page_id
        page = package.page_definitions.get(actual_id)
        if page is None:
            raise FrameworkError("plugin_interactive_page_unavailable")
        return actual_id, page

    def _page_activation_stamp(self, state, row, page_id, *, runtime_only=False):
        # Permission remains live-checked separately. This stamp makes an old
        # handle non-revivable even if a dependency is disabled and re-enabled
        # between two operations against the handle.
        seen = {}
        channel_generation = None
        component_generations = {}
        sequence_dependencies = {}
        todo = [(row, page_id)]
        while todo:
            target, exact_page = todo.pop()
            if target.plugin_id in seen:
                continue
            seen[target.plugin_id] = (target.package_digest, target.activation_id, target.enabled)
            try:
                package = self._catalog.package(target)
            except PluginPackageError:
                continue  # Only the live requirement resolver grants availability.
            linked = {key for page in package.manifest.pages for key in page.dependency_ids}
            visible = (() if runtime_only else linked if exact_page is None else {key for page in package.manifest.pages
                       if page.page_id == exact_page for key in page.dependency_ids})
            for dependency in package.manifest.dependencies:
                if dependency.dependency_id in linked and dependency.dependency_id not in visible:
                    continue
                if dependency.kind == "channel":
                    current = self._native_requirements.get()
                    if current is not None:
                        current.channel_version(dependency.ref_id)
                        channel_generation = current.channel_generation
                if dependency.kind == "component":
                    evidence = self._native_requirements.get()
                    observed = None if evidence is None else evidence.component(dependency.ref_id)
                    component_generations[dependency.ref_id] = (None if observed is None else
                        (observed["version"], observed["generation"], observed["available"]))
                if dependency.kind in {'mcp', 'tool_group', 'skill'}:
                    evidence = self._native_requirements.get()
                    if dependency.kind == 'mcp':
                        current = (None if evidence is None or dependency.resource_sha256 is None else evidence.mcp_revision(dependency))
                        definition = (dependency.ref_id, dependency.version, dependency.resource_sha256)
                    else:
                        current = None if evidence is None else evidence.sequence_revision(dependency)
                        definition = (dependency.kind, dependency.ref_id, dependency.version)
                    sequence_dependencies[f"{target.plugin_id}:{dependency.dependency_id}"] = (*definition, current)
                if dependency.kind == "plugin":
                    entry = state.entries.get(dependency.ref_id)
                    if entry is not None:
                        todo.append((entry, None))
        data = [seen, channel_generation, component_generations]
        if sequence_dependencies:
            data.append(sequence_dependencies)
        return digest(data)

    def _projection(self, actor, row, *, state=None):
        projection = row.projection()
        if self.mcp_legacy_read_only and row.mcp_count:
            projection["mcp_state"] = "unavailable"
        elif self.mcp is not None and row.mcp_count and actor.core_admin:
            try:
                if self.mcp.has_registration(actor, row.plugin_id, row.package_digest):
                    projection["mcp_state"] = "approved"
            except (FrameworkError, OSError, ValueError, RuntimeError):
                projection["mcp_state"] = "unavailable"
        try:
            package = self._catalog.package(row)
        except PluginPackageError as error:
            # A damaged optional package must not suppress unrelated rows.
            projection.update(_effective(error.code))
            return projection
        if package.manifest.extension_api_version is None:
            return projection
        state = self._state(actor) if state is None else state
        projection.update(_extension_requirements(package))
        projection.update(_effective(self._runtime_reason(actor, state, row, package)))
        pages = []
        for declaration in _declared_pages(package):
            if declaration["slot"] in {"external_channel_control", "plugin_settings"} and not actor.core_admin:
                continue
            if declaration["presentation_kind"] == "legacy_html":
                reason = self._package_reason(actor, state, row, package,
                    (row.plugin_id,), [_MAX_DEPENDENCY_CHECKS])
                if reason is None and not self._owner._feature(actor, "plugin.read"):
                    reason = "plugin_access_denied"
            else:
                reason = self._page_reason(actor, state, row, package, declaration["page_id"])
            pages.append({**declaration, **_effective(reason)})
        projection["pages"] = pages
        return projection

    def _state(self, actor: FrameworkActor):
        self._owner._open()
        state = self._catalog.state
        if state.workspace_id not in {None, actor.workspace_id}:
            raise FrameworkError("plugin_workspace_denied")
        return state

    def dispatch(self, operation: str, payload: dict) -> dict:
        try:
            model = PLUGIN_COMMANDS[operation]
            request = parse_mutation(model, payload) if issubclass(model, PluginMutation) else model.model_validate(payload)
        except (KeyError, ValueError) as error:
            if PLUGIN_COMMANDS.get(operation) is PluginInteractiveUpdate:
                raise FrameworkError("plugin_interactive_change_invalid") from error
            raise FrameworkError("request_invalid") from error
        actor = self._owner._actor()
        try:
            if isinstance(request, PluginImportPreview):
                return self._preview(actor, request.request_id)
            if isinstance(request, PluginUpgradeCommit):
                # This operation deliberately owns two guarded phases around a
                # native wait. Do not move it into the guarded _apply path.
                return self._upgrade(actor, operation, request)
            with self._owner._guard:
                if self._owner._actor() != actor:
                    raise FrameworkError("plugin_access_denied")
                state = self._state(actor)
                if isinstance(request, (PluginComponentOpen, PluginComponentClose)):
                    return self._component_projection(actor, state, request)
                if isinstance(request, (PluginInteractiveOpen, PluginInteractiveClose)):
                    return self._pages.dispatch(actor, state, request)
                if isinstance(request, PluginMutationReceiptLookup):
                    return self._mutation_receipt(actor, state, request)
                if isinstance(request, (PluginSelectionRead, PluginSelectionUpdate)):
                    right = "send" if isinstance(request, PluginSelectionUpdate) else "read"
                    if not self._owner._feature(actor, "plugin.use"):
                        raise FrameworkError("plugin_access_denied")
                    self._owner._session(actor, request.project_id, request.conversation_id, right)
                    if isinstance(request, PluginSelectionRead) and not isinstance(request, PluginSelectionUpdate):
                        return self._selection(state, request.conversation_id).model_dump(mode="json")
                elif isinstance(request, (PluginList, PluginPage)):
                    if not self._owner._feature(actor, "plugin.read"):
                        raise FrameworkError("plugin_access_denied")
                    if isinstance(request, PluginList):
                        plugins = [self._projection(actor, row, state=state)
                                   for row in sorted(state.entries.values(), key=lambda row: row.plugin_id)
                                   if actor.core_admin or row.enabled]
                        native_management = actor.core_admin and self._native_requirements.get() is not None
                        if native_management and OFFICIAL_CLI_PLUGIN_ID not in state.entries:
                            plugins.insert(0, _OFFICIAL_CLI_ENTRY.projection())
                        if self._owner._actor() != actor:
                            raise FrameworkError("plugin_access_denied")
                        return {"revision": state.revision, "can_manage": actor.core_admin,
                            "cleanup_pending": bool(state.garbage),
                            "plugins": plugins,
                            **({"can_create_generic": True} if native_management else {})}
                    row = state.entries.get(request.plugin_id)
                    if row is None or (not actor.core_admin and not row.enabled):
                        raise FrameworkError("plugin_not_found")
                    if row.package_digest != request.expected_digest:
                        raise FrameworkError("plugin_revision_conflict")
                    package = self._catalog.package(row)
                    reason = self._package_reason(actor, state, row, package,
                        (row.plugin_id,), [_MAX_DEPENDENCY_CHECKS])
                    if reason is not None:
                        raise FrameworkError(reason)
                    if package.manifest.page is None:
                        raise FrameworkError("plugin_page_unavailable")
                elif not actor.core_admin:
                    raise FrameworkError("plugin_access_denied")
                if not isinstance(request, PluginPage):
                    return self._apply(actor, state, operation, request)
            # Project captured bytes outside the authority lock; no new reads or
            # mutation, and the response stays bound to the requested digest.
            content = project_page(package)
            with self._owner._guard:
                current_state = self._state(actor)
                current = current_state.entries.get(row.plugin_id)
                if self._owner._actor() != actor or current != row:
                    raise FrameworkError("plugin_revision_conflict")
                if not self._owner._feature(actor, "plugin.read"):
                    raise FrameworkError("plugin_access_denied")
                reason = self._package_reason(actor, current_state, current, package,
                    (row.plugin_id,), [_MAX_DEPENDENCY_CHECKS])
                if reason is not None:
                    raise FrameworkError(reason)
            return {"plugin_id": row.plugin_id, "package_digest": row.package_digest, "content": content}
        except PluginPackageError as error:
            raise FrameworkError(error.code) from error

    def _component_projection(self, actor, state, request):
        native = self._native_requirements.get()
        if native is None or native.component_request is None:
            raise FrameworkError("plugin_component_adapter_unavailable")
        if isinstance(request, PluginComponentClose):
            return native.component_request("close", {"projection_id": request.projection_id})
        entry = state.entries.get(request.plugin_id)
        if entry is None or entry.package_digest != request.expected_digest or entry.installation_id is None:
            raise FrameworkError("plugin_revision_conflict")
        package = self._catalog.package(entry)
        page = next((item for item in package.manifest.pages if item.page_id == request.page_id), None)
        if page is None or page.presentation.kind != "component":
            raise FrameworkError("plugin_component_adapter_unavailable")
        reason = self._page_reason(actor, state, entry, package, request.page_id)
        if reason is not None:
            raise FrameworkError(reason)
        payload = {"plugin_id": entry.plugin_id, "installation_id": entry.installation_id,
                   "package_digest": entry.package_digest, "activation_id": entry.activation_id,
                   "dependency_stamp": self._page_activation_stamp(state, entry, page.page_id),
                   "page_id": page.page_id, "component_id": page.presentation.component_id,
                   "surface_id": page.presentation.surface_id, "requested_instance": request.component_instance_id}
        if isinstance(request, PluginComponentCheck):
            return native.component_request("check", {"projection_id": request.projection_id, "mapping": payload,
                                                        "issue_proof": request.issue_proof})
        return native.component_request("open", payload)

    def task_plugin_snapshot(self, actor, link):
        with self._owner._guard:
            if self._owner._actor() != actor:
                return None
            state = self._state(actor)
            row = state.entries.get(link["plugin_id"])
            if (row is None or row.installation_id != link["installation_id"]
                    or row.package_digest != link["package_digest"] or row.activation_id != link["activation_id"]):
                return None
            package = self._catalog.package(row)
            page = next((item for item in package.manifest.pages if item.page_id == link["page_id"]), None)
            if (page is None or page.presentation.kind != "component" or
                    (page.presentation.component_id, page.presentation.surface_id) != (link["component_id"], link["surface_id"])):
                return None
            if self._page_reason(actor, state, row, package, page.page_id) is not None:
                return None
            stamp = self._page_activation_stamp(state, row, page.page_id)
            if stamp != link["dependency_stamp"]:
                return None
            contributions = PromptContributionSnapshot(package.prompt_materials()).project(
                PromptContributionScope(PromptMode.TASK, AgentRole.GENERAL)).model_data()
            source = PluginSourceSnapshot(row.plugin_id, row.version, row.package_digest,
                digest([self._host_version, stamp]),
                package.manifest.lifecycle)
            return PluginTurnSnapshot((actor.workspace_id, actor.subject_id, link["instance_id"],
                link["projection_id"], actor.permission_revision), AgentRole.GENERAL.value, (source,),
                freeze_records(contributions), ())

    def admit_task_plugin_material(self, actor, link):
        with self._owner._guard:
            if len(self._admitted_task_material) >= 128:
                raise FrameworkError("plugin_catalog_capacity")
            original = self.task_plugin_snapshot(actor, link)
            if original is None:
                raise FrameworkError("plugin_component_task_plan_unavailable")
            row = self._state(actor).entries[link["plugin_id"]]
            retained = {loan.package.digest: loan.package for loan in self._admitted_task_material}
            package = retained.get(row.package_digest)
            if package is None:
                package = self._catalog.package(row)
                retained[package.digest] = package
            if sum(len(data) for package in retained.values() for data in package.files.values()) > 64 * 1024 * 1024:
                raise FrameworkError("plugin_catalog_capacity")
            loan = _AdmittedTaskPluginMaterial(actor, row, package, original, link["page_id"])
            self._admitted_task_material.add(loan)
            return loan

    def current_task_plugin_material(self, loan):
        with self._owner._guard:
            if (type(loan) is not _AdmittedTaskPluginMaterial or loan not in self._admitted_task_material
                    or loan.withdrawn or self._owner._actor() != loan.actor):
                return None
            state = self._state(loan.actor)
            if (not self._versioned_material_current(loan.actor, loan.entry, state.entries.get(loan.entry.plugin_id))
                    or self._page_reason(loan.actor, state, loan.entry, loan.package, loan.page_id) is not None):
                loan.withdrawn = True
                return None
            return loan.snapshot

    def _trim_previews(self) -> None:
        now = monotonic()
        for key, item in tuple(self._previews.items()):
            if item.expires <= now:
                del self._previews[key]

    def _put_preview(self, actor: FrameworkActor, request_id: str, package: PluginPackage | None, *,
                     repository: tuple[str, str] | None = None, builtin: bool = False) -> dict:
        if package is not None and package.manifest.plugin_id == OFFICIAL_CLI_PLUGIN_ID:
            raise FrameworkError("plugin_exists")
        state = self._state(actor)
        self._trim_previews()
        key = digest([actor.workspace_id, actor.subject_id, request_id,
                      *(() if repository is None else ("repository",)), *(("builtin",) if builtin else ())])
        if previous := self._previews.get(key):
            if previous.actor != actor or previous.repository != repository or previous.builtin != builtin or (None if previous.package is None else previous.package.digest) != (
                    None if package is None else package.digest):
                raise FrameworkError("plugin_request_conflict")
            return previous.projection()
        while len(self._previews) >= _MAX_PREVIEWS:
            self._previews.popitem(last=False)
        preview = _Preview(actor, request_id, None if package is None else uuid4().hex, package,
                           state.revision, monotonic() + _PREVIEW_TTL, repository, builtin)
        self._previews[key] = preview
        return preview.projection()

    def preview_builtin_inspiration(self, request_id: str, manifest_bytes: bytes) -> dict:
        actor = self._owner._actor()
        if not actor.core_admin or not valid_object_id(request_id):
            raise FrameworkError("plugin_access_denied")
        try:
            package = package_from_files({MANIFEST_NAME: manifest_bytes})
        except PluginPackageError as error:
            raise FrameworkError("plugin_import_unavailable") from error
        manifest = package.manifest
        if (manifest.plugin_id != "yichen.inspiration_workbench" or manifest.extension_api_version != 1
                or manifest.data_schema_version != 1 or manifest.compatible_host_versions != (self._host_version,)
                or any((manifest.files, manifest.requested_features, manifest.lifecycle))
                or len(manifest.pages) != 1 or len(manifest.dependencies) != 1):
            raise FrameworkError("plugin_import_unavailable")
        page = manifest.pages[0]
        component = manifest.dependencies[0]
        if (page.page_id != "inspiration" or page.presentation.kind != "component" or page.required_features
                or component.kind != "component" or component.ref_id != page.presentation.component_id
                or page.dependency_ids != (component.dependency_id,)
                or page.presentation.component_id != "yichen.inspiration_generator"
                or page.presentation.surface_id != "yichen.inspiration_generator.surface.main"):
            raise FrameworkError("plugin_import_unavailable")
        with self._owner._guard:
            if self._owner._actor() != actor:
                raise FrameworkError("plugin_access_denied")
            return self._put_preview(actor, request_id, package, builtin=True)

    def _preview(self, actor: FrameworkActor, request_id: str) -> dict:
        key = digest([actor.workspace_id, actor.subject_id, request_id])
        with self._owner._guard:
            self._state(actor)
            if not actor.core_admin or self._select_directory is None:
                raise FrameworkError("plugin_import_unavailable")
            self._trim_previews()
            if previous := self._previews.get(key):
                if previous.actor != actor:
                    raise FrameworkError("plugin_access_denied")
                return previous.projection()
            if self._selecting:
                raise FrameworkError("plugin_import_busy")
            self._selecting = True
        try:
            path = self._select_directory()
            package = None if path is None else load_package(path)
            with self._owner._guard:
                if self._owner._actor() != actor:
                    raise FrameworkError("plugin_access_denied")
                return self._put_preview(actor, request_id, package)
        finally:
            with self._owner._guard:
                self._selecting = False

    def preview_repository_package(self, request_id: str, package: PluginPackage, *,
                                   pending_id: str, zip_sha256: str) -> dict:
        """Inspect captured bytes; warehouse review is not local-picker approval."""
        actor = self._owner._actor()
        if not actor.core_admin or not valid_object_id(request_id) or type(package) is not PluginPackage:
            raise FrameworkError("plugin_access_denied")
        try:
            with self._owner._guard:
                if self._owner._actor() != actor:
                    raise FrameworkError("plugin_access_denied")
                return self._put_preview(actor, request_id, package, repository=(pending_id, zip_sha256))
        except PluginPackageError as error:
            raise FrameworkError(error.code) from error

    def commit_repository_package(self, *, delivery_id, review_id, pending_id, zip_sha256, candidate_id,
                                  binding_sha256, package_digest, members):
        """Private, authenticated desktop broker only; no UI commit can take this path."""
        actor = self._owner._actor()
        if not actor.core_admin:
            raise FrameworkError("plugin_access_denied")
        key = digest([actor.workspace_id, actor.subject_id, "repository-delivery", delivery_id])
        request_sha = digest([review_id, pending_id, zip_sha256, binding_sha256, package_digest, members])
        with self._owner._guard:
            state = self._state(actor)
            if prior := state.receipts.get(key):
                if prior.request_sha256 != request_sha:
                    raise FrameworkError("plugin_repository_delivery_conflict")
                return deepcopy(prior.response)
            self._trim_previews()
            preview = next((item for item in self._previews.values() if item.preview_id == candidate_id
                and item.actor == actor and item.repository == (pending_id, zip_sha256)), None)
            package = None if preview is None else preview.package
            if package is None or package.digest != package_digest or preview.projection()["members"] != members:
                raise FrameworkError("plugin_repository_capture_unavailable")
            binding = {"pending_id": pending_id, "package_kind": "conversation_plugin", "package_id": package.manifest.plugin_id,
                "version": package.manifest.version, "zip_sha256": zip_sha256, "owner_content_sha256": package_digest,
                "handbook_ref": "handbooks/conversation_plugin_install.md", "members": members}
            # Rust transport uses sorted-key JSON for the same bounded binding.
            if sha256(json.dumps(binding, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode()).hexdigest() != binding_sha256:
                raise FrameworkError("plugin_repository_integrity_mismatch")
            entry = PluginEntry.from_package(package, installation_id=uuid4().hex)
            entry = entry.model_copy(update={"install_source": "reviewed_archive", "activation_id": uuid4().hex})
            if entry.plugin_id in state.entries or package.digest in state.garbage:
                raise FrameworkError("plugin_repository_delivery_conflict")
            if len(state.entries) >= MAX_PLUGINS or len(state.receipts) >= MAX_RECEIPTS:
                raise FrameworkError("plugin_catalog_capacity")
            self._catalog.publish_package(package)
            receipt = {"delivery_id": delivery_id, "package_kind": "conversation_plugin", "package_id": entry.plugin_id,
                       "version": entry.version, "owner_content_sha256": package_digest,
                       "owner_record_ref": entry.plugin_id, "active": False}
            self._catalog.commit(workspace_id=actor.workspace_id, revision=state.revision + 1,
                entries={**state.entries, entry.plugin_id: entry}, receipts={**state.receipts,
                    key: PluginReceipt(request_sha256=request_sha, response=receipt)})
            return receipt

    def repository_delivery_receipt(self, delivery_id: str):
        actor = self._owner._actor()
        if not actor.core_admin:
            raise FrameworkError("plugin_access_denied")
        with self._owner._guard:
            key = digest([actor.workspace_id, actor.subject_id, "repository-delivery", delivery_id])
            row = self._state(actor).receipts.get(key)
            return {"receipt": None if row is None else deepcopy(row.response)}

    @staticmethod
    def _selection(state, conversation_id: str) -> PluginSelection:
        return state.selections.get(conversation_id, PluginSelection())

    @staticmethod
    def _unselect(state, plugin_id: str) -> dict:
        return {uid: PluginSelection(revision=selected.revision + 1,
                    plugin_ids=tuple(key for key in selected.plugin_ids if key != plugin_id))
                if plugin_id in selected.plugin_ids else selected for uid, selected in state.selections.items()}

    @staticmethod
    def _mutation_binding(actor, operation, request):
        return digest([actor.workspace_id, actor.subject_id, request.mutation_id]), digest([operation, request.model_dump(mode="json")])

    def _mutation_receipt(self, actor, state, lookup: PluginMutationReceiptLookup) -> dict:
        try:
            model = PluginGenericCreate if lookup.operation == "create.generic" else PLUGIN_MUTATIONS[lookup.operation]
            request = parse_mutation(model, lookup.request)
        except ValueError as error:
            raise FrameworkError("request_invalid") from error
        if isinstance(request, PluginSelectionUpdate):
            if not self._owner._feature(actor, "plugin.use"):
                raise FrameworkError("plugin_access_denied")
            self._owner._session(actor, request.project_id, request.conversation_id, "read")
        elif not actor.core_admin:
            raise FrameworkError("plugin_access_denied")
        key, request_hash = self._mutation_binding(actor, PREFIX + "plugin." + lookup.operation, request)
        prior = state.receipts.get(key)
        if prior is None:
            return {"status": "unknown"}
        if prior.request_sha256 != request_hash:
            raise FrameworkError("plugin_mutation_conflict")
        return {"status": "committed"}

    def create_generic(self, payload: dict) -> dict:
        """Create the native owner's own inert, dependency-free installation."""
        try:
            request = PluginGenericCreate.model_validate(payload)
            name = request.display_name.strip()
            if not name or any(ord(char) < 32 or 127 <= ord(char) <= 159 for char in name):
                raise ValueError("invalid plugin name")
            name.encode("utf-8")
        except ValueError as error:
            raise FrameworkError("plugin_generic_name_invalid") from error
        actor = self._owner._actor()
        with self._owner._guard:
            if (not actor.core_admin or self._owner._actor() is not actor
                    or self._native_requirements.get() is None):
                raise FrameworkError("plugin_access_denied")
            try:
                return self._apply(actor, self._state(actor), PLUGIN_GENERIC_CREATE, request)
            except PluginPackageError as error:
                raise FrameworkError(error.code) from error

    def _upgrade_actor(self, actor: FrameworkActor) -> None:
        if not actor.core_admin or self._owner._actor() != actor:
            raise FrameworkError('plugin_access_denied')

    @staticmethod
    def _upgrade_requirements(package: PluginPackage) -> set[str]:
        '''Scope-labelled confirmation strings, not stored permission grants.'''
        manifest = package.manifest
        result = {'feature:' + feature for feature in manifest.requested_features}
        result.update('page:' + page.page_id + ':feature:' + feature
                      for page in manifest.pages for feature in page.required_features)
        for page_id, definition in package.page_definitions.items():
            if definition.model_dump(mode='json').get('allow_conversation_context', False):
                result.add('page:' + page_id + ':conversation_context')
        for kind, paths in (('tool_package', manifest.tool_packages), ('mcp', manifest.mcp_configs)):
            for path in paths:
                result.add('capability:' + kind + ':' + path + ':' + sha256(package.files[path]).hexdigest())
        result.update('sequence:mcp:' + dependency.ref_id + ':' + dependency.version + ':' + dependency.resource_sha256
                      for dependency in manifest.dependencies if dependency.resource_sha256 is not None)
        result.update('dependency:' + dependency.kind + ':' + dependency.ref_id + ':' + (dependency.version or '*')
                      for dependency in manifest.dependencies if dependency.kind in {'tool_group', 'skill', 'channel'})
        result.update('hook:' + hook.hook_id + ':' + hook.phase + ':' +
                      sha256(canonical(hook.model_dump(mode="json"))).hexdigest() for hook in manifest.lifecycle)
        if len(result) > 1024 or any(len(item.encode('utf-8')) > 512 for item in result):
            raise FrameworkError('plugin_upgrade_confirmation_too_large')
        return result

    def _prepare_upgrade(self, actor, request, generation):
        self._upgrade_actor(actor)
        state = self._state(actor)
        if request.expected_revision != state.revision:
            raise FrameworkError('plugin_revision_conflict')
        if len(state.receipts) >= MAX_RECEIPTS:
            raise FrameworkError('plugin_catalog_capacity')
        self._trim_previews()
        match = next(((key, item) for key, item in self._previews.items()
                      if item.preview_id == request.preview_id and item.actor == actor), None)
        if match is None or match[1].package is None or match[1].revision != request.expected_revision:
            raise FrameworkError('plugin_preview_expired')
        preview_key, preview = match
        if preview.repository is not None:
            # Repository review proves bytes only and remains install-only.
            raise FrameworkError('plugin_upgrade_local_capture_required')
        # Revalidate the captured bytes, never re-read the selected directory.
        package = package_from_files(preview.package.files)
        if package.digest != preview.package.digest:
            raise FrameworkError('plugin_preview_expired')
        previous = state.entries.get(package.manifest.plugin_id)
        if previous is None:
            raise FrameworkError('plugin_not_found')
        if previous.package_digest != request.expected_digest:
            raise FrameworkError('plugin_revision_conflict')
        if previous.package_digest == package.digest:
            raise FrameworkError('plugin_upgrade_unchanged')
        if package.digest in state.garbage:
            raise FrameworkError('plugin_cleanup_pending')
        if len(previous.upgrade_lineage) >= MAX_UPGRADE_LINEAGE:
            raise FrameworkError('plugin_catalog_capacity')
        old_package = self._catalog.package(previous)
        manifest = package.manifest
        if old_package.manifest.data_schema_version != 1 or manifest.data_schema_version != 1:
            raise FrameworkError('plugin_data_schema_unsupported')
        if manifest.mcp_configs:
            # The supplied MCP interface is digest-bound, not installation-bound.
            # It supplies no transactional, all-subject fresh-admission/reset
            # hook. Do not accidentally revive an approval on a digest revisit.
            raise FrameworkError('plugin_upgrade_mcp_admission_unavailable')

        old_features = self._upgrade_requirements(old_package)
        new_features = self._upgrade_requirements(package)
        added = new_features - old_features
        entry = PluginEntry.from_package(package, installation_id=generation)
        # Tool packages are inert owner-required declarations. There is no
        # supplied admission transfer hook for their new package registration.
        renew_admission = bool(added or manifest.tool_packages or
                               any(item.kind == "mcp" for item in manifest.dependencies))
        enabled = previous.enabled and not renew_admission
        admitted = entry.model_copy(update={'enabled': True})
        admission_state = state.model_copy(update={'entries': {**state.entries, entry.plugin_id: admitted}})
        remaining = [_MAX_DEPENDENCY_CHECKS]
        trail = (entry.plugin_id,)
        reason = self._package_reason(actor, admission_state, admitted, package, trail, remaining)
        if reason is not None:
            raise FrameworkError(reason)
        required = set(manifest.requested_features)
        required.update(feature for page in manifest.pages for feature in page.required_features)
        if any(not self._owner._feature(actor, feature) for feature in required):
            raise FrameworkError('plugin_access_denied')
        # Include page-scoped dependencies: none may be silently ignored during
        # an upgrade merely because that page has not been opened yet.
        for page in manifest.pages:
            reason = self._page_requirements_reason(actor, admission_state, package, page, trail, remaining)
            if reason is not None:
                raise FrameworkError(reason)
        # Reverse dependencies use live exact-version checks. Their own state
        # may become blocked, but an unrelated damaged package must not veto an
        # otherwise valid local upgrade.

        link = PluginUpgradeLink(
            plugin_id=entry.plugin_id, workspace_id=actor.workspace_id, approved_subject_id=actor.subject_id,
            expected_revision=state.revision, previous_version=previous.version,
            previous_digest=previous.package_digest, previous_installation_id=previous.installation_id,
            next_version=entry.version, next_digest=entry.package_digest, next_installation_id=entry.installation_id)
        entry = PluginEntry.model_validate({**entry.model_dump(mode='python'), 'enabled': enabled,
                                           'install_source': preview.local_source,
                                           'activation_id': generation,
                                           'upgrade_lineage': (*previous.upgrade_lineage, link)})
        details = {
            'plugin_id': entry.plugin_id, 'display_name': entry.display_name,
            'previous_version': previous.version, 'previous_digest': previous.package_digest,
            'next_version': entry.version, 'next_digest': entry.package_digest,
            'added_features': sorted(added), 'retained_features': sorted(old_features & new_features),
            'removed_features': sorted(old_features - new_features), 'expected_revision': state.revision,
        }
        if (any(len(value.encode('utf-8')) > 512 for value in details.values() if isinstance(value, str))
                or len(json.dumps(details, ensure_ascii=False, separators=(',', ':')).encode('utf-8')) > 65536):
            raise FrameworkError('plugin_upgrade_confirmation_too_large')
        plan = self._catalog.page_data.prepare_upgrade(
            workspace_id=actor.workspace_id, previous=previous, following=entry,
            previous_package=old_package, following_package=package)
        self._upgrade_actor(actor)
        return state, preview_key, previous, package, entry, details, plan

    def _upgrade(self, actor, operation, request):
        key, request_hash = self._mutation_binding(actor, operation, request)
        with self._owner._guard:
            self._upgrade_actor(actor)
            state = self._state(actor)
            if prior := state.receipts.get(key):
                if prior.request_sha256 != request_hash:
                    raise FrameworkError('plugin_mutation_conflict')
                return deepcopy(prior.response)
            if self._upgrade_confirming:
                raise FrameworkError('plugin_upgrade_busy')
            callback = self._upgrade_confirmation
            if callback is None:
                raise FrameworkError('plugin_upgrade_unavailable')
            generation = uuid4().hex
            prepared = self._prepare_upgrade(actor, request, generation)
            approved_previous, approved_package, approved_details = prepared[2], prepared[3], prepared[5]
            native = self._native_requirements.get()
            approved_requirements = None if native is None else native.upgrade_stamp()
            self._upgrade_confirming = True
        try:
            # No owner guard is held while the outer native host waits. Give it
            # only the fixed bounded projection, never scopes, data, or identity.
            try:
                accepted = callback(deepcopy(approved_details))
            except Exception as error:
                raise FrameworkError('plugin_upgrade_confirmation_failed') from error
            with self._owner._guard:
                self._upgrade_actor(actor)
                if native := self._native_requirements.get():
                    native.refresh()
                state = self._state(actor)
                if prior := state.receipts.get(key):
                    if prior.request_sha256 != request_hash:
                        raise FrameworkError('plugin_mutation_conflict')
                    return deepcopy(prior.response)
                # Revalidate policy, capture, registration, and ALL current data.
                # Data writes during the modal need not change catalog revision.
                state, preview_key, previous, package, entry, details, plan = self._prepare_upgrade(
                    actor, request, generation)
                if (previous != approved_previous or package.digest != approved_package.digest
                        or details != approved_details or self._upgrade_confirmation is not callback
                        or approved_requirements != (None if native is None else native.upgrade_stamp())):
                    raise FrameworkError('plugin_revision_conflict')
                if accepted is not True:
                    raise FrameworkError('plugin_upgrade_cancelled')
                try:
                    self._catalog.page_data.stage_upgrade(plan)
                    self._catalog.publish_package(package)
                except PluginPackageError as error:
                    if error.code == 'plugin_result_unknown':
                        # Staging/object publication may have happened, but no
                        # catalog write or receipt has even been attempted.
                        raise FrameworkError('plugin_upgrade_not_committed') from error
                    raise
                except (OSError, RuntimeError, ValueError) as error:
                    raise FrameworkError('plugin_upgrade_not_committed') from error
                self._upgrade_actor(actor)
                if self._state(actor) is not state:
                    raise FrameworkError('plugin_revision_conflict')
                entries = {**state.entries, entry.plugin_id: entry}
                changes = {'workspace_id': actor.workspace_id, 'entries': entries, 'revision': state.revision + 1}
                if not entry.enabled:
                    changes['selections'] = self._unselect(state, entry.plugin_id)
                result = {'revision': state.revision + 1, 'status': 'upgraded',
                          'plugin': self._projection(actor, entry, state=state.model_copy(update=changes)),
                          'mutation_id': request.mutation_id}
                changes['receipts'] = {**state.receipts, key: PluginReceipt(
                    request_sha256=request_hash, response=deepcopy(result))}
                self._upgrade_actor(actor)
                # The only visibility switch. On an ambiguous write, commit()
                # poisons the catalog until restart. Keep both objects, staged
                # data, and the preview; never attempt rollback or effect replay.
                self._catalog.commit(**changes)
                if not entry.enabled:
                    self._withdraw_material(entry.plugin_id)
                self._pages.revoke(entry.plugin_id)
                self._previews.pop(preview_key, None)
                return result
        finally:
            with self._owner._guard:
                self._upgrade_confirming = False

    def _apply(self, actor, state, operation, request):
        key, request_hash = self._mutation_binding(actor, operation, request)
        if prior := state.receipts.get(key):
            if prior.request_sha256 != request_hash:
                raise FrameworkError("plugin_mutation_conflict")
            return deepcopy(prior.response)
        if len(state.receipts) >= MAX_RECEIPTS:
            raise FrameworkError("plugin_catalog_capacity")
        changes = {"workspace_id": actor.workspace_id}
        consume_preview = None
        if isinstance(request, PluginSelectionUpdate):
            current = self._selection(state, request.conversation_id)
            if request.expected_revision != current.revision:
                raise FrameworkError("plugin_revision_conflict")
            ids = tuple(request.plugin_ids)
            if any(key not in state.entries or not state.entries[key].enabled for key in ids):
                raise FrameworkError("plugin_not_enabled")
            if request.conversation_id not in state.selections and len(state.selections) >= MAX_SELECTIONS:
                raise FrameworkError("plugin_catalog_capacity")
            selected = PluginSelection(revision=current.revision + int(current.plugin_ids != ids), plugin_ids=ids)
            changes["selections"] = {**state.selections, request.conversation_id: selected}
            result = selected.model_dump(mode="json")
        else:
            if request.expected_revision != state.revision:
                raise FrameworkError("plugin_revision_conflict")
            entries = dict(state.entries)
            if isinstance(request, PluginGenericCreate):
                # A failed catalog publication may leave an unclaimed directory;
                # reads/writes still require the exact published installation.
                install_id = digest(["plugin-generic-installation", key, request_hash])[:32]
                plugin_id = "user.local_plugin." + install_id
                if plugin_id in entries:
                    raise FrameworkError("plugin_exists")
                if len(entries) >= MAX_PLUGINS:
                    raise FrameworkError("plugin_catalog_capacity")
                name, page_path = request.display_name.strip(), "home.json"
                package = package_from_files({MANIFEST_NAME: canonical({
                    "schema_id": "yichen.llm_workbench.plugin.v1", "plugin_id": plugin_id,
                    "version": "1", "display_name": name, "files": [page_path], "interactive_page": page_path,
                }), page_path: canonical({
                    "schema_id": "yichen.llm_workbench.plugin-page.v1", "title": name, "collections": [],
                })})
                entry = PluginEntry.from_package(package, installation_id=install_id).model_copy(update={
                    "enabled": True, "activation_id": uuid4().hex,
                })
                if entry.package_digest in state.garbage:
                    raise FrameworkError("plugin_cleanup_pending")
                self._data_directories.provision_pending(actor, entry)
                self._catalog.publish_package(package)
                entries[entry.plugin_id] = entry
                disposition = "created"
            elif isinstance(request, PluginImportCommit):
                self._trim_previews()
                match = next(((key, item) for key, item in self._previews.items()
                              if item.preview_id == request.preview_id and item.actor == actor), None)
                if match is None or match[1].package is None or match[1].revision != request.expected_revision:
                    raise FrameworkError("plugin_preview_expired")
                consume_preview, preview = match
                if preview.repository is not None:
                    raise FrameworkError("plugin_repository_review_required")
                entry = PluginEntry.from_package(preview.package, installation_id=uuid4().hex)
                entry = entry.model_copy(update={"install_source": preview.local_source, "activation_id": uuid4().hex})
                if entry.plugin_id in entries:
                    raise FrameworkError("plugin_exists")
                if len(entries) >= MAX_PLUGINS:
                    raise FrameworkError("plugin_catalog_capacity")
                if entry.package_digest in state.garbage:
                    raise FrameworkError("plugin_cleanup_pending")
                self._catalog.publish_package(preview.package)
                entries[entry.plugin_id] = entry
                disposition = "installed"
            else:
                entry = entries.get(request.plugin_id)
                if entry is None:
                    raise FrameworkError("plugin_not_found")
                if isinstance(request, PluginEnable):
                    if request.enabled:
                        package = self._catalog.package(entry)
                        if (package.manifest.extension_api_version is None and not entry.supports_local_enable
                                and self._projection(actor, entry, state=state)["mcp_state"] != "approved"):
                            raise FrameworkError("plugin_owner_admission_required")
                        # For extensions, enabled is desired state, not a stored
                        # authorization grant. Live eligibility is checked at use.
                    entry = entry.model_copy(update={"enabled": request.enabled,
                        "activation_id": uuid4().hex if request.enabled != entry.enabled else entry.activation_id})
                    entries[entry.plugin_id] = entry
                    disposition = "enabled" if request.enabled else "disabled"
                    if not request.enabled:
                        changes["selections"] = self._unselect(state, entry.plugin_id)
                else:
                    if self.mcp is not None and entry.mcp_count and not self.mcp_legacy_read_only:
                        self.mcp.forget_plugin(actor, entry.plugin_id, entry.package_digest)
                    del entries[entry.plugin_id]
                    changes["selections"] = self._unselect(state, entry.plugin_id)
                    if len(state.garbage) >= MAX_PLUGINS:
                        raise FrameworkError("plugin_cleanup_pending")
                    changes["garbage"] = (*state.garbage, entry.package_digest)
                    disposition = "removed"
            revision = state.revision + int(entries != state.entries)
            changes.update(entries=entries, revision=revision)
            result = {"revision": revision, "status": disposition,
                      "plugin": None if disposition == "removed" else self._projection(actor, entry,
                          state=state.model_copy(update={"entries": entries}))}
        result["mutation_id"] = request.mutation_id
        changes["receipts"] = {**state.receipts, key: PluginReceipt(request_sha256=request_hash, response=result)}
        self._catalog.commit(**changes)
        if isinstance(request, PluginSelectionUpdate):
            for plugin_id in set(current.plugin_ids) - set(ids):
                self._withdraw_material(plugin_id, conversation_id=request.conversation_id)
        if isinstance(request, PluginRemove) or (isinstance(request, PluginEnable) and not request.enabled):
            self._withdraw_material(request.plugin_id)
            self._pages.revoke(request.plugin_id)
        if consume_preview is not None:
            self._previews.pop(consume_preview, None)
        if isinstance(request, PluginRemove):
            try:
                self._catalog.cleanup()
            except PluginPackageError as error:
                if error.code != "plugin_cleanup_pending":
                    raise
        return result

    def forget_deleted_conversations(self, workspace_id: str, conversation_ids: set[str]) -> None:
        """Framework-only cleanup after these exact core conversations are gone."""
        state = self._catalog.state
        if state.workspace_id == workspace_id and not conversation_ids.isdisjoint(state.selections):
            self._catalog.commit(selections={key: value for key, value in state.selections.items() if key not in conversation_ids})

    def _active_packages(self, context: _BindingContext):
        # Retain the binding owner's live identity/grant validation. Frozen turn
        # selections and package snapshots are not continuing authorization.
        self._owner._bound_scope(context, "send")
        return self._active_packages_for_bound_scope(context)

    def _active_packages_for_bound_scope(self, context: _BindingContext):
        if not self._owner._feature(context.actor, "plugin.use"):
            return ()
        state = self._state(context.actor)
        selection = self._selection(state, context.scope.conversation_id)
        packages = []
        for key in selection.plugin_ids:
            row = state.entries.get(key)
            if row is None or not row.enabled:
                continue
            try:
                package = self._catalog.package(row)
                if self._runtime_reason(context.actor, state, row, package) is None:
                    packages.append(package)
            except PluginPackageError:
                # Keep package corruption isolated from other selected material.
                continue
        return tuple(packages)

    def _turn_activation_stamp(self, context: _BindingContext, package: PluginPackage) -> str:
        state = self._state(context.actor)
        row = state.entries[package.manifest.plugin_id]
        return self._page_activation_stamp(state, row, "legacy", runtime_only=True)

    def current_notice_metadata(self, context, kind, payload, notices):
        phase_outcome = (
            {"completed": "succeeded", "failed": "failed"}.get(payload.get("state"))
            if kind == "tool.state" else payload.get("state") if kind == "turn.state" else None
        )
        if (phase_outcome not in ({"succeeded", "failed"} if kind == "tool.state" else {"completed", "failed", "interrupted"})
                or type(notices) is not list or not 1 <= len(notices) <= MAX_NOTICES_PER_EVENT):
            return []
        phase = "after_tool" if kind == "tool.state" else "after_turn"
        loan = next((entry for entry in self._admitted_material
                     if entry.context is context and entry.turn_id == payload.get("turn_id")), None)
        active = {} if loan is not None else {item.manifest.plugin_id: item for item in self._active_packages(context)}
        retained = {}
        if loan is not None and (live := self.current_admitted_material(loan)) is not None:
            retained = {source.plugin_id: source for source in live.sources}
        result = {}
        for raw in notices:
            if type(raw) is not dict:
                continue
            try:
                notice = PluginNotice.model_validate({key: value for key, value in raw.items() if key != "_activation"})
            except ValueError:
                continue
            if loan is not None:
                source = retained.get(notice.plugin_id)
                if source is None or (source.package_digest, source.plugin_version) != (notice.package_digest, notice.plugin_version):
                    continue
                hooks, activation = source.lifecycle, source.effective_configuration
            else:
                package = active.get(notice.plugin_id)
                if package is None or package.digest != notice.package_digest or package.manifest.version != notice.plugin_version:
                    continue
                hooks, activation = package.manifest.lifecycle, digest([self._host_version, self._turn_activation_stamp(context, package)])
            hook = next((item for item in hooks if item.hook_id == notice.hook_id), None)
            if hook is None or hook.phase != phase or hook.label != notice.label or hook.outcome not in (None, phase_outcome):
                continue
            if phase == "after_tool" and hook.descriptor_ref not in (None, payload.get("descriptor_ref")):
                continue
            if raw.get("_activation") != activation:
                continue
            result[(notice.plugin_id, notice.hook_id)] = notice.model_dump(mode="json")
        return list(result.values())

    def _mcp_scope(self, context):
        if (self.mcp is None or self.mcp_legacy_read_only or context.child is not None
                or not self._owner._feature(context.actor, "tool.execute")):
            return ()
        return self.mcp.scoped_routes(context.actor, self._active_packages(context))

    def mcp_bundle(self, context):
        with self._owner._guard:
            try:
                routes = self._mcp_scope(context)
                return None if not routes else self.mcp.bundle(routes,
                    None if context.actor.core_admin else context.actor.tool_refs)
            except (OSError, ValueError, RuntimeError):
                # MCP is an optional selected contribution, never a runtime dependency.
                return None

    def mcp_tool(self, context, ref):
        with self._owner._guard:
            try:
                if not context.actor.core_admin and ref not in context.actor.tool_refs:
                    return None
                routes = self._mcp_scope(context)
                return None if not routes else self.mcp.tool(routes, ref)
            except (OSError, ValueError, RuntimeError):
                return None

    def _skills(self, context, packages):
        for package in packages:
            activation = self._turn_activation_stamp(context, package)
            for path in package.manifest.skills:
                yield digest([package.digest, activation, path])[:32], package, path

    @staticmethod
    def _conversation_prompt_rows(context, role, packages, project_prompt):
        scope = PromptContributionScope(PromptMode.CONVERSATION, role, context.scope.project_id, context.scope.conversation_id)
        materials = tuple(item for package in packages for item in package.prompt_materials())
        if project_prompt is None:
            return PromptContributionSnapshot(materials).project(scope).model_data()
        _, context_material = project_prompt
        if len(materials) >= _MAX_PROMPT_SNAPSHOT_INPUTS:
            # All four selections may fill the input limit. Keep the previously
            # eligible projection rather than dropping an arbitrary package entry.
            selected = PromptContributionSnapshot(materials).project(scope).model_data()
            keys = {(row["plugin_id"], row["contribution_id"]) for row in selected}
            materials = tuple(item for item in materials if item.key in keys)
        return PromptContributionSnapshot((context_material, *materials)).project(
            scope, required=frozenset({context_material.key})).model_data()

    def turn_material(self, context: _BindingContext, role: AgentRole) -> PluginMaterial:
        with self._owner._guard:
            project, _ = self._owner._bound_scope(context, "send")
            try:
                packages = self._active_packages_for_bound_scope(context)
            except PluginPackageError as error:
                raise FrameworkError(error.code) from error
            project_prompt = project_plugin_prompt(self._owner, context, project)
            if not packages and project_prompt is None:
                return PluginMaterial()
            contributions = self._conversation_prompt_rows(context, role, packages, project_prompt)
            skills = []
            for ref, package, path in self._skills(context, packages):
                if len(skills) == _SKILL_INDEX_LIMIT:
                    break
                skills.append((ref, package.manifest.plugin_id, PurePosixPath(path).stem))
            sources = tuple(PluginSourceSnapshot(
                package.manifest.plugin_id, package.manifest.version, package.digest,
                digest([self._host_version, self._turn_activation_stamp(context, package)]),
                package.manifest.lifecycle,
            ) for package in packages)
            if project_prompt is not None:
                sources = (*sources, project_prompt[0])
            snapshot = PluginTurnSnapshot((context.actor.workspace_id, context.actor.subject_id,
                context.scope.project_id, context.scope.conversation_id, context.agent_uid,
                context.agent_owner_epoch, context.permission_revision), role.value, sources,
                freeze_records(contributions), tuple(skills))
            projected = project_material(snapshot, snapshot)
            return PluginMaterial(projected.user_data, projected.skill_refs, snapshot)

    def admit_turn_material(self, context, role, turn_id, sponsor=None):
        with self._owner._guard:
            if len(self._admitted_material) >= 256 or not valid_object_id(turn_id):
                raise FrameworkError("plugin_catalog_capacity")
            project, _ = self._owner._bound_scope(context, "send")
            project_prompt = project_plugin_prompt(self._owner, context, project)
            if sponsor is None:
                available = self._active_packages_for_bound_scope(context)
                state = self._state(context.actor)
                retained = {package.digest: package for loan in self._admitted_material
                            for _, package, _, _ in loan.packages}
                byte_budget = sum(len(data) for package in retained.values() for data in package.files.values())
                byte_budget += sum(len(data) for package in available if package.digest not in retained
                                   for data in package.files.values())
                if byte_budget > 64 * 1024 * 1024:
                    raise FrameworkError("plugin_catalog_capacity")
                available = tuple(retained.get(package.digest, package) for package in available)
                packages = tuple((state.entries[package.manifest.plugin_id], package,
                    PluginSourceSnapshot(package.manifest.plugin_id, package.manifest.version, package.digest,
                        digest([self._host_version, self._turn_activation_stamp(context, package)]), package.manifest.lifecycle),
                    tuple((ref, path, package.files[path]) for ref, _, path in self._skills(context, (package,))))
                    for package in available)
            else:
                if (sponsor not in self._admitted_material or context.child is None
                        or sponsor.context.scope.conversation_id != context.scope.conversation_id
                        or sponsor.context.actor != context.actor):
                    raise FrameworkError("plugin_access_denied")
                live = self.current_admitted_material(sponsor)
                allowed = set() if live is None else {source.plugin_id for source in live.sources}
                packages = tuple(row for row in sponsor.packages if row[0].plugin_id in allowed)
                if project_prompt is not None and project_prompt[0].plugin_id not in allowed:
                    project_prompt = None
            if not packages and project_prompt is None:
                return PluginMaterial()
            data = self._conversation_prompt_rows(context, role, tuple(package for _, package, _, _ in packages),
                project_prompt)
            skills = tuple((ref, row.plugin_id, PurePosixPath(path).stem) for row, _, _, files in packages
                           for ref, path, _ in files)[:_SKILL_INDEX_LIMIT]
            project_source = None if project_prompt is None else project_prompt[0]
            sources = tuple(source for _, _, source, _ in packages)
            if project_source is not None:
                sources = (*sources, project_source)
            snapshot = PluginTurnSnapshot((context.actor.workspace_id, context.actor.subject_id,
                context.scope.project_id, context.scope.conversation_id, context.agent_uid,
                context.agent_owner_epoch, context.permission_revision), role.value,
                sources, freeze_records(data), skills)
            loan = _AdmittedPluginMaterial(context, turn_id, role, packages, snapshot,
                project_source=project_source, sponsor=sponsor)
            self._admitted_material.add(loan)
            projected = project_material(snapshot, snapshot)
            return PluginMaterial(projected.user_data, projected.skill_refs, snapshot, loan)

    def _withdraw_material(self, plugin_id, *, conversation_id=None):
        for loan in tuple(self._admitted_material):
            if conversation_id is None or loan.context.scope.conversation_id == conversation_id:
                loan.withdrawn.add(plugin_id)
        if conversation_id is None:
            for loan in tuple(self._admitted_task_material):
                if loan.entry.plugin_id == plugin_id:
                    loan.withdrawn = True

    @staticmethod
    def _versioned_material_current(actor, prior, current):
        if current is None or not current.enabled:
            return False
        original = (prior.version, prior.package_digest, prior.installation_id)
        if (current.version, current.package_digest, current.installation_id, current.activation_id) == (*original, prior.activation_id):
            return True
        return any((edge.previous_version, edge.previous_digest, edge.previous_installation_id) == original
                   and edge.workspace_id == actor.workspace_id for edge in current.upgrade_lineage)

    def current_admitted_material(self, loan):
        with self._owner._guard:
            if type(loan) is not _AdmittedPluginMaterial or loan not in self._admitted_material:
                return None
            context = loan.context
            project, _ = self._owner._bound_scope(context, "send")
            state = self._state(context.actor)
            selected = set(self._selection(state, context.scope.conversation_id).plugin_ids)
            sources = []
            for prior, package, source, _ in loan.packages:
                current = state.entries.get(prior.plugin_id)
                if (prior.plugin_id not in selected or prior.plugin_id in loan.withdrawn
                        or not self._versioned_material_current(context.actor, prior, current)
                        or self._runtime_reason(context.actor, state, prior, package) is not None):
                    loan.withdrawn.add(prior.plugin_id)
                else:
                    sources.append(source)
            source = loan.project_source
            if source is not None and source.plugin_id not in loan.withdrawn:
                current_prompt = project_plugin_prompt(self._owner, context, project)
                if (current_prompt is None or current_prompt[0] != source
                        or (loan.sponsor is not None and source.plugin_id in loan.sponsor.withdrawn)):
                    loan.withdrawn.add(source.plugin_id)
                else:
                    sources.append(source)
            original = loan.snapshot
            return PluginTurnSnapshot(original.scope, original.role, tuple(sources), original.contributions, original.skills)

    def _admitted_skill(self, context, skill_ref):
        agent = self._owner._agents.owner_record(context.agent_uid)
        if agent is None or agent.turn_id is None:
            return None
        for loan in tuple(self._admitted_material):
            if loan.context is not context or loan.turn_id != agent.turn_id:
                continue
            live = self.current_admitted_material(loan)
            if live is None or not any(ref == skill_ref for ref, _, _ in live.skills):
                continue
            allowed = {source.plugin_id for source in live.sources}
            for row, _, _, files in loan.packages:
                if row.plugin_id in allowed:
                    for ref, _, data in files:
                        if ref == skill_ref:
                            return row.plugin_id, data
        return None

    def has_skill(self, context: _BindingContext, skill_ref: str) -> bool:
        with self._owner._guard:
            try:
                return (self._admitted_skill(context, skill_ref) is not None
                        or any(ref == skill_ref for ref, _, _ in self._skills(context, self._active_packages(context))))
            except (PluginPackageError, FrameworkError):
                return False

    def read_skill(self, context: _BindingContext, skill_ref: str, offset: int) -> dict:
        with self._owner._guard:
            try:
                admitted = self._admitted_skill(context, skill_ref)
                if admitted is not None:
                    return self._skill_slice(skill_ref, *admitted, offset)
                for ref, package, path in self._skills(context, self._active_packages(context)):
                    if ref == skill_ref:
                        return self._skill_slice(skill_ref, package.manifest.plugin_id, package.files[path], offset)
            except PluginPackageError as error:
                raise FrameworkError(error.code) from error
            raise FrameworkError("plugin_skill_unavailable")

    @staticmethod
    def _skill_slice(skill_ref, plugin_id, data, offset):
        if not 0 <= offset < len(data) or data[offset] & 0xC0 == 0x80:
            raise FrameworkError("plugin_skill_cursor_invalid")
        end = min(len(data), offset + _MAX_SKILL_TEXT_BYTES)
        while end < len(data) and data[end] & 0xC0 == 0x80:
            end -= 1
        return {"skill_ref": skill_ref, "plugin_id": plugin_id, "text": data[offset:end].decode("utf-8"),
                "next_offset": None if end == len(data) else end}

    def close(self) -> None:
        self._pages.close()
        self.repository.close()
        if self.mcp is not None:
            self.mcp.close()
        self._previews.clear()
        self._catalog.close()
