"""Data-only native packages. Discovery never executes a package or grants I/O."""

from __future__ import annotations

import hashlib
from io import BytesIO
import json
import re
import stat
from zipfile import BadZipFile, ZIP_DEFLATED, ZIP_STORED, ZipFile
from zlib import error as ZipDeflateError
from dataclasses import dataclass, field
from pathlib import Path
from types import MappingProxyType
from typing import TYPE_CHECKING, Annotated, Literal, Mapping

from pydantic import BaseModel, ConfigDict, Field, StringConstraints, field_validator, model_validator

from ..prompting.contributions import (
    MAX_CONTRIBUTION_BYTES, PromptContribution, PromptContributionSnapshot,
    PromptContributionSource, PromptMode, PromptSlot,
)
from ..prompting.materials import AgentRole
from ..store.store import _PinnedDirectoryAuthority, _read_pinned_regular_file
from .lifecycle import LifecycleDeclaration

if TYPE_CHECKING:
    from .interactive_page import PluginPageDefinition


MANIFEST_NAME = "yichen-plugin.json"
MAX_MANIFEST_BYTES = 64 * 1024
MAX_FILE_BYTES = 2 * 1024 * 1024
MAX_PACKAGE_BYTES = 8 * 1024 * 1024
MAX_FILES = 128
Identifier = Annotated[str, StringConstraints(pattern=r"^[a-z][a-z0-9_.-]{0,127}$")]
Version = Annotated[str, StringConstraints(pattern=r"^[a-zA-Z0-9][a-zA-Z0-9_.+-]{0,63}$")]
_RESERVED = re.compile(r"^(con|prn|aux|nul|com[0-9]|lpt[0-9])(?:\.|$)", re.IGNORECASE)


class PluginPackageError(ValueError):
    def __init__(self, code: str):
        self.code = code
        super().__init__(code)


def package_path(value: str) -> str:
    if (type(value) is not str or not 1 <= len(value) <= 240
            or any(ord(character) < 32 or ord(character) == 127 for character in value)
            or any(character in value for character in '\\:*?"<>|%#')
            or value.startswith("/") or value.endswith("/")):
        raise ValueError("invalid package asset path")
    parts = value.split("/")
    if any(part in ("", ".", "..") or part[-1:] in (".", " ")
           or _RESERVED.match(part) for part in parts):
        raise ValueError("invalid package asset component")
    return value


class _Strict(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True, frozen=True)


class PromptMaterial(_Strict):
    contribution_id: Identifier
    slot: Literal["project_instructions", "skill_summary", "task_context"]
    mode: Literal["task", "conversation"] = "conversation"
    roles: tuple[Literal["general", "research", "execution", "vision"], ...] = ("general",)
    material: str

    @field_validator("material")
    @classmethod
    def check_path(cls, value):
        return package_path(value)

    @field_validator("roles")
    @classmethod
    def check_roles(cls, value):
        if not value or len(value) != len(set(value)):
            raise ValueError("empty or repeated contribution roles")
        return value


class PluginDependency(_Strict):
    """Inert references; registry owners resolve availability and exact versions."""

    dependency_id: Identifier
    kind: Literal["plugin", "component", "tool_group", "mcp", "skill", "channel"]
    ref_id: Identifier
    version: Version | None = None
    resource_sha256: Annotated[str, StringConstraints(pattern=r"^[a-f0-9]{64}$")] | None = Field(
        default=None, exclude_if=lambda value: value is None)

    @model_validator(mode="after")
    def exact_resource(self):
        if self.resource_sha256 is not None and (self.kind != "mcp" or self.version is None
                or re.fullmatch(r"user\.tools\.[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)*", self.ref_id) is None):
            raise ValueError("an MCP dependency pin requires an exact owned Sequence ID and version")
        return self


class DeclarativePagePresentation(_Strict):
    kind: Literal["declarative"]
    asset: str

    @field_validator("asset")
    @classmethod
    def check_path(cls, value):
        return package_path(value)


class ComponentPagePresentation(_Strict):
    kind: Literal["component"]
    component_id: Identifier
    surface_id: Identifier


class PluginPageContribution(_Strict):
    page_id: Identifier
    display_name: str = Field(min_length=1, max_length=80)
    slot: Literal["plugin_settings", "external_channel_control", "workbench_plugin"]
    required_features: tuple[Identifier, ...] = Field(default=(), max_length=32)
    dependency_ids: tuple[Identifier, ...] = Field(default=(), max_length=32)
    presentation: Annotated[
        DeclarativePagePresentation | ComponentPagePresentation,
        Field(discriminator="kind"),
    ]

    @field_validator("page_id")
    @classmethod
    def check_id(cls, value):
        if value == "legacy":
            raise ValueError("reserved page identifier")
        return value

    @field_validator("display_name")
    @classmethod
    def check_display_name(cls, value):
        if not value.strip() or "\x00" in value:
            raise ValueError("invalid page display text")
        value.encode("utf-8")
        return value

    @field_validator("required_features", "dependency_ids")
    @classmethod
    def unique_references(cls, value):
        if len(value) != len(set(value)):
            raise ValueError("duplicate page requirement")
        return value

    @model_validator(mode="after")
    def check_presentation(self):
        if self.presentation.kind == "component" and self.slot != "workbench_plugin":
            raise ValueError("component presentation requires workbench_plugin slot")
        return self


class PluginManifest(_Strict):
    schema_id: Literal["yichen.llm_workbench.plugin.v1"]
    plugin_id: Identifier
    version: Version
    display_name: str = Field(min_length=1, max_length=80)
    description: str = Field(default="", max_length=512)
    files: tuple[str, ...] = Field(max_length=MAX_FILES)
    page: str | None = None
    interactive_page: str | None = None
    skills: tuple[str, ...] = Field(default=(), max_length=32)
    tool_packages: tuple[str, ...] = Field(default=(), max_length=16)
    mcp_configs: tuple[str, ...] = Field(default=(), max_length=16)
    prompt_contributions: tuple[PromptMaterial, ...] = Field(default=(), max_length=32)

    # Requirements only: host admission and live authorization are downstream.
    extension_api_version: Literal[1] | None = None
    data_schema_version: int = Field(default=1, strict=True, gt=0, le=(1 << 53) - 1)
    compatible_host_versions: tuple[Version, ...] = Field(default=(), max_length=16)
    requested_features: tuple[Identifier, ...] = Field(default=(), max_length=32)
    dependencies: tuple[PluginDependency, ...] = Field(default=(), max_length=32)
    pages: tuple[PluginPageContribution, ...] = Field(default=(), max_length=16)
    lifecycle: tuple[LifecycleDeclaration, ...] = Field(default=(), max_length=16)

    @field_validator("extension_api_version", mode="before")
    @classmethod
    def strict_extension_version(cls, value):
        # Literal[1] must not admit True or 1.0 through equality with 1.
        if value is not None and type(value) is not int:
            raise ValueError("invalid extension API version")
        return value

    @field_validator("compatible_host_versions", "requested_features")
    @classmethod
    def unique_extension_requirements(cls, value):
        # Versions are opaque exact strings, not ordered or normalized versions.
        if len(value) != len(set(value)):
            raise ValueError("duplicate extension requirement")
        return value

    @model_validator(mode="after")
    def check_assets(self):
        paths = tuple(package_path(path) for path in self.files)
        if (len({path.casefold() for path in paths}) != len(paths)
                or MANIFEST_NAME.casefold() in {path.casefold() for path in paths}):
            raise ValueError("duplicate or reserved package file")
        for path in paths:
            prefix = path.casefold() + "/"
            if any(other.casefold().startswith(prefix) for other in paths):
                raise ValueError("package file shadows directory")
        declared = set(paths)
        references = (*self.skills, *self.tool_packages, *self.mcp_configs,
                      *(item.material for item in self.prompt_contributions),
                      *(entry for entry in (self.page, self.interactive_page) if entry is not None),
                      *(item.presentation.asset for item in self.pages
                        if item.presentation.kind == "declarative"))
        if any(package_path(path) not in declared for path in references):
            raise ValueError("undeclared package asset")
        for items in (self.skills, self.tool_packages, self.mcp_configs):
            if len(set(items)) != len(items):
                raise ValueError("duplicate capability declaration")
        ids = [item.contribution_id for item in self.prompt_contributions]
        if len(set(ids)) != len(ids):
            raise ValueError("duplicate prompt contribution")
        if not references and not self.pages and not self.lifecycle:
            raise ValueError("package has no contribution or page")
        if self.page is not None and not self.page.lower().endswith((".html", ".htm")):
            raise ValueError("plugin page must be HTML")
        if self.interactive_page is not None and (self.page is not None or not self.interactive_page.lower().endswith(".json")):
            raise ValueError("interactive plugin page must be JSON and the only page")
        if not self.display_name.strip() or "\x00" in self.display_name + self.description:
            raise ValueError("invalid package display text")
        return self

    @model_validator(mode="after")
    def check_extensions(self):
        if (self.extension_api_version is None
                and (self.data_schema_version != 1 or self.compatible_host_versions
                     or self.requested_features or self.dependencies or self.pages or self.lifecycle)):
            raise ValueError("extension_api_version is required")
        if len({item.hook_id for item in self.lifecycle}) != len(self.lifecycle):
            raise ValueError("duplicate lifecycle hook identifier")
        dependencies = {item.dependency_id: item for item in self.dependencies}
        if len(dependencies) != len(self.dependencies):
            raise ValueError("duplicate dependency identifier")
        if len({item.page_id for item in self.pages}) != len(self.pages):
            raise ValueError("duplicate page identifier")
        if self.pages and (self.page is not None or self.interactive_page is not None):
            raise ValueError("extension pages cannot be combined with legacy pages")
        for page in self.pages:
            if any(ref not in dependencies for ref in page.dependency_ids):
                raise ValueError("unknown page dependency")
            required = tuple(dependencies[ref] for ref in page.dependency_ids)
            if (page.slot == "external_channel_control"
                    and not any(item.kind == "channel" for item in required)):
                raise ValueError("external channel page requires a channel dependency")
            presentation = page.presentation
            if (presentation.kind == "component" and not any(
                    item.kind == "component" and item.ref_id == presentation.component_id
                    for item in required)):
                raise ValueError("component page requires its component dependency")
        return self


def _unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise PluginPackageError("plugin_manifest_duplicate_key")
        result[key] = value
    return result


def parse_manifest(content: bytes) -> PluginManifest:
    if type(content) is not bytes or not 1 <= len(content) <= MAX_MANIFEST_BYTES:
        raise PluginPackageError("plugin_manifest_size")
    try:
        json.loads(content, object_pairs_hook=_unique_object,
                   parse_constant=lambda _: (_ for _ in ()).throw(ValueError("nonfinite JSON")))
        return PluginManifest.model_validate_json(content)
    except PluginPackageError:
        raise
    except (ValueError, UnicodeError, RecursionError):
        raise PluginPackageError("plugin_manifest_invalid") from None


@dataclass(frozen=True, slots=True)
class PluginPackage:
    manifest: PluginManifest
    digest: str
    files: Mapping[str, bytes] = field(repr=False)
    interactive_page: PluginPageDefinition | None = field(default=None, repr=False)
    page_definitions: Mapping[str, PluginPageDefinition] = field(default_factory=dict, repr=False)

    def __post_init__(self) -> None:
        # Copy even when a caller constructs/replaces a snapshot with a mutable map.
        object.__setattr__(self, "page_definitions", MappingProxyType(dict(self.page_definitions)))

    def prompt_materials(self) -> tuple[PromptContribution, ...]:
        source = PromptContributionSource(self.manifest.plugin_id, self.manifest.version, self.digest)
        return tuple(
            PromptContribution(
                source, item.contribution_id, PromptSlot(item.slot), PromptMode(item.mode),
                tuple(AgentRole(role) for role in item.roles), self.files[item.material].decode("utf-8"),
            ) for item in self.manifest.prompt_contributions
        )

    def contributions(self) -> PromptContributionSnapshot:
        return PromptContributionSnapshot(self.prompt_materials())


def load_package(root: Path) -> PluginPackage:
    """Capture only declared regular assets beneath an already selected directory."""
    root = Path(root).absolute()
    try:
        with _PinnedDirectoryAuthority((root,)):
            manifest_bytes = _read_pinned_regular_file(root / MANIFEST_NAME, max_bytes=MAX_MANIFEST_BYTES)
            manifest = parse_manifest(manifest_bytes)
            directories = {root.joinpath(*path.split("/")).parent for path in manifest.files}
            contents = {MANIFEST_NAME: manifest_bytes}
            size = len(manifest_bytes)
            if manifest.files:
                with _PinnedDirectoryAuthority(sorted(directories)):
                    for relative in sorted(manifest.files):
                        content = _read_pinned_regular_file(root.joinpath(*relative.split("/")), max_bytes=MAX_FILE_BYTES)
                        size += len(content)
                        if size > MAX_PACKAGE_BYTES:
                            raise PluginPackageError("plugin_package_size")
                        contents[relative] = content
            return _seal_package(manifest, contents)
    except PluginPackageError:
        raise
    except (OSError, ValueError, UnicodeError, RuntimeError):
        raise PluginPackageError("plugin_package_unreadable") from None


def package_from_files(contents: Mapping[str, bytes]) -> PluginPackage:
    """Revalidate a captured owner snapshot; never extract or access its paths."""
    try:
        return _seal_package(parse_manifest(contents[MANIFEST_NAME]), dict(contents))
    except PluginPackageError:
        raise
    except (KeyError, ValueError, UnicodeError):
        raise PluginPackageError("plugin_package_unreadable") from None


def load_archive(content: bytes) -> PluginPackage:
    """Capture an acquired native plugin ZIP without extracting any file."""
    if type(content) is not bytes or not 1 <= len(content) <= MAX_PACKAGE_BYTES:
        raise PluginPackageError("plugin_package_size")
    try:
        with ZipFile(BytesIO(content)) as archive:
            entries = archive.infolist()
            if len(entries) > MAX_FILES * 4:
                raise PluginPackageError("plugin_package_size")
            files = {}
            names = set()
            total = 0
            for item in entries:
                is_dir = item.is_dir()
                name = package_path(item.filename[:-1] if is_dir else item.filename)
                folded = name.casefold()
                kind = stat.S_IFMT(item.external_attr >> 16)
                if (item.orig_filename != item.filename or folded in names
                        or kind not in (0, stat.S_IFDIR if is_dir else stat.S_IFREG)
                        or item.flag_bits & 1 or item.compress_type not in (ZIP_STORED, ZIP_DEFLATED)):
                    raise PluginPackageError("plugin_archive_invalid")
                names.add(folded)
                if not is_dir:
                    limit = MAX_MANIFEST_BYTES if name == MANIFEST_NAME else MAX_FILE_BYTES
                    if not 0 <= item.file_size <= limit:
                        raise PluginPackageError("plugin_package_size")
                    total += item.file_size
                    if total > MAX_PACKAGE_BYTES or len(files) >= MAX_FILES + 1:
                        raise PluginPackageError("plugin_package_size")
                    files[name] = item
                elif item.file_size:
                    raise PluginPackageError("plugin_archive_invalid")
            manifest = files.get(MANIFEST_NAME)
            if manifest is None:
                raise PluginPackageError("plugin_manifest_invalid")
            raw = archive.read(manifest)
            model = parse_manifest(raw)
            if set(files) != {MANIFEST_NAME, *model.files}:
                raise PluginPackageError("plugin_archive_unlisted_asset")
            contents = {MANIFEST_NAME: raw}
            for name in model.files:
                item = files[name]
                with archive.open(item) as stream:
                    data = stream.read(item.file_size + 1)
                if len(data) != item.file_size:
                    raise PluginPackageError("plugin_archive_invalid")
                contents[name] = data
            return _seal_package(model, contents)
    except PluginPackageError:
        raise
    except (BadZipFile, ZipDeflateError, OSError, RuntimeError, ValueError, UnicodeError):
        raise PluginPackageError("plugin_archive_invalid") from None


def _seal_package(manifest: PluginManifest, contents: dict[str, bytes]) -> PluginPackage:
    if (set(contents) != {MANIFEST_NAME, *manifest.files} or any(
            type(content) is not bytes or len(content) > MAX_FILE_BYTES for content in contents.values())
            or sum(len(content) for content in contents.values()) > MAX_PACKAGE_BYTES):
        raise PluginPackageError("plugin_package_size")
    for item in manifest.prompt_contributions:
        if len(contents[item.material]) > MAX_CONTRIBUTION_BYTES:
            raise PluginPackageError("plugin_prompt_size")
    for path in manifest.skills:
        text = contents[path].decode("utf-8")
        if not text.strip() or "\x00" in text:
            raise PluginPackageError("plugin_skill_invalid")
    # Include names, lengths and bytes, not absolute locations or inferred trust.
    digest = hashlib.sha256()
    for name, content in sorted(contents.items()):
        encoded = name.encode("utf-8")
        digest.update(len(encoded).to_bytes(4, "big"))
        digest.update(encoded)
        digest.update(len(content).to_bytes(8, "big"))
        digest.update(content)
    page_assets = {
        page.page_id: page.presentation.asset for page in manifest.pages
        if page.presentation.kind == "declarative"
    }
    if manifest.interactive_page is not None:
        page_assets["legacy"] = manifest.interactive_page
    page_definitions = {}
    if page_assets:
        from .interactive_page import parse_interactive_page

        page_definitions = {page_id: parse_interactive_page(contents[path])
                            for page_id, path in page_assets.items()}
    interactive_page = page_definitions.get("legacy")
    package = PluginPackage(manifest, digest.hexdigest(), MappingProxyType(contents),
                            interactive_page, page_definitions)
    package.contributions()
    if manifest.page is not None:
        contents[manifest.page].decode("utf-8")
    return package
