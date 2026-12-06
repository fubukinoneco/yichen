"""Host-owned authoring of inert candidates and bounded tool compositions."""
from __future__ import annotations

import sqlite3
import threading
from contextlib import ExitStack, closing
from datetime import datetime
from pathlib import Path
from collections.abc import Callable
from typing import Any
from uuid import uuid4

from jsonschema import ValidationError

from ..contracts import (
    AbilityProtocol, CapabilityExposureMode, CapabilityTargetKind,
    ProtocolNodeType, utc_now,
)
from ..errors import HUB_SEQUENCE_PROTOCOL_REGISTRY_INVALID, HUB_SEQUENCE_PROTOCOL_UNKNOWN, HubRuntimeError
from .package import ProtocolPackageStore, _load_candidate
from .composition_profile import validate_data_bindings, validate_structure
from .protocol_pin import protocol_content_hash
from .author_lifecycle import ensure_lifecycle_columns, operation_fingerprint, previous_operation


def validate_composition(protocol: AbilityProtocol) -> None:
    """Validate data and topology, never manufacture an execution owner."""
    validate_structure(protocol)


class ProtocolCompositionAuthor:
    provider_id = "host_standard_compositions"

    def __init__(self, root: str | Path, *, disclosures: Any = None,
                 node_contract_resolver: Callable[[AbilityProtocol, Any, Any], tuple[dict[str, Any], dict[str, Any] | None]] | None = None,
                 material_capture_provider: Callable[[AbilityProtocol, Any], tuple[Any, Path]] | None = None) -> None:
        self.root = Path(root)
        self.store = ProtocolPackageStore(self.root / "candidates")
        self.disclosures = disclosures
        self.registry: Any = None
        self.node_contract_resolver = node_contract_resolver
        self.material_capture_provider = material_capture_provider
        self._lock = threading.RLock()

    def _connect(self) -> sqlite3.Connection:
        self.root.mkdir(parents=True, exist_ok=True)
        connection = sqlite3.connect(self.root / "registrations.sqlite3")
        connection.execute("CREATE TABLE IF NOT EXISTS heads (protocol_id TEXT PRIMARY KEY, candidate_id TEXT NOT NULL, version TEXT NOT NULL, revision INTEGER NOT NULL)")
        connection.execute("CREATE TABLE IF NOT EXISTS registrations (registration_id TEXT PRIMARY KEY, protocol_id TEXT NOT NULL, candidate_id TEXT NOT NULL, version TEXT NOT NULL, revision INTEGER NOT NULL, operation_id TEXT NOT NULL UNIQUE, registered_at TEXT NOT NULL)")
        ensure_lifecycle_columns(connection)
        connection.commit()
        return connection

    def create(self, definition: dict[str, Any], context: Any) -> dict[str, Any]:
        protocol = AbilityProtocol.model_validate(definition)
        self._check(protocol, context)
        manifest, path = (self.material_capture_provider(protocol, context) if self.material_capture_provider is not None
                          else self.store.save_candidate(protocol))
        result = {"candidate_id": path.name, "protocol_id": protocol.protocol_id, "version": protocol.version, "state": "candidate", "registered": False}
        if self.material_capture_provider is not None:
            result.update(manifest_hash=manifest.manifest_hash, carried_materials_complete=manifest.carried_materials_complete,
                owned_material_mapping_count=len(manifest.owned_materials), runtime_dependencies_verified=False)
        return result

    def _candidate(self, candidate_id: str) -> AbilityProtocol:
        if (not candidate_id or Path(candidate_id).name != candidate_id
                or "/" in candidate_id or "\\" in candidate_id or candidate_id.startswith(".")):
            raise ValueError("Use the exact host-returned candidate_id, not a filesystem path")
        path = self.store.root / candidate_id
        path.resolve().relative_to(self.store.root.resolve())
        protocol, _, _ = _load_candidate(path)
        validate_composition(protocol)
        return protocol

    def validate(self, candidate_id: str, context: Any) -> dict[str, Any]:
        protocol = self._candidate(candidate_id)
        self._check(protocol, context)
        return {"candidate_id": candidate_id, "protocol_id": protocol.protocol_id, "version": protocol.version,
                "definition_hash": protocol_content_hash(protocol), "valid": True, "profile": "owned_node_composition_v1"}

    def _check(self, protocol: AbilityProtocol, context: Any) -> None:
        validate_composition(protocol)
        catalog = context.catalog_snapshot
        definitions = {item.capability_id: item for item in catalog.capabilities}
        disclosed: dict[str, Any] = {}
        protocol_disclosures: set[str] = set()
        contracts: dict[str, tuple[dict[str, Any], dict[str, Any] | None]] = {}
        if self.disclosures is not None:
            receipts = self.disclosures.list_eligible_definition_receipts(
                run_id=context.run_id, logical_work_thread=context.logical_work_thread,
                work_mode_id=context.work_mode.definition.mode_id, control_mode=context.control_mode,
                catalog_generation=catalog.generation, catalog_hash=catalog.catalog_hash,
            )
            disclosed = {item.target_id: item for item in receipts if item.target_kind == CapabilityTargetKind.TOOL}
            protocol_disclosures = {item.target_id for item in receipts if item.target_kind == CapabilityTargetKind.ABILITY_PROTOCOL}
        for node in protocol.nodes:
            if node.node_type in {ProtocolNodeType.CONDITION, ProtocolNodeType.OUTPUT}:
                if node.node_type == ProtocolNodeType.OUTPUT:
                    contracts[node.node_id] = (protocol.metadata.get("output_schema", {"type": "object"}), None)
                continue
            if node.node_type != ProtocolNodeType.TOOL:
                if node.node_type == ProtocolNodeType.PROTOCOL and node.metadata["owner_binding"]["ref_id"] not in protocol_disclosures:
                    raise ValueError("Describe every referenced protocol in this work thread before authoring")
                if self.node_contract_resolver is None:
                    raise ValueError(f"The {node.node_type.value} execution owner is not installed; package materials remain inert")
                contracts[node.node_id] = self.node_contract_resolver(protocol, node, context)
                continue
            definition = definitions.get(node.interface_ref.ref_id)
            receipt = disclosed.get(node.interface_ref.ref_id)
            if (definition is None or definition.exposure_mode != CapabilityExposureMode.DISCOVERABLE
                    or receipt is None or receipt.definition_hash != definition.definition_hash):
                raise ValueError("Describe every referenced tool with beichen_describe_capability in this work thread before authoring; registration does not grant execution permission")
            pin = node.metadata.get("owner_binding")
            if pin is not None and pin["definition_hash"] != definition.definition_hash:
                raise ValueError("The referenced TOOL definition no longer matches its exact owner pin")
            contracts[node.node_id] = (self.node_contract_resolver(protocol, node, context)
                                       if self.node_contract_resolver is not None
                                       else (definition.input_schema, definition.output_schema))
        validate_data_bindings(protocol, contracts)

    def register(self, candidate_id: str, expected_revision: int | None, context: Any) -> dict[str, Any]:
        protocol = self._candidate(candidate_id)
        operation = str(context.current_execution_id or "")
        if not operation:
            raise ValueError("Registration requires the trusted parent tool operation")
        fingerprint = operation_fingerprint("register", protocol.protocol_id, expected_revision, candidate_id)
        return self._register_candidate(candidate_id, protocol, expected_revision, operation, fingerprint,
            check=lambda: self._check(protocol, context))

    def _register_candidate(self, candidate_id, protocol, expected_revision, operation, fingerprint, *, check, commit_scope=None):
        with self._lock, closing(self._connect()) as connection, connection, ExitStack() as fences:
            previous = previous_operation(connection, operation, action="register", fingerprint=fingerprint)
            if previous is None:
                check()
            connection.execute("BEGIN IMMEDIATE")
            previous = previous_operation(connection, operation, action="register", fingerprint=fingerprint)
            if previous is not None:
                registration_id, revision = previous[0], previous[1]
                registered_at = previous[5]
            else:
                head = connection.execute("SELECT version, revision FROM heads WHERE protocol_id=?", (protocol.protocol_id,)).fetchone()
                if (head is None and expected_revision is not None) or (head is not None and expected_revision != head[1]):
                    raise ValueError("Protocol registration revision conflict; read the current registration before updating")
                if head is not None and head[0] == protocol.version:
                    raise ValueError("Published versions are immutable; author a new version")
                if connection.execute("SELECT 1 FROM registrations WHERE protocol_id=? AND version=? AND action='register'", (protocol.protocol_id, protocol.version)).fetchone() is not None:
                    raise ValueError("A previously registered version cannot be reused")
                if head is None and self.registry is not None:
                    if any(item.protocol_id == protocol.protocol_id for item in self.registry.list_protocols()):
                        raise ValueError("This protocol ID belongs to another provider")
                if commit_scope is not None:
                    fences.enter_context(commit_scope())
                revision = (head[1] if head else 0) + 1
                registration_id = f"seqreg_{uuid4().hex}"
                registered_at = utc_now().isoformat()
                connection.execute("INSERT INTO registrations (registration_id, protocol_id, candidate_id, version, revision, operation_id, registered_at, action, fingerprint) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    (registration_id, protocol.protocol_id, candidate_id, protocol.version, revision, operation, registered_at, "register", fingerprint))
                connection.execute("INSERT INTO heads (protocol_id, candidate_id, version, revision, withdrawn) VALUES (?, ?, ?, ?, 0) ON CONFLICT(protocol_id) DO UPDATE SET candidate_id=excluded.candidate_id, version=excluded.version, revision=excluded.revision, withdrawn=0", (protocol.protocol_id, candidate_id, protocol.version, revision))
                if commit_scope is not None:
                    connection.commit()
        result = {"registration_id": registration_id, "protocol_id": protocol.protocol_id, "version": protocol.version,
                  "definition_hash": protocol_content_hash(protocol), "revision": revision, "registered_at": registered_at,
                  "state": "registered_not_loaded", "catalog_loaded": False}
        if self.registry is not None:
            try:
                self.registry.reload()
            except Exception:
                result["reload_error"] = HUB_SEQUENCE_PROTOCOL_REGISTRY_INVALID
            else:
                loaded = self.is_active(protocol.protocol_id) and self.registered_candidate(protocol.protocol_id) == candidate_id
                result.update(state="registered" if loaded else "historical_registration", catalog_loaded=bool(loaded))
        return result

    def inspect(self, protocol_id: str, version: str | None = None) -> dict[str, Any]:
        with self._lock, closing(self._connect()) as connection:
            head = connection.execute("SELECT candidate_id, version, revision, withdrawn FROM heads WHERE protocol_id=?", (protocol_id,)).fetchone()
            if head is None:
                raise ValueError("This author has no accepted protocol record with that exact ID")
            selected = connection.execute("SELECT candidate_id FROM registrations WHERE protocol_id=? AND version=? AND action='register'",
                (protocol_id, version)).fetchone() if version is not None else (head[0],)
        if selected is None:
            raise ValueError("The exact accepted protocol version is unavailable")
        protocol = self._candidate(selected[0])
        digest = protocol_content_hash(protocol)
        return {"protocol_id": protocol.protocol_id, "candidate_id": selected[0], "version": protocol.version,
                "definition": protocol.model_dump(mode="json"), "definition_hash": digest,
                "content_pin": {"ref_id": protocol.protocol_id, "version": protocol.version, "definition_hash": digest},
                "current_revision": head[2], "current_version": head[1], "active": not bool(head[3]),
                "is_current_candidate": selected[0] == head[0], "execution_authorized": False}

    def unregister(self, protocol_id: str, expected_revision: int, context: Any) -> dict[str, Any]:
        operation = str(context.current_execution_id or "")
        if not operation or isinstance(expected_revision, bool) or not isinstance(expected_revision, int) or expected_revision < 1:
            raise ValueError("Withdrawal requires the original tool operation and exact positive revision")
        fingerprint = operation_fingerprint("unregister", protocol_id, expected_revision)
        with self._lock, closing(self._connect()) as connection, connection:
            connection.execute("BEGIN IMMEDIATE")
            previous = previous_operation(connection, operation, action="unregister", fingerprint=fingerprint)
            if previous is not None:
                registration_id, revision, candidate_id, version, changed_at = previous[0], previous[1], previous[3], previous[4], previous[5]
            else:
                head = connection.execute("SELECT candidate_id, version, revision, withdrawn FROM heads WHERE protocol_id=?", (protocol_id,)).fetchone()
                if head is None or head[2] != expected_revision:
                    raise ValueError("Protocol withdrawal revision conflict; inspect the current accepted record")
                if head[3]:
                    raise ValueError("This protocol is already withdrawn; no new action was applied")
                candidate_id, version, revision = head[0], head[1], head[2] + 1
                registration_id, changed_at = f"seqreg_{uuid4().hex}", utc_now().isoformat()
                connection.execute("UPDATE heads SET withdrawn=1, revision=? WHERE protocol_id=?", (revision, protocol_id))
                connection.execute("INSERT INTO registrations (registration_id, protocol_id, candidate_id, version, revision, operation_id, registered_at, action, fingerprint) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    (registration_id, protocol_id, candidate_id, version, revision, operation, changed_at, "unregister", fingerprint))
        result = {"registration_id": registration_id, "protocol_id": protocol_id, "candidate_id": candidate_id,
                  "version": version, "revision": revision, "withdrawn_at": changed_at,
                  "state": "withdrawn_not_loaded", "withdrawn": True, "catalog_loaded": False}
        if self.registry is not None:
            try:
                self.registry.reload()
            except Exception:
                result["reload_error"] = HUB_SEQUENCE_PROTOCOL_REGISTRY_INVALID
            else:
                result["catalog_loaded"] = True
        with self._lock, closing(self._connect()) as connection:
            head = connection.execute("SELECT revision, withdrawn FROM heads WHERE protocol_id=?", (protocol_id,)).fetchone()
        result["current_revision"], result["active"] = head[0], not bool(head[1])
        if head[0] != revision or not head[1]:
            result["state"], result["catalog_loaded"] = "withdrawal_superseded", False
        elif result["catalog_loaded"]:
            result["state"] = "withdrawn"
        return result

    def is_active(self, protocol_id: str) -> bool:
        if not (self.root / "registrations.sqlite3").exists():
            return False
        with self._lock, closing(self._connect()) as connection:
            row = connection.execute("SELECT withdrawn FROM heads WHERE protocol_id=?", (protocol_id,)).fetchone()
        return row is not None and not bool(row[0])

    def begin_invocation(self, protocol_id: str, begin: Callable[[], None]) -> None:
        # Share only the original author lock through the durable admission, never through dispatch.
        with self._lock:
            if not self.is_active(protocol_id):
                raise HubRuntimeError(HUB_SEQUENCE_PROTOCOL_UNKNOWN, "The protocol is withdrawn; no new invocation was admitted")
            begin()

    def load(self) -> tuple[AbilityProtocol, ...]:
        if not (self.root / "registrations.sqlite3").exists():
            return ()
        with closing(self._connect()) as connection, connection:
            heads = connection.execute("SELECT protocol_id, candidate_id, version, revision FROM heads WHERE withdrawn=0 ORDER BY protocol_id").fetchall()
        protocols = []
        for identifier, candidate_id, version, revision in heads:
            protocol = self._candidate(candidate_id)
            if protocol.protocol_id != identifier or protocol.version != version:
                raise ValueError("The registered head does not match its immutable candidate")
            protocols.append(protocol.model_copy(update={"metadata": {**protocol.metadata, "standard_registration_revision": revision}}))
        return tuple(protocols)

    def registered_candidate(self, protocol_id: str, *, version: str | None = None) -> str | None:
        if not (self.root / "registrations.sqlite3").exists():
            return None
        with self._lock, closing(self._connect()) as connection:
            row = (connection.execute("SELECT candidate_id FROM registrations WHERE protocol_id=? AND version=? AND action='register'", (protocol_id, version)).fetchone()
                   if version is not None else connection.execute("SELECT candidate_id FROM heads WHERE protocol_id=?", (protocol_id,)).fetchone())
        return row[0] if row is not None else None

    def get_version(self, protocol_id: str, version: str) -> AbilityProtocol | None:
        """Read only an immutable candidate already accepted by this owner."""
        if not (self.root / "registrations.sqlite3").exists():
            return None
        with self._lock, closing(self._connect()) as connection:
            row = connection.execute(
                "SELECT candidate_id, revision FROM registrations WHERE protocol_id=? AND version=? AND action='register'",
                (protocol_id, version),
            ).fetchone()
        if row is None:
            return None
        protocol = self._candidate(row[0])
        if protocol.protocol_id != protocol_id or protocol.version != version:
            raise ValueError("The accepted protocol version no longer matches its immutable candidate")
        return protocol.model_copy(update={"metadata": {
            **protocol.metadata, "standard_registration_revision": row[1],
        }})

    def content_hash(self, protocol_id: str, version: str) -> str | None:
        if not (self.root / "registrations.sqlite3").exists():
            return None
        with self._lock, closing(self._connect()) as connection:
            row = connection.execute("SELECT candidate_id FROM registrations WHERE protocol_id=? AND version=? AND action='register'", (protocol_id, version)).fetchone()
        return protocol_content_hash(self._candidate(row[0])) if row is not None else None


class ProtocolAuthorHandler:
    def __init__(self, author: ProtocolCompositionAuthor, action: str) -> None:
        self.author = author
        self.action = action

    def execute(self, arguments: dict[str, Any], context: Any) -> Any:
        try:
            if self.action == "inspect":
                return self.author.inspect(arguments["protocol_id"], arguments.get("version"))
            if self.action == "create":
                result = self.author.create(arguments["definition"], context)
            elif self.action == "validate":
                return self.author.validate(arguments["candidate_id"], context)
            elif self.action == "unregister":
                result = self.author.unregister(arguments["protocol_id"], arguments["expected_revision"], context)
            else:
                result = self.author.register(arguments["candidate_id"], arguments.get("expected_revision"), context)
            from ..capabilities.provider import CapabilityHandlerResult
            from ..capabilities.execution_evidence import ToolEffectReceipt
            from ..contracts import canonical_json_hash
            durable_result = ({key: result[key] for key in ("registration_id", "protocol_id", "version", "revision", "registered_at")}
                              if self.action == "register" else
                              {key: result[key] for key in ("registration_id", "protocol_id", "version", "revision", "withdrawn_at")}
                              if self.action == "unregister" else result)
            return CapabilityHandlerResult(output=result, effect_receipt=ToolEffectReceipt(
                receipt_id=(result["registration_id"] if "registration_id" in result else f"sequence_candidate:{result['candidate_id']}"),
                owner_id="beichen.sequence_protocol", effect_identity=f"sequence_author:{self.action}:{context.current_execution_id}",
                committed_at=(datetime.fromisoformat(result["registered_at"]) if self.action == "register" else
                              datetime.fromisoformat(result["withdrawn_at"]) if self.action == "unregister" else utc_now()),
                result_ref=f"sequence_author.{self.action}:{result['protocol_id']}",
                result_hash=canonical_json_hash(durable_result),
            ))
        except (ValueError, ValidationError, sqlite3.Error) as exc:
            raise HubRuntimeError(HUB_SEQUENCE_PROTOCOL_REGISTRY_INVALID, str(exc)) from exc
