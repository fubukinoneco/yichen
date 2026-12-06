"""Plugin business data under the existing catalog's single writer."""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass
from hashlib import sha256
from pathlib import Path
from typing import TYPE_CHECKING, Annotated, Literal
from uuid import uuid4

from pydantic import BaseModel, ConfigDict, Field, StringConstraints, model_serializer, model_validator

from ..agent_runtime.contracts import ObjectId
from ..contracts import canonical_json_bytes
from ..conversations.history import _regular
from ..store.store import _atomic_write_bytes, _read_pinned_regular_file
from .interactive_page import (
    MAX_PAGE_RECORD_BYTES, MAX_PAGE_RECORDS, MAX_SAFE_INTEGER, PageChange, PageCreate,
    PageRecord, PageReplace, PluginPageDefinition,
)
from .manifest import Identifier, PluginPackage, PluginPackageError, Version

if TYPE_CHECKING:
    from .catalog import PluginEntry


_MAX_DATA_BYTES = 8 * 1024 * 1024
_MAX_SCOPES = 512
_StorageErrors = (OSError, RuntimeError, ValueError)
_Digest = Annotated[str, StringConstraints(pattern=r"^[a-f0-9]{64}$")]


class _Strict(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True, strict=True)


class PageDataScope(_Strict):
    workspace_id: str = Field(min_length=1, max_length=256)
    subject_id: str = Field(min_length=1, max_length=256)
    plugin_id: Identifier
    version: Version
    package_digest: _Digest
    installation_id: ObjectId
    page_id: Identifier = "legacy"

    @model_serializer(mode="wrap")
    def serialize_scope(self, handler):
        result = handler(self)
        # Keep historical scope records in their original six-field shape, even
        # when another page causes the containing data file to be rewritten.
        if self.page_id == "legacy":
            result.pop("page_id", None)
        return result

    def key(self) -> str:
        original = {
            "workspace_id": self.workspace_id,
            "subject_id": self.subject_id,
            "plugin_id": self.plugin_id,
            "version": self.version,
            "package_digest": self.package_digest,
            "installation_id": self.installation_id,
        }
        if self.page_id == "legacy":
            # Do not hash the extended model, even with a default-valued field.
            return sha256(canonical_json_bytes(original)).hexdigest()
        return sha256(b"yichen.llm_workbench.plugin-page.scope.v1\x00" + canonical_json_bytes({
            **original, "page_id": self.page_id,
        })).hexdigest()


class _PageData(_Strict):
    scope: PageDataScope
    revision: int = Field(ge=1, le=MAX_SAFE_INTEGER)
    records: tuple[PageRecord, ...] = Field(max_length=MAX_PAGE_RECORDS)

    @model_validator(mode="after")
    def unique_records(self):
        if len({row.record_id for row in self.records}) != len(self.records):
            raise ValueError("duplicate plugin page record")
        return self


class _PageDataFile(_Strict):
    version: Literal[1] = 1
    pages: dict[_Digest, _PageData] = Field(default_factory=dict, max_length=_MAX_SCOPES)

    @model_validator(mode="after")
    def scoped_keys(self):
        if any(key != page.scope.key() for key, page in self.pages.items()):
            raise ValueError("invalid plugin page data scope key")
        return self


@dataclass(frozen=True, slots=True)
class _PreparedUpgrade:
    previous: _PageDataFile
    replacement: _PageDataFile
    encoded: bytes | None


class PluginPageData:
    """Lazy and isolated so damage here cannot disable installation or conversation."""

    def __init__(self, path: Path) -> None:
        self._path = path
        self._state: _PageDataFile | None = None

    def _load(self) -> _PageDataFile:
        if self._state is None:
            try:
                self._state = _PageDataFile.model_validate_json(_read_pinned_regular_file(self._path, max_bytes=_MAX_DATA_BYTES))
            except FileNotFoundError:
                self._state = _PageDataFile()
            except _StorageErrors as error:
                raise PluginPackageError("plugin_interactive_data_unavailable") from error
        return self._state

    @staticmethod
    def _project(revision: int, records: tuple[PageRecord, ...]) -> dict:
        return {"revision": revision, "records": [row.model_dump(mode="json") for row in records]}

    def _current(self, scope: PageDataScope, page: PluginPageDefinition, key: str) -> tuple[int, tuple[PageRecord, ...]]:
        current = self._load().pages.get(key)
        if current is None:
            return 0, ()
        if current.scope != scope:
            raise PluginPackageError("plugin_interactive_data_unavailable")
        try:
            for record in current.records:
                page.collection(record.collection_id).check_values(record.values)
        except PluginPackageError as error:
            raise PluginPackageError("plugin_interactive_data_unavailable") from error
        return current.revision, current.records

    def read(self, scope: PageDataScope, page: PluginPageDefinition) -> dict:
        result = self._project(*self._current(scope, page, scope.key()))
        if len(canonical_json_bytes(result["records"])) > MAX_PAGE_RECORD_BYTES:
            raise PluginPackageError("plugin_interactive_data_unavailable")
        return result

    @staticmethod
    def _upgrade_definitions(previous: Mapping[str, PluginPageDefinition],
                             following: Mapping[str, PluginPageDefinition]) -> None:
        '''Only additive, non-required data-definition changes need no migration.

        Titles/labels and conversation-context admission are not data types.
        Unknown changes fail closed; there is no supplied migration authority.
        Even an empty collection/page cannot be silently discarded.
        '''

        def by_id(rows):
            if (type(rows) is not list
                    or any(type(row) is not dict or type(row.get('id')) is not str for row in rows)):
                raise ValueError('unsupported data definition')
            result = {row['id']: row for row in rows}
            if len(result) != len(rows):
                raise ValueError('duplicate data definition')
            return result

        def without(row, names):
            return {key: value for key, value in row.items() if key not in names}

        try:
            for page_id, old_page in previous.items():
                new_page = following.get(page_id)
                if new_page is None:
                    raise ValueError('missing data page')
                if old_page == new_page:
                    continue
                old = old_page.model_dump(mode='json', by_alias=True)
                new = new_page.model_dump(mode='json', by_alias=True)
                if without(old, {'title', 'allow_conversation_context', 'collections'}) != without(
                        new, {'title', 'allow_conversation_context', 'collections'}):
                    raise ValueError('changed page data contract')
                old_collections, new_collections = by_id(old['collections']), by_id(new['collections'])
                for collection_id, old_collection in old_collections.items():
                    new_collection = new_collections[collection_id]
                    if without(old_collection, {'title', 'item_label', 'fields'}) != without(
                            new_collection, {'title', 'item_label', 'fields'}):
                        raise ValueError('changed collection contract')
                    old_fields = by_id(old_collection['fields'])
                    new_fields = by_id(new_collection['fields'])
                    for field_id, old_field in old_fields.items():
                        new_field = new_fields[field_id]
                        if (without(old_field, {'label', 'required'}) != without(new_field, {'label', 'required'})
                                or (new_field.get('required', False) and not old_field.get('required', False))):
                            raise ValueError('changed field contract')
                    if any(field.get('required', False) for field_id, field in new_fields.items()
                           if field_id not in old_fields):
                        raise ValueError('new required field needs a migration')
        except (KeyError, TypeError, ValueError) as error:
            raise PluginPackageError('plugin_upgrade_data_incompatible') from error

    def prepare_upgrade(self, *, workspace_id: str, previous: PluginEntry, following: PluginEntry,
                        previous_package: PluginPackage, following_package: PluginPackage) -> _PreparedUpgrade:
        '''Prepare, but do not publish, copies of every exact old subject/page scope.

        The catalog's current installation selects the visible generation. Old
        rows, including their original scope serialization, are never changed.
        Callers hold the existing owner guard, and must prepare again after any
        native wait because ordinary page writes do not advance catalog revision.
        '''
        if (previous.plugin_id != following.plugin_id
                or previous.package_digest == following.package_digest
                or (previous.installation_id is not None
                    and previous.installation_id == following.installation_id)):
            raise PluginPackageError('plugin_upgrade_data_incompatible')
        self._upgrade_definitions(previous_package.page_definitions, following_package.page_definitions)
        state = self._load()
        pages = dict(state.pages)
        old_identity = (workspace_id, previous.plugin_id, previous.version,
                        previous.package_digest, previous.installation_id)
        copied = False
        for key, current in state.pages.items():
            scope = current.scope
            if (scope.workspace_id, scope.plugin_id, scope.version,
                    scope.package_digest, scope.installation_id) != old_identity:
                continue
            old_page = previous_package.page_definitions.get(scope.page_id)
            new_page = following_package.page_definitions.get(scope.page_id)
            if old_page is None or new_page is None or following.installation_id is None:
                raise PluginPackageError('plugin_upgrade_data_incompatible')
            # Validate both the authoritative source and the proposed interpretation.
            self.read(scope, old_page)
            try:
                for record in current.records:
                    new_page.collection(record.collection_id).check_values(record.values)
            except PluginPackageError as error:
                raise PluginPackageError('plugin_upgrade_data_incompatible') from error
            target = scope.model_copy(update={
                'version': following.version,
                'package_digest': following.package_digest,
                'installation_id': following.installation_id,
            })
            target_key = target.key()
            if key != scope.key() or target_key in pages:
                raise PluginPackageError('plugin_upgrade_data_conflict')
            if len(pages) >= _MAX_SCOPES:
                raise PluginPackageError('plugin_interactive_data_capacity')
            pages[target_key] = _PageData(scope=target, revision=current.revision, records=current.records)
            copied = True
        if not copied:
            return _PreparedUpgrade(state, state, None)
        replacement = _PageDataFile(pages=pages)
        encoded = canonical_json_bytes(replacement)
        if len(encoded) > _MAX_DATA_BYTES:
            raise PluginPackageError('plugin_interactive_data_capacity')
        return _PreparedUpgrade(state, replacement, encoded)

    def stage_upgrade(self, prepared: _PreparedUpgrade) -> None:
        '''Durably stage an unreachable generation; never roll back by deletion.

        A write error here is ambiguous about staging, NOT about catalog commit.
        The upgrade coordinator has not attempted its receipt/registration yet.
        '''
        if self._load() is not prepared.previous:
            raise PluginPackageError('plugin_revision_conflict')
        if prepared.encoded is None:
            return
        try:
            try:
                _regular(self._path)
            except FileNotFoundError:
                if prepared.previous.pages:
                    raise
        except _StorageErrors as error:
            self._state = None
            raise PluginPackageError('plugin_interactive_data_unavailable') from error
        try:
            _atomic_write_bytes(self._path, prepared.encoded, stage='workbench.plugin.page_data.upgrade')
        except _StorageErrors as error:
            self._state = None
            raise PluginPackageError('plugin_result_unknown') from error
        self._state = prepared.replacement

    def update(self, scope: PageDataScope, page: PluginPageDefinition, expected_revision: int, change: PageChange) -> dict:
        key = scope.key()
        state = self._load()
        revision, existing = self._current(scope, page, key)
        if expected_revision != revision:
            raise PluginPackageError("plugin_revision_conflict")
        if revision >= MAX_SAFE_INTEGER or (key not in state.pages and len(state.pages) >= _MAX_SCOPES):
            raise PluginPackageError("plugin_interactive_data_capacity")
        records = {row.record_id: row for row in existing}
        if isinstance(change, PageCreate):
            page.collection(change.collection_id).check_values(change.values)
            if len(records) >= MAX_PAGE_RECORDS:
                raise PluginPackageError("plugin_interactive_data_capacity")
            row = PageRecord(record_id=uuid4().hex, collection_id=change.collection_id, values=change.values)
            records[row.record_id] = row
        else:
            row = records.get(change.record_id)
            if row is None:
                raise PluginPackageError("plugin_interactive_change_invalid")
            if isinstance(change, PageReplace):
                page.collection(row.collection_id).check_values(change.values)
                records[row.record_id] = row.model_copy(update={"values": change.values})
            else:
                del records[row.record_id]

        rows = tuple(records.values())
        result = self._project(revision + 1, rows)
        if len(canonical_json_bytes(result["records"])) > MAX_PAGE_RECORD_BYTES:
            raise PluginPackageError("plugin_interactive_data_capacity")
        replacement = _PageDataFile(pages={**state.pages, key: _PageData(scope=scope, revision=revision + 1, records=rows)})
        encoded = canonical_json_bytes(replacement)
        if len(encoded) > _MAX_DATA_BYTES:
            raise PluginPackageError("plugin_interactive_data_capacity")
        try:
            try:
                _regular(self._path)
            except FileNotFoundError:
                if state.pages:
                    raise
        except _StorageErrors as error:
            self._state = None
            raise PluginPackageError("plugin_interactive_data_unavailable") from error
        try:
            _atomic_write_bytes(self._path, encoded, stage="workbench.plugin.page_data")
        except _StorageErrors as error:
            # Do not replay. A later explicit open reads the durable file, not the old cache.
            self._state = None
            raise PluginPackageError("plugin_result_unknown") from error
        self._state = replacement
        return result
