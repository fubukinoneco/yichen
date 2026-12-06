"""Durable, host-owned plugin registration and conversation selection."""

from __future__ import annotations

from base64 import b64decode, b64encode
from collections import OrderedDict
from pathlib import Path
import json
from typing import Annotated, Literal

from pydantic import BaseModel, ConfigDict, Field, StringConstraints, model_validator

from ..contracts import canonical_json_bytes
from ..conversations.history import _own_writer, _regular
from ..store.store import _PinnedDirectoryAuthority, _atomic_write_bytes, _fsync_directory, _read_pinned_regular_file
from .interactive_data import PluginPageData
from .manifest import Identifier, PluginPackage, PluginPackageError, Version, package_from_files


Digest = Annotated[str, StringConstraints(pattern=r"^[a-f0-9]{64}$")]
ObjectId = Annotated[str, StringConstraints(pattern=r"^[a-f0-9]{32}$")]
MAX_PLUGINS = 64
MAX_SELECTED_PLUGINS = 4
MAX_SELECTIONS = 4096
MAX_RECEIPTS = 4096
MAX_UPGRADE_LINEAGE = 64
_MAX_REGISTRY_BYTES = 8 * 1024 * 1024
_MAX_OBJECT_BYTES = 12 * 1024 * 1024
_STORAGE_ERRORS = (OSError, RuntimeError, ValueError)


class _Strict(BaseModel):
    model_config = ConfigDict(strict=True, extra="forbid", frozen=True)


class PluginUpgradeLink(_Strict):
    '''Host audit of one native-approved, exact-package relationship.

    This is neither a publisher assertion nor a permission/MCP approval.
    Installation IDs identify data generations; continuity is this explicit
    relationship, never a lookup by a manifest ID alone.
    '''

    plugin_id: Identifier
    workspace_id: str = Field(min_length=1, max_length=256)
    approved_subject_id: str = Field(min_length=1, max_length=256)
    expected_revision: int = Field(ge=0)
    previous_version: Version
    previous_digest: Digest
    previous_installation_id: ObjectId | None
    next_version: Version
    next_digest: Digest
    next_installation_id: ObjectId | None

    @model_validator(mode='after')
    def distinct_generation(self):
        if (self.previous_digest == self.next_digest
                or (self.next_installation_id is not None
                    and self.next_installation_id == self.previous_installation_id)):
            raise ValueError('invalid plugin upgrade relationship')
        return self


class PluginEntry(_Strict):
    plugin_id: Identifier
    version: Version
    package_digest: Digest
    display_name: str = Field(min_length=1, max_length=80)
    description: str = Field(max_length=512)
    enabled: bool
    has_page: bool
    has_interactive_page: bool = False
    has_component_projection: bool = False
    installation_id: ObjectId | None = None
    skill_count: int = Field(ge=0, le=32)
    tool_package_count: int = Field(ge=0, le=16)
    mcp_count: int = Field(ge=0, le=16)
    conversation_contribution_count: int = Field(ge=0, le=32)
    install_source: Literal["unknown", "local_directory", "reviewed_archive", "built_in"] = "unknown"
    activation_id: ObjectId | None = None
    upgrade_lineage: tuple[PluginUpgradeLink, ...] = Field(default=(), max_length=MAX_UPGRADE_LINEAGE)

    @model_validator(mode='after')
    def coherent_upgrade_lineage(self):
        links = self.upgrade_lineage
        if not links:
            return self

        def before(link):
            return link.previous_version, link.previous_digest, link.previous_installation_id

        def after(link):
            return link.next_version, link.next_digest, link.next_installation_id

        generations = [links[0].previous_installation_id, *(link.next_installation_id for link in links)]
        generations = [item for item in generations if item is not None]
        if (any(link.plugin_id != self.plugin_id for link in links)
                or after(links[-1]) != (self.version, self.package_digest, self.installation_id)
                or len(set(generations)) != len(generations)
                or any(after(previous) != before(current)
                       or previous.workspace_id != current.workspace_id
                       or previous.expected_revision >= current.expected_revision
                       for previous, current in zip(links, links[1:]))):
            raise ValueError('incoherent plugin upgrade lineage')
        return self

    @classmethod
    def from_package(cls, package: PluginPackage, *, installation_id: str | None = None) -> PluginEntry:
        manifest = package.manifest
        # These compatibility flags describe locally renderable pages, not inert
        # component references. The manifest remains the page inventory authority.
        has_interactive_page = bool(package.page_definitions)
        has_component_projection = any(page.presentation.kind == "component" for page in manifest.pages)
        # Previews are not registrations. PluginRegistry requires a unique
        # installation_id whenever an installed entry has any data page.
        return cls(plugin_id=manifest.plugin_id, version=manifest.version, package_digest=package.digest,
            display_name=manifest.display_name, description=manifest.description, enabled=False,
            has_page=manifest.page is not None or has_interactive_page,
            has_interactive_page=has_interactive_page,
            has_component_projection=has_component_projection,
            installation_id=installation_id if has_interactive_page or has_component_projection else None,
            skill_count=len(manifest.skills),
            tool_package_count=len(manifest.tool_packages), mcp_count=len(manifest.mcp_configs),
            conversation_contribution_count=sum(item.mode == "conversation" for item in manifest.prompt_contributions))

    def projection(self) -> dict:
        return {**self.model_dump(mode="json", exclude={"installation_id", "activation_id", "upgrade_lineage", "has_component_projection"}),
                "tool_packages_state": "owner_required" if self.tool_package_count else "not_declared",
                "mcp_state": "owner_required" if self.mcp_count else "not_declared"}

    @property
    def supports_local_enable(self) -> bool:
        return bool(self.has_page or self.skill_count or self.conversation_contribution_count)


class PluginSelection(_Strict):
    revision: int = Field(default=0, ge=0)
    plugin_ids: tuple[Identifier, ...] = Field(default=(), max_length=MAX_SELECTED_PLUGINS)

    @model_validator(mode="after")
    def unique(self):
        if len(set(self.plugin_ids)) != len(self.plugin_ids):
            raise ValueError("duplicate selected plugin")
        return self


class PluginReceipt(_Strict):
    request_sha256: Digest
    response: dict


class PluginRegistry(_Strict):
    version: Literal[1] = 1
    workspace_id: str | None = Field(default=None, min_length=1, max_length=256)
    revision: int = Field(default=0, ge=0)
    entries: dict[Identifier, PluginEntry] = Field(default_factory=dict, max_length=MAX_PLUGINS)
    selections: dict[ObjectId, PluginSelection] = Field(default_factory=dict, max_length=MAX_SELECTIONS)
    receipts: dict[Digest, PluginReceipt] = Field(default_factory=dict, max_length=MAX_RECEIPTS)
    garbage: tuple[Digest, ...] = Field(default=(), max_length=MAX_PLUGINS)

    @model_validator(mode="after")
    def coherent(self):
        installs = [item.installation_id for item in self.entries.values() if item.installation_id is not None]
        links = [link for item in self.entries.values() for link in item.upgrade_lineage]
        retained_objects = ({item.package_digest for item in self.entries.values()}
                            | {link.previous_digest for link in links}
                            | {link.next_digest for link in links})
        if (any(key != item.plugin_id for key, item in self.entries.items())
                or any((item.has_interactive_page or item.has_component_projection) != (item.installation_id is not None)
                       or (item.has_interactive_page and not item.has_page) for item in self.entries.values())
                or len(set(installs)) != len(installs)
                or any(not set(item.plugin_ids) <= self.entries.keys() for item in self.selections.values())
                or len(set(self.garbage)) != len(self.garbage)
                or set(self.garbage) & retained_objects
                or any(link.workspace_id != self.workspace_id or link.expected_revision >= self.revision
                       for link in links)
                or (self.workspace_id is None and (self.entries or self.selections or self.receipts or self.garbage))):
            raise ValueError("incoherent plugin registry")
        return self


class PluginCatalog:
    """Single writer; callers serialize their workspace authorization and mutation."""

    def __init__(self, root: Path) -> None:
        self.root = Path(root).absolute()
        self._objects = self.root / "objects"
        self._index = self.root / "catalog.json"
        self.page_data = PluginPageData(self.root / "page-data.json")
        self._closed = self._unknown = False
        self._cache: OrderedDict[str, PluginPackage] = OrderedDict()
        try:
            with _PinnedDirectoryAuthority((self.root, self._objects), create=True):
                self._writer = _own_writer(self.root / "catalog.lock")
                try:
                    try:
                        self._state = PluginRegistry.model_validate_json(
                            _read_pinned_regular_file(self._index, max_bytes=_MAX_REGISTRY_BYTES))
                    except FileNotFoundError:
                        self._state = PluginRegistry()
                    try:
                        self.cleanup()
                    except PluginPackageError as error:
                        if error.code != "plugin_cleanup_pending":
                            raise
                except BaseException:
                    self._writer.close()
                    raise
        except _STORAGE_ERRORS as error:
            raise PluginPackageError("plugin_catalog_unavailable") from error

    @property
    def state(self) -> PluginRegistry:
        if self._closed or self._unknown:
            raise PluginPackageError("plugin_catalog_unavailable")
        try:
            self._writer.verify_live_epoch_hold()
        except _STORAGE_ERRORS as error:
            raise PluginPackageError("plugin_catalog_unavailable") from error
        return self._state

    def commit(self, **changes) -> PluginRegistry:
        state = PluginRegistry.model_validate({**self.state.model_dump(mode="python"), **changes})
        encoded = canonical_json_bytes(state.model_dump(mode="json"))
        if len(encoded) > _MAX_REGISTRY_BYTES:
            raise PluginPackageError("plugin_catalog_capacity")
        try:
            _atomic_write_bytes(self._index, encoded, stage="workbench.plugin.catalog")
        except _STORAGE_ERRORS as error:
            self._unknown = True
            raise PluginPackageError("plugin_result_unknown") from error
        self._state = state
        return state

    def _object_path(self, digest: str) -> Path:
        # The only digest inputs here are revalidated captures and registry DTOs.
        return self._objects / (digest + ".json")

    def _remember(self, package: PluginPackage) -> PluginPackage:
        self._cache[package.digest] = package
        self._cache.move_to_end(package.digest)
        while len(self._cache) > 4:
            self._cache.popitem(last=False)
        return package

    def publish_package(self, package: PluginPackage) -> None:
        _ = self.state
        path = self._object_path(package.digest)
        try:
            path.lstat()
        except FileNotFoundError:
            encoded = canonical_json_bytes({name: b64encode(content).decode("ascii") for name, content in package.files.items()})
            try:
                _atomic_write_bytes(path, encoded, stage="workbench.plugin.object")
            except _STORAGE_ERRORS as error:
                raise PluginPackageError("plugin_result_unknown") from error
            self._remember(package)
        else:
            self._read_package(package.digest)

    def _read_package(self, digest: str) -> PluginPackage:
        known = self._cache.get(digest)
        if known is not None:
            return self._remember(known)
        try:
            value = json.loads(_read_pinned_regular_file(self._object_path(digest), max_bytes=_MAX_OBJECT_BYTES))
            if type(value) is not dict or any(type(item) is not str for item in value.values()):
                raise ValueError("invalid object")
            package = package_from_files({name: b64decode(content, validate=True) for name, content in value.items()})
            if package.digest != digest:
                raise ValueError("package object changed")
            return self._remember(package)
        except _STORAGE_ERRORS as error:
            raise PluginPackageError("plugin_object_unavailable") from error

    def package(self, entry: PluginEntry) -> PluginPackage:
        _ = self.state
        package = self._read_package(entry.package_digest)
        expected = PluginEntry.from_package(package, installation_id=entry.installation_id)
        if expected.has_component_projection and not entry.has_component_projection:
            # Pre-projection catalogs had no separate relationship for a
            # component-only page. Preserve their source bytes without granting
            # an active projection or inventing a trusted installation identity.
            expected = expected.model_copy(update={"has_component_projection": False})
        if expected != entry.model_copy(
                update={"enabled": False, "install_source": "unknown", "activation_id": None, "upgrade_lineage": ()}):
            raise PluginPackageError("plugin_object_unavailable")
        return package

    def cleanup(self) -> None:
        pending = self.state.garbage
        if not pending:
            return
        try:
            with _PinnedDirectoryAuthority((self._objects,), create=False) as owner:
                for digest in pending:
                    self._cache.pop(digest, None)
                    path = self._object_path(digest)
                    try:
                        _regular(path)
                    except FileNotFoundError:
                        continue
                    owner.verify_live_epoch_hold()
                    path.unlink()
                _fsync_directory(self._objects)
        except _STORAGE_ERRORS as error:
            raise PluginPackageError("plugin_cleanup_pending") from error
        self.commit(garbage=())

    def close(self) -> None:
        if not self._closed:
            self._closed = True
            self._cache.clear()
            self._writer.close()
