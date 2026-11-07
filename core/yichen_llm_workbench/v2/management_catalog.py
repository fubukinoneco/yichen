from __future__ import annotations

import hashlib
import os
import re
import tempfile
from pathlib import Path
from typing import Annotated, Literal, Self, TypeAlias

from pydantic import Field, JsonValue, field_validator, model_validator

from .config import (
    ConfigError,
    StrictConfigModel,
    atomic_write_json,
    path_lock,
    read_json_object,
    validate_json_value,
)
from .contracts import canonical_sha256
from .identity_contracts import SHA256_PATTERN


MANAGED_CATALOG_SCHEMA_VERSION: Literal["1.0"] = "1.0"
MANAGED_CATALOG_DOCUMENT_KIND: Literal["workbench_v2_managed_catalog"] = (
    "workbench_v2_managed_catalog"
)
MANAGED_CATALOG_FILENAME = "managed_catalog.json"
_MANAGED_REF_PATTERN = r"^[A-Za-z0-9][A-Za-z0-9._:@-]{0,191}$"
_SKILL_ASSET_REF_PATTERN = r"^skill-asset:sha256:[0-9a-f]{64}$"
_MAX_CATALOG_ENTRIES = 4_096
_MAX_SKILL_BYTES = 4 * 1024 * 1024


class ManagedCatalogError(ConfigError):
    pass


class ManagedCatalogRevisionConflict(ManagedCatalogError):
    def __init__(self, *, expected_revision: int, current_revision: int) -> None:
        self.expected_revision = expected_revision
        self.current_revision = current_revision
        super().__init__("managed catalog expected revision does not match")


class ManagedCatalogIdempotencyConflict(ManagedCatalogError):
    def __init__(self, *, command_ref: str) -> None:
        self.command_ref = command_ref
        super().__init__("managed catalog command identity is bound to another request")


class ToolPackageProfileBinding(StrictConfigModel):
    binding_kind: Literal["attempt_profile", "non_executable"] = "attempt_profile"
    handler_ref: str = Field(pattern=_MANAGED_REF_PATTERN)
    profile_ref: str | None = Field(default=None, pattern=_MANAGED_REF_PATTERN)
    profile_sha256: str | None = Field(default=None, pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_binding_shape(self) -> Self:
        profile_present = self.profile_ref is not None and self.profile_sha256 is not None
        profile_absent = self.profile_ref is None and self.profile_sha256 is None
        if self.binding_kind == "attempt_profile" and not profile_present:
            raise ValueError("attempt-profile declaration requires exact profile authority")
        if self.binding_kind == "non_executable" and not profile_absent:
            raise ValueError("non-executable declaration cannot claim an Attempt profile")
        return self


class ManagedToolPackageEntry(StrictConfigModel):
    entry_kind: Literal["tool_package"] = "tool_package"
    entry_ref: str = Field(pattern=_MANAGED_REF_PATTERN)
    desired_enabled: bool
    package_id: str = Field(pattern=_MANAGED_REF_PATTERN)
    package_version: int = Field(ge=1, strict=True)
    package_digest: str = Field(pattern=SHA256_PATTERN)
    binding_ref: str = Field(pattern=_MANAGED_REF_PATTERN)
    binding_sha256: str = Field(pattern=SHA256_PATTERN)
    profile_bindings: tuple[ToolPackageProfileBinding, ...] = Field(
        min_length=1,
        max_length=4_096,
    )

    @model_validator(mode="after")
    def validate_profile_bindings(self) -> Self:
        handlers = tuple(item.handler_ref for item in self.profile_bindings)
        if handlers != tuple(sorted(set(handlers))):
            raise ValueError("Tool Package profile bindings must be sorted and unique")
        if len({item.binding_kind for item in self.profile_bindings}) != 1:
            raise ValueError("Tool Package cannot mix executable and dormant handlers")
        return self


class ManagedSkillEntry(StrictConfigModel):
    entry_kind: Literal["skill"] = "skill"
    entry_ref: str = Field(pattern=_MANAGED_REF_PATTERN)
    desired_enabled: bool
    skill_ref: str = Field(pattern=_MANAGED_REF_PATTERN)
    display_name: str = Field(min_length=1, max_length=128)
    description: str = Field(min_length=1, max_length=4_096)
    content_asset_ref: str = Field(pattern=_SKILL_ASSET_REF_PATTERN)
    content_sha256: str = Field(pattern=SHA256_PATTERN)
    content_bytes: int = Field(ge=1, le=_MAX_SKILL_BYTES, strict=True)
    media_type: Literal["text/markdown; charset=utf-8"] = (
        "text/markdown; charset=utf-8"
    )

    @model_validator(mode="after")
    def validate_asset_identity(self) -> Self:
        if self.content_asset_ref != f"skill-asset:sha256:{self.content_sha256}":
            raise ValueError("Skill asset reference does not match its content digest")
        return self


class ManagedMCPToolDeclaration(StrictConfigModel):
    managed_tool_ref: str = Field(pattern=_MANAGED_REF_PATTERN)
    display_name: str = Field(min_length=1, max_length=128)
    description: str = Field(min_length=1, max_length=4_096)
    input_schema: dict[str, JsonValue]
    output_schema: dict[str, JsonValue]
    timeout_ms: int = Field(ge=1, le=3_600_000, strict=True)
    required_capability_refs: tuple[str, ...] = Field(default=(), max_length=4_096)

    @field_validator("required_capability_refs")
    @classmethod
    def validate_capability_refs(cls, value: tuple[str, ...]) -> tuple[str, ...]:
        if value != tuple(sorted(set(value))):
            raise ValueError("MCP capability refs must be sorted and unique")
        if any(re.fullmatch(_MANAGED_REF_PATTERN, item) is None for item in value):
            raise ValueError("MCP capability ref is invalid")
        return value


class ManagedMCPEntry(StrictConfigModel):
    entry_kind: Literal["mcp"] = "mcp"
    entry_ref: str = Field(pattern=_MANAGED_REF_PATTERN)
    desired_enabled: bool
    server_ref: str = Field(pattern=_MANAGED_REF_PATTERN)
    managed_connection_ref: str = Field(pattern=_MANAGED_REF_PATTERN)
    credential_ref: str | None = Field(default=None, pattern=_MANAGED_REF_PATTERN)
    configuration_ref: str = Field(pattern=_MANAGED_REF_PATTERN)
    configuration_sha256: str = Field(pattern=SHA256_PATTERN)
    tools: tuple[ManagedMCPToolDeclaration, ...] = Field(
        min_length=1,
        max_length=4_096,
    )

    @model_validator(mode="after")
    def validate_tools(self) -> Self:
        refs = tuple(item.managed_tool_ref for item in self.tools)
        if refs != tuple(sorted(set(refs))):
            raise ValueError("MCP tool declarations must be sorted and unique")
        return self


ManagedCatalogEntry: TypeAlias = Annotated[
    ManagedToolPackageEntry | ManagedSkillEntry | ManagedMCPEntry,
    Field(discriminator="entry_kind"),
]


class PutToolPackageMutation(StrictConfigModel):
    mutation_kind: Literal["put_tool_package"] = "put_tool_package"
    entry: ManagedToolPackageEntry


class PutSkillMutation(StrictConfigModel):
    mutation_kind: Literal["put_skill"] = "put_skill"
    entry_ref: str = Field(pattern=_MANAGED_REF_PATTERN)
    desired_enabled: bool
    skill_ref: str = Field(pattern=_MANAGED_REF_PATTERN)
    display_name: str = Field(min_length=1, max_length=128)
    description: str = Field(min_length=1, max_length=4_096)
    content_utf8: str = Field(min_length=1, max_length=_MAX_SKILL_BYTES)

    @field_validator("content_utf8")
    @classmethod
    def validate_content(cls, value: str) -> str:
        _validate_skill_content(value)
        return value


class PutMCPMutation(StrictConfigModel):
    mutation_kind: Literal["put_mcp"] = "put_mcp"
    entry: ManagedMCPEntry


class SetCatalogEntryEnabledMutation(StrictConfigModel):
    mutation_kind: Literal["set_desired_enabled"] = "set_desired_enabled"
    entry_ref: str = Field(pattern=_MANAGED_REF_PATTERN)
    desired_enabled: bool


class RemoveCatalogEntryMutation(StrictConfigModel):
    mutation_kind: Literal["remove_entry"] = "remove_entry"
    entry_ref: str = Field(pattern=_MANAGED_REF_PATTERN)


ManagedCatalogMutation: TypeAlias = Annotated[
    PutToolPackageMutation
    | PutSkillMutation
    | PutMCPMutation
    | SetCatalogEntryEnabledMutation
    | RemoveCatalogEntryMutation,
    Field(discriminator="mutation_kind"),
]


class ManagedCatalogSnapshot(StrictConfigModel):
    schema_version: Literal["1.0"] = MANAGED_CATALOG_SCHEMA_VERSION
    catalog_revision: int = Field(ge=1, strict=True)
    entries: tuple[ManagedCatalogEntry, ...] = Field(
        default=(),
        max_length=_MAX_CATALOG_ENTRIES,
    )
    catalog_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_snapshot(self) -> Self:
        refs = tuple(item.entry_ref for item in self.entries)
        if refs != tuple(sorted(set(refs))):
            raise ValueError("managed catalog entries must be sorted and unique")
        unsigned = self.model_dump(mode="json", exclude={"catalog_sha256"})
        if self.catalog_sha256 != canonical_sha256(unsigned):
            raise ValueError("managed catalog semantic digest does not match")
        return self


class ManagedCatalogApplyReceipt(StrictConfigModel):
    schema_version: Literal["1.0"] = MANAGED_CATALOG_SCHEMA_VERSION
    command_ref: str = Field(pattern=_MANAGED_REF_PATTERN)
    request_sha256: str = Field(pattern=SHA256_PATTERN)
    applied_at_unix_ms: int = Field(ge=0, strict=True)
    mutation_kind: Literal[
        "put_tool_package",
        "put_skill",
        "put_mcp",
        "set_desired_enabled",
        "remove_entry",
    ]
    entry_ref: str = Field(pattern=_MANAGED_REF_PATTERN)
    expected_revision: int = Field(ge=1, strict=True)
    previous_revision: int = Field(ge=1, strict=True)
    catalog_revision: int = Field(ge=1, strict=True)
    catalog_sha256: str = Field(pattern=SHA256_PATTERN)
    changed: bool
    receipt_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_receipt(self) -> Self:
        if self.expected_revision != self.previous_revision:
            raise ValueError("managed catalog receipt does not bind its CAS revision")
        expected_result = self.previous_revision + (1 if self.changed else 0)
        if self.catalog_revision != expected_result:
            raise ValueError("managed catalog receipt revision transition is invalid")
        unsigned = self.model_dump(mode="json", exclude={"receipt_sha256"})
        if self.receipt_sha256 != canonical_sha256(unsigned):
            raise ValueError("managed catalog receipt digest does not match")
        return self


class _ManagedCatalogAuthorityDocument(StrictConfigModel):
    schema_version: Literal["1.0"] = MANAGED_CATALOG_SCHEMA_VERSION
    document_kind: Literal["workbench_v2_managed_catalog"] = (
        MANAGED_CATALOG_DOCUMENT_KIND
    )
    catalog: ManagedCatalogSnapshot
    apply_receipts: tuple[ManagedCatalogApplyReceipt, ...] = ()

    @model_validator(mode="after")
    def validate_receipts(self) -> Self:
        refs = tuple(item.command_ref for item in self.apply_receipts)
        if len(refs) != len(set(refs)):
            raise ValueError("managed catalog contains duplicate command receipts")
        if any(
            item.catalog_revision > self.catalog.catalog_revision
            for item in self.apply_receipts
        ):
            raise ValueError("managed catalog receipt is ahead of the catalog")
        return self


def catalog_mutation_request_sha256(
    *,
    expected_revision: int,
    mutation: ManagedCatalogMutation,
) -> str:
    if type(expected_revision) is not int or expected_revision < 1:
        raise ManagedCatalogError("managed catalog expected revision is invalid")
    return canonical_sha256(
        {
            "expected_revision": expected_revision,
            "mutation": mutation.model_dump(mode="json"),
        }
    )


class ManagedCatalogAuthority:
    """Sole writer for desired Tool, Skill, and MCP management state."""

    def __init__(self, data_root: str | Path) -> None:
        self.data_root = Path(data_root).resolve()
        self.control_root = self.data_root / "v2_control"
        self.catalog_path = self.control_root / MANAGED_CATALOG_FILENAME
        self.skill_asset_root = self.control_root / "managed_assets" / "skills" / "sha256"
        self._lock = path_lock(self.catalog_path)

    def initialize(self) -> ManagedCatalogSnapshot:
        with self._lock:
            if self.catalog_path.exists():
                return self._load_document().catalog
            catalog = _make_catalog(revision=1, entries=())
            self._write_document(_ManagedCatalogAuthorityDocument(catalog=catalog))
            return catalog

    def load_snapshot(self) -> ManagedCatalogSnapshot:
        with self._lock:
            return self._load_document().catalog

    def load_skill_content(self, entry_ref: str) -> str:
        if re.fullmatch(_MANAGED_REF_PATTERN, entry_ref) is None:
            raise ManagedCatalogError("managed Skill entry reference is invalid")
        with self._lock:
            document = self._load_document()
            entry = next(
                (item for item in document.catalog.entries if item.entry_ref == entry_ref),
                None,
            )
            if not isinstance(entry, ManagedSkillEntry):
                raise ManagedCatalogError("managed Skill entry does not exist")
            content = _read_asset(self._skill_asset_path(entry.content_sha256))
            if (
                len(content) != entry.content_bytes
                or hashlib.sha256(content).hexdigest() != entry.content_sha256
            ):
                raise ManagedCatalogError("managed Skill asset does not match the catalog")
            try:
                return content.decode("utf-8", errors="strict")
            except UnicodeDecodeError as error:
                raise ManagedCatalogError("managed Skill asset is not UTF-8") from error

    def preflight_mutation(
        self,
        mutation: ManagedCatalogMutation,
        *,
        expected_revision: int,
        command_ref: str,
        request_sha256: str,
    ) -> tuple[
        ManagedCatalogSnapshot,
        ManagedCatalogApplyReceipt | None,
        bool,
    ]:
        """Validate one future zero-active CAS without committing any bytes."""

        if re.fullmatch(_MANAGED_REF_PATTERN, command_ref) is None:
            raise ManagedCatalogError("managed catalog command reference is invalid")
        if re.fullmatch(SHA256_PATTERN, request_sha256) is None:
            raise ManagedCatalogError("managed catalog request digest is invalid")
        calculated_request = catalog_mutation_request_sha256(
            expected_revision=expected_revision,
            mutation=mutation,
        )
        with self._lock:
            document = self._load_document()
            for receipt in document.apply_receipts:
                if receipt.command_ref != command_ref:
                    continue
                if (
                    receipt.request_sha256 != request_sha256
                    or request_sha256 != calculated_request
                ):
                    raise ManagedCatalogIdempotencyConflict(command_ref=command_ref)
                return document.catalog, receipt, True
            if request_sha256 != calculated_request:
                raise ManagedCatalogError("managed catalog request digest does not match")
            if document.catalog.catalog_revision != expected_revision:
                raise ManagedCatalogRevisionConflict(
                    expected_revision=expected_revision,
                    current_revision=document.catalog.catalog_revision,
                )
            if isinstance(mutation, SetCatalogEntryEnabledMutation) and all(
                item.entry_ref != mutation.entry_ref
                for item in document.catalog.entries
            ):
                raise ManagedCatalogError("managed catalog entry does not exist")
            return document.catalog, None, False

    def apply_mutation(
        self,
        mutation: ManagedCatalogMutation,
        *,
        expected_revision: int,
        command_ref: str,
        request_sha256: str,
        applied_at_unix_ms: int,
    ) -> tuple[ManagedCatalogSnapshot, ManagedCatalogApplyReceipt, bool]:
        if re.fullmatch(_MANAGED_REF_PATTERN, command_ref) is None:
            raise ManagedCatalogError("managed catalog command reference is invalid")
        if re.fullmatch(SHA256_PATTERN, request_sha256) is None:
            raise ManagedCatalogError("managed catalog request digest is invalid")
        if type(applied_at_unix_ms) is not int or applied_at_unix_ms < 0:
            raise ManagedCatalogError("managed catalog command time is invalid")
        if not isinstance(
            mutation,
            (
                PutToolPackageMutation,
                PutSkillMutation,
                PutMCPMutation,
                SetCatalogEntryEnabledMutation,
                RemoveCatalogEntryMutation,
            ),
        ):
            raise ManagedCatalogError("managed catalog mutation is invalid")
        calculated_request = catalog_mutation_request_sha256(
            expected_revision=expected_revision,
            mutation=mutation,
        )

        with self._lock:
            document = self._load_document()
            for receipt in document.apply_receipts:
                if receipt.command_ref != command_ref:
                    continue
                if (
                    receipt.request_sha256 != request_sha256
                    or request_sha256 != calculated_request
                ):
                    raise ManagedCatalogIdempotencyConflict(command_ref=command_ref)
                return document.catalog, receipt, True
            if request_sha256 != calculated_request:
                raise ManagedCatalogError("managed catalog request digest does not match")
            if document.catalog.catalog_revision != expected_revision:
                raise ManagedCatalogRevisionConflict(
                    expected_revision=expected_revision,
                    current_revision=document.catalog.catalog_revision,
                )

            entries, entry_ref = self._apply_to_entries(
                document.catalog.entries,
                mutation,
            )
            changed = entries != document.catalog.entries
            catalog = (
                _make_catalog(
                    revision=document.catalog.catalog_revision + 1,
                    entries=entries,
                )
                if changed
                else document.catalog
            )
            receipt = _make_receipt(
                command_ref=command_ref,
                request_sha256=request_sha256,
                applied_at_unix_ms=applied_at_unix_ms,
                mutation_kind=mutation.mutation_kind,
                entry_ref=entry_ref,
                expected_revision=expected_revision,
                catalog=catalog,
                changed=changed,
            )
            self._write_document(
                document.model_copy(
                    update={
                        "catalog": catalog,
                        "apply_receipts": (*document.apply_receipts, receipt),
                    }
                )
            )
            return catalog, receipt, False

    def _apply_to_entries(
        self,
        current: tuple[ManagedCatalogEntry, ...],
        mutation: ManagedCatalogMutation,
    ) -> tuple[tuple[ManagedCatalogEntry, ...], str]:
        by_ref = {item.entry_ref: item for item in current}
        if isinstance(mutation, PutToolPackageMutation):
            entry = mutation.entry
            by_ref[entry.entry_ref] = entry
            entry_ref = entry.entry_ref
        elif isinstance(mutation, PutSkillMutation):
            content = mutation.content_utf8.encode("utf-8")
            if len(content) > _MAX_SKILL_BYTES:
                raise ManagedCatalogError("Skill content exceeds the managed asset limit")
            digest = hashlib.sha256(content).hexdigest()
            self._commit_skill_asset(digest=digest, content=content)
            entry = ManagedSkillEntry(
                entry_ref=mutation.entry_ref,
                desired_enabled=mutation.desired_enabled,
                skill_ref=mutation.skill_ref,
                display_name=mutation.display_name,
                description=mutation.description,
                content_asset_ref=f"skill-asset:sha256:{digest}",
                content_sha256=digest,
                content_bytes=len(content),
            )
            by_ref[entry.entry_ref] = entry
            entry_ref = entry.entry_ref
        elif isinstance(mutation, PutMCPMutation):
            entry = mutation.entry
            by_ref[entry.entry_ref] = entry
            entry_ref = entry.entry_ref
        elif isinstance(mutation, SetCatalogEntryEnabledMutation):
            entry_ref = mutation.entry_ref
            existing = by_ref.get(entry_ref)
            if existing is None:
                raise ManagedCatalogError("managed catalog entry does not exist")
            if existing.desired_enabled != mutation.desired_enabled:
                by_ref[entry_ref] = existing.model_copy(
                    update={"desired_enabled": mutation.desired_enabled}
                )
        else:
            entry_ref = mutation.entry_ref
            by_ref.pop(entry_ref, None)
        return tuple(sorted(by_ref.values(), key=lambda item: item.entry_ref)), entry_ref

    def _load_document(self) -> _ManagedCatalogAuthorityDocument:
        if not self.catalog_path.exists():
            raise ManagedCatalogError("managed catalog is not initialized")
        try:
            document = validate_json_value(
                _ManagedCatalogAuthorityDocument,
                read_json_object(self.catalog_path),
            )
        except ConfigError as error:
            raise ManagedCatalogError("managed catalog authority is invalid") from error
        for entry in document.catalog.entries:
            if isinstance(entry, ManagedSkillEntry):
                self._verify_skill_asset(entry)
        return document

    def _write_document(self, document: _ManagedCatalogAuthorityDocument) -> None:
        atomic_write_json(self.catalog_path, document.model_dump(mode="json"))

    def _skill_asset_path(self, digest: str) -> Path:
        return self.skill_asset_root / f"{digest}.md"

    def _commit_skill_asset(self, *, digest: str, content: bytes) -> None:
        path = self._skill_asset_path(digest)
        if path.exists():
            if _read_asset(path) != content:
                raise ManagedCatalogError("immutable Skill asset digest collision")
            return
        temporary_name: str | None = None
        try:
            path.parent.mkdir(parents=True, exist_ok=True)
            with tempfile.NamedTemporaryFile(
                "wb",
                dir=path.parent,
                prefix=f".{digest}.",
                suffix=".tmp",
                delete=False,
            ) as handle:
                temporary_name = handle.name
                handle.write(content)
                handle.flush()
                os.fsync(handle.fileno())
            try:
                os.chmod(temporary_name, 0o600)
            except OSError:
                pass
            try:
                os.rename(temporary_name, path)
                temporary_name = None
            except FileExistsError:
                if _read_asset(path) != content:
                    raise ManagedCatalogError("immutable Skill asset digest collision")
        except OSError as error:
            raise ManagedCatalogError("failed to commit immutable Skill asset") from error
        finally:
            if temporary_name is not None:
                Path(temporary_name).unlink(missing_ok=True)

    def _verify_skill_asset(self, entry: ManagedSkillEntry) -> None:
        content = _read_asset(self._skill_asset_path(entry.content_sha256))
        if (
            len(content) != entry.content_bytes
            or hashlib.sha256(content).hexdigest() != entry.content_sha256
        ):
            raise ManagedCatalogError("managed Skill asset does not match the catalog")


def _make_catalog(
    *,
    revision: int,
    entries: tuple[ManagedCatalogEntry, ...],
) -> ManagedCatalogSnapshot:
    payload = {
        "schema_version": MANAGED_CATALOG_SCHEMA_VERSION,
        "catalog_revision": revision,
        "entries": [item.model_dump(mode="json") for item in entries],
    }
    payload["catalog_sha256"] = canonical_sha256(payload)
    try:
        return validate_json_value(ManagedCatalogSnapshot, payload)
    except ConfigError as error:
        raise ManagedCatalogError("managed catalog snapshot is invalid") from error


def _make_receipt(
    *,
    command_ref: str,
    request_sha256: str,
    applied_at_unix_ms: int,
    mutation_kind: str,
    entry_ref: str,
    expected_revision: int,
    catalog: ManagedCatalogSnapshot,
    changed: bool,
) -> ManagedCatalogApplyReceipt:
    payload = {
        "schema_version": MANAGED_CATALOG_SCHEMA_VERSION,
        "command_ref": command_ref,
        "request_sha256": request_sha256,
        "applied_at_unix_ms": applied_at_unix_ms,
        "mutation_kind": mutation_kind,
        "entry_ref": entry_ref,
        "expected_revision": expected_revision,
        "previous_revision": expected_revision,
        "catalog_revision": catalog.catalog_revision,
        "catalog_sha256": catalog.catalog_sha256,
        "changed": changed,
    }
    payload["receipt_sha256"] = canonical_sha256(payload)
    try:
        return validate_json_value(ManagedCatalogApplyReceipt, payload)
    except ConfigError as error:
        raise ManagedCatalogError("managed catalog receipt is invalid") from error


def _read_asset(path: Path) -> bytes:
    try:
        return path.read_bytes()
    except OSError as error:
        raise ManagedCatalogError("managed Skill asset is unavailable") from error


def _validate_skill_content(value: str) -> None:
    try:
        encoded = value.encode("utf-8")
    except UnicodeEncodeError as error:
        raise ValueError("Skill content must be valid UTF-8") from error
    if not encoded or len(encoded) > _MAX_SKILL_BYTES or "\x00" in value:
        raise ValueError("Skill content is outside the managed text boundary")
    lowered = value.casefold()
    forbidden = (
        "-----begin private key-----",
        "-----begin rsa private key-----",
        "<script",
        "javascript:",
    )
    if value.startswith("#!") or any(marker in lowered for marker in forbidden):
        raise ValueError("Skill assets cannot contain executable or secret material")
    secret_assignment = re.compile(
        r"(?im)^\s*(?:api[_-]?key|access[_-]?token|secret|password)\s*[:=]\s*\S+"
    )
    if secret_assignment.search(value) is not None:
        raise ValueError("Skill assets cannot contain plaintext credentials")
