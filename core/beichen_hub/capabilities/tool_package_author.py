"""One durable provider: immutable candidates, CAS heads and operation receipts."""
from __future__ import annotations

import json
import sqlite3
import threading
from collections.abc import Callable, Mapping
from contextlib import AbstractContextManager, ExitStack, closing
from dataclasses import dataclass, field
from pathlib import Path
from types import MappingProxyType
from typing import Any
from uuid import uuid4

from core.shared.project_bound_skill_wire import bound_skill_package

from ..contracts import (
    CapabilityDefinition, CapabilityExposureMode, CapabilityTargetKind,
    canonical_json_hash, utc_now,
)
from ..errors import HUB_CAPABILITY_REGISTRY_INVALID, HubRuntimeError
from ..sequence_protocol.package import ProtocolPackageStore
from ..sequence_protocol.package_archive import MAX_PACKAGE_BYTES, hash_bytes, read_owned_file
from ..sequence_protocol.package_manifest import PackageRequirement
from ..sequence_protocol.package_materials import (
    TextMaterial, current_attachment_bytes, declared_materials,
)
from ..xingshi_graph.sqlite_database import sqlite_file_uri
from .provider import CapabilityRegistration, ToolExecutionContext
from .tool_package_contracts import (
    AUTHORED_BEHAVIOR_PATH, AUTHORED_PACKAGE_ID, OwnerBindingResolution, OwnerEffectProfile,
    ToolBinding, ToolBindingIssue, ToolBindingKind, ToolBindingResolver,
    ToolPackageDefinition, ToolPackageManifest,
)
from .tool_package_storage import load_tool_candidate, tool_candidate_summary


REVISION_CONFLICT = "beichen.tool_package_revision_conflict"
BINDING_BLOCKED = "beichen.tool_package_binding_blocked"
OPERATION_CONFLICT = "beichen.tool_package_operation_conflict"


@dataclass(frozen=True, slots=True)
class _AcceptedOwnedHead:
    candidate_id: str
    revision: int
    registration_id: str
    accepted: CapabilityDefinition
    definition: ToolPackageDefinition
    manifest: ToolPackageManifest
    materials: Mapping[str, bytes] = field(repr=False, compare=False)


@dataclass(frozen=True, slots=True)
class _StagedWorkbenchRevision:
    candidate_id: str
    definition: ToolPackageDefinition
    manifest: ToolPackageManifest
    accepted: CapabilityDefinition
    catalog_generation: int


class ToolPackageAuthor:
    provider_id = "host_authored_tool_packages"

    def __init__(
        self, root: str | Path, *, package_store: ProtocolPackageStore | None = None,
        binding_resolver: ToolBindingResolver | None = None, disclosures: Any = None,
        artifact_root: str | Path | None = None,
    ) -> None:
        from .tool_package_provider import CurrentToolBindingResolver
        self.root = Path(root)
        self.store = package_store or ProtocolPackageStore(self.root / "candidates")
        self.binding_resolver = binding_resolver or CurrentToolBindingResolver()
        self.disclosures = disclosures
        self.artifact_root = Path(artifact_root) if artifact_root is not None else self.root / "artifacts"
        self.registry: Any = None
        self._lock = threading.RLock()

    @property
    def database_path(self) -> Path:
        return self.root / "registrations.sqlite3"

    def _connect(self) -> sqlite3.Connection:
        self.root.mkdir(parents=True, exist_ok=True)
        connection = sqlite3.connect(self.database_path, timeout=10.0)
        connection.execute("CREATE TABLE IF NOT EXISTS heads (package_id TEXT PRIMARY KEY, candidate_id TEXT NOT NULL, version TEXT NOT NULL, revision INTEGER NOT NULL, withdrawn INTEGER NOT NULL CHECK(withdrawn IN (0,1)), accepted_definition_json TEXT NOT NULL, registration_id TEXT NOT NULL, updated_at TEXT NOT NULL)")
        connection.execute("CREATE TABLE IF NOT EXISTS versions (package_id TEXT NOT NULL, version TEXT NOT NULL, candidate_id TEXT NOT NULL, registration_id TEXT NOT NULL UNIQUE, revision INTEGER NOT NULL, operation_id TEXT NOT NULL UNIQUE, registered_at TEXT NOT NULL, PRIMARY KEY(package_id, version))")
        connection.execute("CREATE TABLE IF NOT EXISTS operations (operation_id TEXT PRIMARY KEY, action TEXT NOT NULL, fingerprint TEXT NOT NULL, result_json TEXT NOT NULL)")
        connection.commit()
        return connection

    def _read(self, sql: str, parameters: tuple[Any, ...] = ()) -> list[tuple[Any, ...]]:
        if not self.database_path.exists():
            return []
        uri = sqlite_file_uri(self.database_path) + "?mode=ro"
        with closing(sqlite3.connect(uri, uri=True, timeout=10.0)) as connection:
            return connection.execute(sql, parameters).fetchall()

    def _head(self, package_id: str) -> tuple[Any, ...] | None:
        rows = self._read("SELECT candidate_id, version, revision, withdrawn, accepted_definition_json, registration_id, updated_at FROM heads WHERE package_id=?", (package_id,))
        return rows[0] if rows else None

    @staticmethod
    def _operation_id(context: ToolExecutionContext) -> str:
        identity = str(context.current_execution_id or "")
        if not identity:
            raise ValueError("Package writes require the original executor-owned operation identity")
        return identity

    @staticmethod
    def _checked_operation(row: tuple[Any, ...], action: str, fingerprint: str) -> dict[str, Any]:
        if row[0] != action or row[1] != fingerprint:
            raise HubRuntimeError(OPERATION_CONFLICT, "The trusted operation is already bound to different package input.")
        return json.loads(row[2])

    def _previous_operation(self, operation: str, action: str, fingerprint: str) -> dict[str, Any] | None:
        rows = self._read("SELECT action, fingerprint, result_json FROM operations WHERE operation_id=?", (operation,))
        return self._checked_operation(rows[0], action, fingerprint) if rows else None

    @staticmethod
    def _save_operation(
        connection: sqlite3.Connection, operation: str, action: str, fingerprint: str,
        result: dict[str, Any], committed_at: str,
    ) -> dict[str, Any]:
        result = {**result, "operation_id": operation, "committed_at": committed_at}
        receipt = {
            "receipt_id": f"toolop_{uuid4().hex}", "owner_id": "beichen.tools.author",
            "effect_identity": f"tool_author:{action}:{operation}", "committed_at": committed_at,
            "result_ref": f"tool_package:{result['package_id']}:{result.get('revision', result['candidate_id'])}",
            "result_hash": canonical_json_hash(result),
        }
        result["_effect_receipt"] = receipt
        connection.execute("INSERT INTO operations VALUES (?, ?, ?, ?)",
                           (operation, action, fingerprint, json.dumps(result, ensure_ascii=False, sort_keys=True)))
        return result

    def _candidate_operation(self, action: str, fingerprint: str, result: dict[str, Any], context: ToolExecutionContext) -> dict[str, Any]:
        operation = self._operation_id(context)
        with self._lock, closing(self._connect()) as connection, connection:
            connection.execute("BEGIN IMMEDIATE")
            previous = connection.execute("SELECT action, fingerprint, result_json FROM operations WHERE operation_id=?", (operation,)).fetchone()
            if previous is not None:
                return self._checked_operation(previous, action, fingerprint)
            return self._save_operation(connection, operation, action, fingerprint, result, utc_now().isoformat())

    def create(self, arguments: dict[str, Any], context: ToolExecutionContext) -> dict[str, Any]:
        self._operation_id(context)
        if set(arguments) - {"definition", "materials", "text_materials", "script_text", "required_paths", "requirements"}:
            raise ValueError("Tool author requests cannot select handlers, authority or arbitrary paths")
        definition = ToolPackageDefinition.model_validate(arguments["definition"])
        self._assert_generic_package(definition.package_id)
        generated = None
        if "script_text" in arguments:
            text = arguments["script_text"]
            if definition.binding.kind != ToolBindingKind.SCRIPT or not isinstance(text, str):
                raise ValueError("Generated script_text is allowed only for the managed SCRIPT profile")
            generated = TextMaterial(path=definition.binding.material_path, text=text)
        materials = declared_materials(context, attachments=arguments.get("materials", []),
            texts=arguments.get("text_materials", []), generated_text=generated)
        requirements = [PackageRequirement.model_validate(item) for item in arguments.get("requirements", [])]
        fingerprint = canonical_json_hash({
            "definition": definition.model_dump(mode="json"),
            "materials": {name: hash_bytes(data) for name, data in sorted(materials.items())},
            "required_paths": arguments.get("required_paths", []),
            "requirements": [item.model_dump(mode="json") for item in requirements],
        })
        previous = self._previous_operation(self._operation_id(context), "create", fingerprint)
        if previous is not None:
            return previous
        manifest, path = self.store.save_tool_candidate(definition, materials=materials,
            required_paths=arguments.get("required_paths", []), requirements=requirements)
        result = tool_candidate_summary(manifest, path.name)
        result["validation_performed"] = False
        return self._candidate_operation("create", fingerprint, result, context)

    def import_attachment(self, attachment_id: str, context: ToolExecutionContext) -> dict[str, Any]:
        self._operation_id(context)
        data = current_attachment_bytes(context, attachment_id, max_bytes=MAX_PACKAGE_BYTES)
        previous = self._previous_operation(self._operation_id(context), "import", hash_bytes(data))
        if previous is not None:
            return previous
        manifest, path = self.store.import_tool_package_zip(data)
        result = tool_candidate_summary(manifest, path.name)
        result.update(state="imported", validation_performed=False, auto_registered=False)
        return self._candidate_operation("import", hash_bytes(data), result, context)

    def inspect(self, candidate_id: str, context: ToolExecutionContext | None = None) -> dict[str, Any]:
        del context
        definition, manifest, files = load_tool_candidate(self.store, candidate_id)
        self._assert_generic_package(definition.package_id)
        from .tool_package_preparation import inspect_binding_preparation
        result = tool_candidate_summary(manifest, candidate_id)
        head = self._head(definition.package_id)
        historic = self._read("SELECT registration_id, revision, registered_at FROM versions WHERE package_id=? AND version=? AND candidate_id=?",
                             (definition.package_id, definition.version, candidate_id))
        active = head is not None and head[0] == candidate_id and not head[3]
        result.update(definition=definition.model_dump(mode="json"), binding=definition.binding.model_dump(mode="json"),
                      binding_hash=self.binding_hash(definition, manifest), validation_performed=False,
                      registered=active, previously_registered=bool(historic), withdrawn=bool(head and head[3]),
                      current_revision=head[2] if head else None, current_version=head[1] if head else None,
                      catalog_loaded=self._catalog_contains(definition.package_id, candidate_id) if active else False)
        result["binding_preparation"] = inspect_binding_preparation(definition, manifest, files, self.binding_resolver)
        if historic:
            result.update(registration_id=historic[0][0], registration_revision=historic[0][1], registered_at=historic[0][2])
            result["state"] = "registered" if active else "withdrawn" if head and head[3] else "superseded"
        return result

    def prepare(self, candidate_id: str, version: str | None, context: ToolExecutionContext) -> dict[str, Any]:
        from .tool_package_preparation import prepare_binding_materials

        operation = self._operation_id(context)
        definition, manifest, files = load_tool_candidate(self.store, candidate_id)
        self._assert_generic_package(definition.package_id)
        if version is not None:
            definition = ToolPackageDefinition.model_validate({**definition.model_dump(mode="json"), "version": version})
        fingerprint = canonical_json_hash({"candidate_id": candidate_id, "version": version})
        previous = self._previous_operation(operation, "prepare", fingerprint)
        if previous is not None:
            return previous
        if self._read("SELECT 1 FROM versions WHERE package_id=? AND version=?",
                      (definition.package_id, definition.version)):
            raise ValueError("Published versions are immutable; preparation requires an explicit new package version")
        prepared, materials, pin = prepare_binding_materials(definition, manifest, files, self.binding_resolver, context)
        prepared_manifest, path = self.store.save_tool_candidate(prepared, materials=materials,
            required_paths=manifest.required_paths, requirements=manifest.requirements)
        if prepared.binding.kind == ToolBindingKind.SCRIPT:
            pin["owner_pin"] = {**pin["owner_pin"], "manifest_hash": prepared_manifest.manifest_hash}
        result = tool_candidate_summary(prepared_manifest, path.name)
        result.update(prepared=True, prepared_from_candidate_id=candidate_id,
            definition=prepared.model_dump(mode="json"), binding=prepared.binding.model_dump(mode="json"),
            binding_hash=self.binding_hash(prepared, prepared_manifest), owner_binding_pin=pin,
            validation_performed=False, auto_registered=False, candidate_unchanged=path.name == candidate_id)
        if prepared.binding.kind in {ToolBindingKind.SCRIPT, ToolBindingKind.SKILL, ToolBindingKind.MCP}:
            from ..sequence_protocol.material_execution import material_execution_ref
            result["material_ref"] = material_execution_ref(prepared, prepared_manifest).model_dump(mode="json")
        return self._candidate_operation("prepare", fingerprint, result, context)

    def _disclosure_issues(self, definition: ToolPackageDefinition, context: ToolExecutionContext | None) -> list[ToolBindingIssue]:
        if definition.binding.kind not in {ToolBindingKind.TOOL, ToolBindingKind.PROTOCOL}:
            return []
        kind = CapabilityTargetKind.TOOL if definition.binding.kind == ToolBindingKind.TOOL else CapabilityTargetKind.ABILITY_PROTOCOL
        if context is None or self.disclosures is None:
            return [ToolBindingIssue("binding_definition_not_described", definition.binding.ref_id,
                                     "Describe the exact referenced owner in this work thread before registration.")]
        catalog = context.catalog_snapshot
        receipts = self.disclosures.list_eligible_definition_receipts(
            run_id=context.run_id, logical_work_thread=context.logical_work_thread,
            work_mode_id=context.work_mode.definition.mode_id, control_mode=context.control_mode,
            catalog_generation=catalog.generation, catalog_hash=catalog.catalog_hash,
        )
        match = next((item for item in receipts if item.target_kind == kind and item.target_id == definition.binding.ref_id
                      and (kind == CapabilityTargetKind.ABILITY_PROTOCOL
                           or item.definition_hash == definition.binding.definition_hash)), None)
        return [] if match is not None else [ToolBindingIssue("binding_definition_not_described", definition.binding.ref_id,
                                                           "A current exact D2 owner definition is required for registration.")]

    def validate(self, candidate_id: str, context: ToolExecutionContext | None) -> dict[str, Any]:
        definition, manifest, files = load_tool_candidate(self.store, candidate_id)
        result = self.inspect(candidate_id)
        resolution = self.binding_resolver.resolve(definition=definition, manifest=manifest, materials=files, context=context)
        issues = [*resolution.issues, *self._disclosure_issues(definition, context)]
        if not manifest.content_complete:
            issues.extend(ToolBindingIssue("material_missing", name, "A required owned material is absent.") for name in manifest.missing_materials)
        if context is not None and self.registry is not None and context.catalog_snapshot.generation != self.registry.generation:
            issues.append(ToolBindingIssue("catalog_stale", definition.binding.ref_id, "Refresh discovery and exact owner D2 after the catalog changes."))
        collision = self._identity_collision(definition, context)
        if collision is not None:
            issues.append(collision)
        admissible = resolution.execution_admissible and manifest.content_complete and not issues
        result.update(validation_performed=True, content_complete=manifest.content_complete,
                      references_resolved=resolution.references_resolved, owner_available=resolution.owner_available,
                      execution_admissible=admissible, valid=admissible,
                      runtime_dependencies_verified=resolution.references_resolved and resolution.owner_available and not resolution.issues,
                      reason_code="tool_binding_admissible" if admissible else issues[0].reason_code if issues else BINDING_BLOCKED,
                      issues=[item.public() for item in issues], profile="managed_tool_package_v1")
        return result

    def _identity_collision(self, definition: ToolPackageDefinition, context: ToolExecutionContext | None) -> ToolBindingIssue | None:
        if context is None:
            return None
        owned = {row[0] for row in self._read("SELECT package_id FROM heads")}
        for current in context.catalog_snapshot.capabilities:
            if current.capability_id == definition.package_id and current.capability_id not in owned:
                return ToolBindingIssue("capability_id_conflict", definition.package_id, "This capability ID belongs to another provider.")
            if current.llm_name == definition.llm_name and current.capability_id != definition.package_id:
                return ToolBindingIssue("llm_name_conflict", definition.llm_name, "The LLM name belongs to another current capability.")
        for package_id, candidate_id in self._read("SELECT package_id, candidate_id FROM heads"):
            existing, _, _ = load_tool_candidate(self.store, candidate_id)
            if package_id != definition.package_id and existing.llm_name == definition.llm_name:
                return ToolBindingIssue("llm_name_conflict", definition.llm_name, "The LLM name is reserved by another durable package head.")
        return None

    @staticmethod
    def binding_hash(definition: ToolPackageDefinition, manifest: ToolPackageManifest) -> str:
        return canonical_json_hash({"binding": definition.binding.model_dump(mode="json"), "manifest_hash": manifest.manifest_hash})

    @staticmethod
    def _assert_generic_package(package_id: str) -> None:
        if bound_skill_package(package_id):
            raise HubRuntimeError(BINDING_BLOCKED, "Project Skills are managed only by their original project owner.")

    @staticmethod
    def derive_definition(definition: ToolPackageDefinition, manifest: ToolPackageManifest, profile: OwnerEffectProfile) -> CapabilityDefinition:
        pin = {"kind": definition.binding.kind.value, "ref_id": definition.binding.ref_id,
               "version": definition.binding.version, "definition_hash": definition.binding.definition_hash,
               "package_version": definition.version, "binding_hash": ToolPackageAuthor.binding_hash(definition, manifest)}
        description = f"{definition.display_name}: {definition.description}\nAccepted binding: " + json.dumps(pin, ensure_ascii=False, sort_keys=True, separators=(",", ":"))
        return CapabilityDefinition(capability_id=definition.package_id, llm_name=definition.llm_name,
            description=description, package_id=AUTHORED_PACKAGE_ID, behavior_path=AUTHORED_BEHAVIOR_PATH,
            input_schema=definition.input_schema, output_schema=definition.output_schema,
            side_effect=profile.side_effect, canonical_action_ref=profile.canonical_action_ref,
            access_profile=profile.access_profile, failure_policy=profile.failure_policy,
            timeout_seconds=profile.timeout_seconds, allowed_control_modes=profile.allowed_control_modes,
            strict=False, exposure_mode=(CapabilityExposureMode.CONTEXTUAL if bound_skill_package(definition.package_id)
                                         else CapabilityExposureMode.DISCOVERABLE))

    @staticmethod
    def _check_expected_revision(expected_revision: int | None) -> None:
        if expected_revision is not None and (isinstance(expected_revision, bool) or not isinstance(expected_revision, int) or expected_revision < 1):
            raise ValueError("Expected revision must be an exact positive integer")

    def register(self, candidate_id: str, expected_revision: int | None, context: ToolExecutionContext) -> dict[str, Any]:
        operation = self._operation_id(context)
        self._check_expected_revision(expected_revision)
        fingerprint = canonical_json_hash({"candidate_id": candidate_id, "expected_revision": expected_revision})
        previous = self._previous_operation(operation, "register", fingerprint)
        if previous is not None:
            return self._reload_result(previous)
        definition, manifest, files = load_tool_candidate(self.store, candidate_id)
        self._assert_generic_package(definition.package_id)
        admission_receipt = None
        if definition.binding.kind == ToolBindingKind.MCP:
            from ..sequence_protocol.managed_mcp_owner import ManagedMcpOwner

            owner = getattr(self.binding_resolver, "mcp_owner", None)
            if isinstance(owner, ManagedMcpOwner):
                head = self._head(definition.package_id)
                if ((head is None and expected_revision is not None)
                        or (head is not None and expected_revision != head[2])
                        or self._read("SELECT 1 FROM versions WHERE package_id=? AND version=?",
                                      (definition.package_id, definition.version))):
                    raise HubRuntimeError(REVISION_CONFLICT, "Refresh the exact current head or create a new immutable tool version before MCP admission.")
                if head is not None and CapabilityDefinition.model_validate_json(head[4]).llm_name != definition.llm_name:
                    raise ValueError("A package's accepted LLM name is immutable")
                collision = self._identity_collision(definition, context)
                if (not manifest.content_complete or collision is not None
                        or (self.registry is not None and context.catalog_snapshot.generation != self.registry.generation)):
                    raise HubRuntimeError(BINDING_BLOCKED, "The inert package/head/catalog checks failed before MCP admission.")
                # Only explicit register may initialize/list the exact connection.
                # Import, passive resolve, inspect and startup never launch it.
                resolution = owner.admit_candidate(definition=definition, manifest=manifest,
                                                    materials=files, context=context, rediscover_stale_binding=True)
                if not resolution.execution_admissible:
                    raise HubRuntimeError(BINDING_BLOCKED, "The MCP registration admission was not accepted.",
                        details={"issues": [item.public() for item in resolution.issues]})
                admission_receipt = owner.candidate_admission_receipt(definition=definition, materials=files)
        checked = self.validate(candidate_id, context)
        if not checked["valid"]:
            raise HubRuntimeError(BINDING_BLOCKED, "The tool binding is not admissible for registration.",
                details={"validation": checked, **({"mcp_admission_receipt": admission_receipt} if admission_receipt is not None else {})})
        resolution = self.binding_resolver.resolve(definition=definition, manifest=manifest, materials=files, context=context)
        if not resolution.execution_admissible or resolution.effect_profile is None:
            raise HubRuntimeError(BINDING_BLOCKED, "The owner changed before registration.",
                details={"mcp_admission_receipt": admission_receipt} if admission_receipt is not None else None)
        accepted = self.derive_definition(definition, manifest, resolution.effect_profile)
        return self._commit_registration(candidate_id, definition, manifest, accepted, expected_revision,
            operation, fingerprint, catalog_generation=context.catalog_snapshot.generation,
            admission_receipt=admission_receipt)

    def _commit_registration(
        self, candidate_id: str, definition: ToolPackageDefinition, manifest: ToolPackageManifest,
        accepted: CapabilityDefinition, expected_revision: int | None, operation: str, fingerprint: str, *,
        catalog_generation: int, admission_receipt: dict[str, Any] | None = None,
        revision_source: dict[str, Any] | None = None, commit_scope: Callable[[], AbstractContextManager] | None = None,
        project_source: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        if bound_skill_package(definition.package_id):
            raise HubRuntimeError(BINDING_BLOCKED, "Project bindings are managed only by their original project owner.")
        with self._lock, closing(self._connect()) as connection, connection, ExitStack() as fences:
            connection.execute("BEGIN IMMEDIATE")
            row = connection.execute("SELECT action, fingerprint, result_json FROM operations WHERE operation_id=?", (operation,)).fetchone()
            if row is not None:
                result = self._checked_operation(row, "register", fingerprint)
            else:
                if self.registry is not None and catalog_generation != self.registry.generation:
                    raise HubRuntimeError(BINDING_BLOCKED, "The catalog changed before the atomic registration commit.",
                        details={"mcp_admission_receipt": admission_receipt} if admission_receipt is not None else None)
                for other_id, other_json in connection.execute("SELECT package_id, accepted_definition_json FROM heads"):
                    if other_id != definition.package_id and CapabilityDefinition.model_validate_json(other_json).llm_name == definition.llm_name:
                        raise HubRuntimeError(REVISION_CONFLICT, "This LLM name is reserved by another durable package.",
                            details={"mcp_admission_receipt": admission_receipt} if admission_receipt is not None else None)
                head = connection.execute("SELECT version, revision FROM heads WHERE package_id=?", (definition.package_id,)).fetchone()
                if (head is None and expected_revision is not None) or (head is not None and expected_revision != head[1]):
                    raise HubRuntimeError(REVISION_CONFLICT, "The tool package revision changed; read the current durable head before updating.",
                        details={"mcp_admission_receipt": admission_receipt} if admission_receipt is not None else None)
                if connection.execute("SELECT 1 FROM versions WHERE package_id=? AND version=?", (definition.package_id, definition.version)).fetchone():
                    raise HubRuntimeError(REVISION_CONFLICT, "An accepted tool version can never be reused; create a new immutable version.",
                        details={"mcp_admission_receipt": admission_receipt} if admission_receipt is not None else None)
                if head is not None:
                    original = connection.execute("SELECT accepted_definition_json FROM heads WHERE package_id=?", (definition.package_id,)).fetchone()
                    if CapabilityDefinition.model_validate_json(original[0]).llm_name != definition.llm_name:
                        raise ValueError("A package's accepted LLM name is immutable")
                if commit_scope is not None:
                    fences.enter_context(commit_scope())
                revision = (head[1] if head is not None else 0) + 1
                scopes = {key: value for key, value in {
                    "mcp_admission_receipt": admission_receipt, "workbench_revision_source": revision_source,
                    "project_navigation_source": project_source}.items() if value is not None}
                result = self._insert_registration(connection, candidate_id, definition, manifest, accepted,
                    revision, operation, fingerprint, scopes)
                # Keep the native revocation fence through the actual SQLite
                # publication, not only the call that checked the grant.
                if commit_scope is not None:
                    connection.commit()
        return self._reload_result(result)

    def _insert_registration(self, connection, candidate_id, definition, manifest, accepted,
                             revision, operation, fingerprint, scopes):
        """Insert one verified head inside the caller's already-fenced owner transaction."""
        registered_at = utc_now().isoformat()
        registration_id = f"toolreg_{uuid4().hex}"
        connection.execute("INSERT INTO versions VALUES (?, ?, ?, ?, ?, ?, ?)",
            (definition.package_id, definition.version, candidate_id, registration_id, revision, operation, registered_at))
        connection.execute("INSERT INTO heads VALUES (?, ?, ?, ?, 0, ?, ?, ?) ON CONFLICT(package_id) DO UPDATE SET candidate_id=excluded.candidate_id, version=excluded.version, revision=excluded.revision, withdrawn=0, accepted_definition_json=excluded.accepted_definition_json, registration_id=excluded.registration_id, updated_at=excluded.updated_at",
            (definition.package_id, candidate_id, definition.version, revision, accepted.model_dump_json(), registration_id, registered_at))
        result = {"candidate_id": candidate_id, "package_id": definition.package_id, "version": definition.version,
                  "manifest_hash": manifest.manifest_hash, "registration_id": registration_id,
                  "binding_hash": self.binding_hash(definition, manifest),
                  "revision": revision, "registered_at": registered_at,
                  "accepted_definition_hash": accepted.definition_hash, "registered": True, **scopes}
        return self._save_operation(connection, operation, "register", fingerprint, result, registered_at)

    def _stage_workbench_revision(
        self, *, base: _AcceptedOwnedHead, files: dict[str, bytes], candidate_sha256: str,
        authorize: Callable[[], None],
    ) -> _StagedWorkbenchRevision:
        """Verify all pinned material and preserve an inert copy, without any effect dispatch."""
        from .tool_package_storage import _save_files, _verify_files

        definition, manifest = _verify_files(files)
        before = base.definition
        if bound_skill_package(before.package_id):
            raise HubRuntimeError(BINDING_BLOCKED, "Project bindings are managed only by their original project owner.")
        registry = self.registry
        if (registry is None or candidate_sha256 != manifest.manifest_hash or not manifest.content_complete
                or definition.package_id != before.package_id or definition.llm_name != before.llm_name
                or definition.binding.kind != before.binding.kind or definition.version == before.version):
            raise HubRuntimeError(BINDING_BLOCKED, "Not an exact immutable revision of the original author head.")
        generation = registry.generation
        profile = None
        if definition.binding.kind == ToolBindingKind.TOOL:
            if definition.binding != before.binding:
                raise HubRuntimeError(BINDING_BLOCKED, "A different forwarding owner requires original description and registration.")
            resolution = self.binding_resolver.resolve_tool_contract(definition, manifest, registry.directory_inventory())
            profile = resolution.effect_profile if resolution.execution_admissible else None
        elif definition.binding.kind == ToolBindingKind.SCRIPT:
            script_owner = self.binding_resolver.script_owner
            if script_owner is None:
                raise HubRuntimeError(BINDING_BLOCKED, "The original SCRIPT owner is not installed.")
            profile = script_owner.check_source_revision(definition, manifest, files,
                previous=before, old_manifest=base.manifest, old_files=base.materials)
        else:
            if definition.binding.kind in {ToolBindingKind.MCP, ToolBindingKind.PROTOCOL} and (
                    definition.binding != before.binding
                    or any(data != base.materials.get(path) for path, data in files.items() if path.startswith("materials/"))):
                raise HubRuntimeError(BINDING_BLOCKED, "A different MCP or protocol owner requires original registration admission.")
            resolution = self.binding_resolver.resolve(definition=definition, manifest=manifest, materials=files, context=None)
            profile = resolution.effect_profile if resolution.execution_admissible else None
        if profile is None or self.derive_definition(before, base.manifest, profile) != base.accepted:
            raise HubRuntimeError(BINDING_BLOCKED, "The original owner no longer accepts this candidate.")
        accepted = self.derive_definition(definition, manifest, profile)
        authorize()
        _, candidate = _save_files(self.store, files)
        return _StagedWorkbenchRevision(candidate.name, definition, manifest, accepted, generation)

    def _publish_workbench_revision(
        self, *, base: _AcceptedOwnedHead, staged: _StagedWorkbenchRevision, operation: str,
        fingerprint: str, revision_source: dict[str, Any], commit_scope: Callable[[], AbstractContextManager],
    ) -> dict[str, Any]:
        # The native caller already entered its governance and identity fences.
        # No cross-owner callbacks, subprocesses or model work from this point.
        actual, manifest, _ = load_tool_candidate(self.store, staged.candidate_id)
        if actual != staged.definition or manifest != staged.manifest:
            raise HubRuntimeError(BINDING_BLOCKED, "The staged immutable Sequence candidate changed.")
        return self._commit_registration(staged.candidate_id, actual, manifest, staged.accepted, base.revision,
            operation, fingerprint, catalog_generation=staged.catalog_generation, revision_source=revision_source,
            commit_scope=commit_scope)

    def _read_workbench_revision_receipt(self, operation: str, fingerprint: str) -> dict[str, Any] | None:
        return self._previous_operation(operation, "register", fingerprint)

    def unregister(self, package_id: str, expected_revision: int, context: ToolExecutionContext) -> dict[str, Any]:
        operation = self._operation_id(context)
        fingerprint = canonical_json_hash({"package_id": package_id, "expected_revision": expected_revision})
        return self._commit_withdrawal(package_id, expected_revision, operation, fingerprint)

    def _commit_withdrawal(self, package_id: str, expected_revision: int, operation: str, fingerprint: str,
                           *, project_source: dict[str, Any] | None = None,
                           commit_scope: Callable[[], AbstractContextManager] | None = None) -> dict[str, Any]:
        if bound_skill_package(package_id):
            raise HubRuntimeError(BINDING_BLOCKED, "Project bindings are managed only by their original project owner.")
        self._check_expected_revision(expected_revision)
        if expected_revision is None:
            raise ValueError("Withdrawal requires the exact current revision")
        previous = self._previous_operation(operation, "unregister", fingerprint)
        if previous is not None:
            return self._reload_result(previous)
        with self._lock, closing(self._connect()) as connection, connection, ExitStack() as fences:
            connection.execute("BEGIN IMMEDIATE")
            row = connection.execute("SELECT action, fingerprint, result_json FROM operations WHERE operation_id=?", (operation,)).fetchone()
            if row is not None:
                result = self._checked_operation(row, "unregister", fingerprint)
            else:
                head = connection.execute("SELECT candidate_id, version, revision, withdrawn, registration_id FROM heads WHERE package_id=?", (package_id,)).fetchone()
                if head is None or expected_revision != head[2] or head[3]:
                    raise HubRuntimeError(REVISION_CONFLICT, "Withdrawal requires the current active durable package revision.")
                if commit_scope is not None:
                    fences.enter_context(commit_scope())
                revision = head[2] + 1
                withdrawn_at = utc_now().isoformat()
                connection.execute("UPDATE heads SET revision=?, withdrawn=1, updated_at=? WHERE package_id=?", (revision, withdrawn_at, package_id))
                result = {"candidate_id": head[0], "package_id": package_id, "version": head[1],
                          "registration_id": head[4], "revision": revision, "withdrawn_at": withdrawn_at,
                          "registered": False, "withdrawn": True}
                if project_source is not None:
                    result["project_navigation_source"] = project_source
                result = self._save_operation(connection, operation, "unregister", fingerprint, result, withdrawn_at)
                if commit_scope is not None:
                    connection.commit()
        return self._reload_result(result)

    def _catalog_contains(self, package_id: str, candidate_id: str) -> bool:
        if self.registry is None:
            return False
        head = self._head(package_id)
        if head is None or head[0] != candidate_id or head[3]:
            return False
        accepted = CapabilityDefinition.model_validate_json(head[4])
        try:
            tools = self.registry.inspection_snapshot()["tools"]
        except HubRuntimeError:
            return False
        return any(item["capability_id"] == package_id and item["enabled"] and item["llm_callable"]
                   and item["definition_hash"] == accepted.definition_hash for item in tools)

    def _reload_result(self, durable: dict[str, Any]) -> dict[str, Any]:
        result = {**durable, "catalog_loaded": False, "registry_reloaded": False}
        if self.registry is not None:
            try:
                self.registry.reload()
            except Exception:
                result["reload_error"] = HUB_CAPABILITY_REGISTRY_INVALID
            else:
                result["registry_reloaded"] = True
        head = self._head(result["package_id"])
        active = head is not None and not head[3] and head[0] == result["candidate_id"] and head[2] == result["revision"]
        if result.get("withdrawn"):
            current_withdrawn = head is not None and bool(head[3]) and head[2] == result["revision"]
            result["state"] = ("withdrawn" if result["registry_reloaded"] else "withdrawn_not_loaded") if current_withdrawn else "withdrawal_superseded"
        else:
            result["catalog_loaded"] = self._catalog_contains(result["package_id"], result["candidate_id"]) if active else False
            result["state"] = "registered" if result["catalog_loaded"] else "registered_not_loaded" if active else "registration_superseded"
        result["current_revision"] = head[2] if head else None
        return result

    def _assert_head(self, candidate_id: str, revision: int, accepted: CapabilityDefinition) -> None:
        head = self._head(accepted.capability_id)
        if (head is None or head[0] != candidate_id or head[2] != revision or head[3]
                or CapabilityDefinition.model_validate_json(head[4]) != accepted):
            raise HubRuntimeError(BINDING_BLOCKED, "The accepted tool binding was withdrawn or superseded; old disclosure cannot start a new call.")
        load_tool_candidate(self.store, candidate_id)

    def assert_dispatch_head(self, candidate_id: str, revision: int, accepted: CapabilityDefinition, context: ToolExecutionContext) -> None:
        self._assert_head(candidate_id, revision, accepted)
        if self.registry is None or context.catalog_snapshot.generation != self.registry.generation:
            raise HubRuntimeError(BINDING_BLOCKED, "The tool catalog changed; obtain a fresh exact description before dispatch.")
        current = next((item for item in context.catalog_snapshot.capabilities if item.capability_id == accepted.capability_id), None)
        if current is None or current.definition_hash != accepted.definition_hash:
            raise HubRuntimeError(BINDING_BLOCKED, "The exact accepted tool definition is not loaded in the current catalog.")

    def accepted_node_contract(self, candidate_id: str, context: ToolExecutionContext,
                               expected_definition: CapabilityDefinition) -> tuple[dict[str, Any], dict[str, Any] | None]:
        """Read this current accepted head's business schemas without admitting a call."""
        from .tool_package_provider import OwnedToolBindingHandler
        head = self._head(expected_definition.capability_id)
        if head is None or head[0] != candidate_id or head[3]:
            raise HubRuntimeError(BINDING_BLOCKED, "The accepted node contract has no current owned head.")
        accepted = CapabilityDefinition.model_validate_json(head[4])
        if accepted != expected_definition:
            raise HubRuntimeError(BINDING_BLOCKED, "The current disclosed definition differs from the accepted node contract.")
        return OwnedToolBindingHandler(self, candidate_id, head[2], accepted).node_contract(context)

    def resolve_owned_binding(
        self, binding: ToolBinding, context: ToolExecutionContext | None = None, *, binding_hash: str | None = None,
    ) -> OwnerBindingResolution:
        """Resolve only exact nonwithdrawn accepted heads, never repository paths or latest."""
        from .tool_package_provider import OwnedToolBindingHandler
        binding = ToolBinding.model_validate(binding)

        def blocked(code: str, message: str) -> OwnerBindingResolution:
            return OwnerBindingResolution(False, False, False, issues=(ToolBindingIssue(code, binding.ref_id, message),))

        if binding_hash is not None and (len(binding_hash) != 64 or any(c not in "0123456789abcdef" for c in binding_hash)):
            return blocked("owned_binding_pin_invalid", "Use the exact managed binding hash disclosed by the tool owner.")
        matches: list[tuple[str, int, CapabilityDefinition, ToolPackageDefinition, ToolPackageManifest, dict[str, bytes]]] = []
        try:
            rows = self._read("SELECT candidate_id, revision, accepted_definition_json FROM heads WHERE withdrawn=0 ORDER BY package_id")
            for candidate_id, revision, accepted_json in rows:
                definition, manifest, files = load_tool_candidate(self.store, candidate_id)
                if definition.binding != binding:
                    continue
                if binding_hash is not None and self.binding_hash(definition, manifest) != binding_hash:
                    continue
                accepted = CapabilityDefinition.model_validate_json(accepted_json)
                self._assert_head(candidate_id, revision, accepted)
                matches.append((candidate_id, revision, accepted, definition, manifest, files))
        except (ValueError, OSError, sqlite3.Error):
            return blocked("owned_binding_integrity_invalid", "A durable owned binding cannot be verified from its immutable materials.")
        except HubRuntimeError:
            return blocked("owned_binding_head_changed", "The owned binding changed during exact head resolution.")
        if not matches:
            return blocked("owned_binding_unresolved", "No active accepted head matches this exact binding and managed pin.")
        if len(matches) != 1:
            return blocked("owned_binding_ambiguous", "Multiple accepted heads match; supply the exact disclosed managed binding hash.")
        candidate_id, revision, accepted, definition, manifest, files = matches[0]
        resolution = self.binding_resolver.resolve(definition=definition, manifest=manifest, materials=files, context=context)
        if not resolution.execution_admissible or resolution.effect_profile is None or resolution.handler is None:
            return resolution
        if not manifest.content_complete or self.derive_definition(definition, manifest, resolution.effect_profile) != accepted:
            return blocked("owned_binding_profile_changed", "The current owner profile differs from this immutable accepted head.")
        try:
            if context is None:
                self._assert_head(candidate_id, revision, accepted)
            else:
                self.assert_dispatch_head(candidate_id, revision, accepted, context)
        except (ValueError, OSError, HubRuntimeError):
            return blocked("owned_binding_head_changed", "The exact binding is withdrawn, superseded or absent from the current catalog.")
        return OwnerBindingResolution(True, True, True, effect_profile=resolution.effect_profile,
            handler=OwnedToolBindingHandler(self, candidate_id, revision, accepted))

    def load(self) -> tuple[CapabilityRegistration, ...]:
        from .tool_package_provider import managed_registration
        registrations = []
        for package_id, candidate_id, version, revision, withdrawn, accepted_json in self._read(
            "SELECT package_id, candidate_id, version, revision, withdrawn, accepted_definition_json FROM heads ORDER BY package_id"
        ):
            definition, _, _ = load_tool_candidate(self.store, candidate_id)
            accepted = CapabilityDefinition.model_validate_json(accepted_json)
            if (definition.package_id != package_id or definition.version != version or accepted.capability_id != package_id
                    or accepted.llm_name != definition.llm_name or accepted.input_schema != definition.input_schema
                    or accepted.output_schema != definition.output_schema):
                raise ValueError("The durable accepted head differs from its immutable tool candidate")
            registrations.append(managed_registration(self, candidate_id, revision, accepted, bool(withdrawn)))
        return tuple(registrations)

    def registered_candidate(self, package_id: str) -> str | None:
        head = self._head(package_id)
        return head[0] if head is not None and not head[3] else None

    def read_current_mcp_head(self, package_id: str) -> _AcceptedOwnedHead | None:
        return self.read_current_owned_head(package_id, ToolBindingKind.MCP)

    def registration_still_current(self, verified: _AcceptedOwnedHead) -> bool:
        """Recheck registration within a material read, not a substitute for verifying bytes."""
        if self.registry is None or not isinstance(verified, _AcceptedOwnedHead):
            return False
        row = self._head(verified.definition.package_id)
        return bool(row and not row[3] and row[0] == verified.candidate_id
                    and row[1] == verified.definition.version and row[2] == verified.revision
                    and row[5] == verified.registration_id
                    and CapabilityDefinition.model_validate_json(row[4]) == verified.accepted
                    and verified.accepted in self.registry.directory_inventory())

    def read_current_owned_head(self, package_id: str, kind: ToolBindingKind) -> _AcceptedOwnedHead | None:
        """Passive internal lookup. No impersonation, SDK admission or caller grant."""
        if self.registry is None:
            return None
        head = self._head(package_id)
        if head is None or head[3]:
            return None
        candidate_id, version, revision, _, accepted_json, registration_id, _ = head
        definition, manifest, files = load_tool_candidate(self.store, candidate_id)
        if (definition.binding.kind != kind or definition.package_id != package_id
                or definition.version != version):
            return None
        accepted = CapabilityDefinition.model_validate_json(accepted_json)
        exposure = (CapabilityExposureMode.CONTEXTUAL if bound_skill_package(package_id)
                    else CapabilityExposureMode.DISCOVERABLE)
        if (accepted.capability_id != package_id or not accepted.enabled or not accepted.llm_callable
                or accepted.exposure_mode != exposure
                or accepted not in self.registry.directory_inventory()):
            return None
        if self._head(package_id) != head:
            return None
        return _AcceptedOwnedHead(candidate_id, revision, registration_id, accepted, definition, manifest,
                                  MappingProxyType(files))

    def export(self, candidate_id: str, context: ToolExecutionContext) -> dict[str, Any]:
        self._operation_id(context)
        definition, current_manifest, _ = load_tool_candidate(self.store, candidate_id)
        if bound_skill_package(definition.package_id):
            raise HubRuntimeError(BINDING_BLOCKED, "Export the project Skill through its original project binding.")
        previous = self._previous_operation(self._operation_id(context), "export", current_manifest.manifest_hash)
        if previous is not None:
            return previous
        manifest, path = self.store.export_tool_candidate_zip(candidate_id, self.artifact_root)
        result = tool_candidate_summary(manifest, candidate_id)
        result.update(artifact_id=manifest.manifest_hash, filename=path.name,
                      archive_sha256=hash_bytes(read_owned_file(path, max_bytes=MAX_PACKAGE_BYTES)), validation_performed=False)
        return self._candidate_operation("export", manifest.manifest_hash, result, context)

    def artifact_path(self, artifact_id: str) -> Path:
        if len(artifact_id) != 64 or any(c not in "0123456789abcdef" for c in artifact_id):
            raise ValueError("Use the exact tool package artifact ID returned by the owner")
        return self.artifact_root / f"{artifact_id}.zip"
