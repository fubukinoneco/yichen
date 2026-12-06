"""Passive definition revisions at the existing ProtocolCompositionAuthor."""
from __future__ import annotations

import sqlite3
from contextlib import closing
from dataclasses import dataclass

from ..contracts import AbilityProtocol, canonical_json_hash
from ..xingshi_graph.sqlite_database import sqlite_file_uri
from .author_lifecycle import previous_operation
from .package import _load_candidate
from .package_manifest import PortableManifest
from .package_portable import candidate_path, directory_files
from .protocol_pin import ProtocolVersionPin, protocol_content_hash
from .repo_install import validate_native_definition_only


@dataclass(frozen=True, slots=True)
class PassiveProtocolHead:
    candidate_id: str
    revision: int
    definition: AbilityProtocol
    manifest: PortableManifest


def _read(author):
    return sqlite3.connect(sqlite_file_uri(author.root / "registrations.sqlite3") + "?mode=ro", uri=True, timeout=1.0)


def current_passive_head(author, identifier):
    if author.registry is None or not (author.root / "registrations.sqlite3").exists():
        return None
    with author._lock, closing(_read(author)) as connection:
        row = connection.execute("SELECT candidate_id, version, revision FROM heads WHERE protocol_id=? AND withdrawn=0",
            (identifier,)).fetchone()
        if row is None:
            return None
        candidate, version, revision = row
        protocol, package, _ = _load_candidate(candidate_path(author.store, candidate))
        manifest = author.store.inspect_portable_candidate(candidate)
        if (identifier, version) != (protocol.protocol_id, protocol.version):
            return None
        validate_native_definition_only(protocol, manifest)
        original = author.store.builder.build(protocol)
        generated = {item.path for item in original.files} | {"package.json", "candidate_manifest.json"}
        if (package.package_hash != original.package_hash
                or {item.path for item in manifest.members if not item.path.startswith("materials/")} != generated):
            return None  # Never discard a legacy member outside the portable material root.
        live = author.registry.get_current_exact(ProtocolVersionPin(ref_id=identifier, version=version,
            definition_hash=protocol_content_hash(protocol)))
        if live.metadata.get("standard_registration_revision") != revision:
            return None
        return PassiveProtocolHead(candidate, revision, protocol, manifest)


def _candidate_digest(definition, manifest):
    inherited = [item.model_dump(mode="json") for item in manifest.members if item.path.startswith("materials/")]
    return canonical_json_hash([protocol_content_hash(definition), sorted(manifest.required_paths), inherited])


def replacement(base: PassiveProtocolHead, request):
    old = base.definition
    if request.new_version is None or request.new_version == old.version:
        raise ValueError("Use a new exact protocol version")
    record = old.model_dump(mode="json")
    if request.protocol_graph is not None:
        record.update(request.protocol_graph.model_dump(mode="json"))
    if request.display_name is not None:
        record["protocol_name"] = request.display_name
    if request.description is not None:
        record["description"] = request.description
    if AbilityProtocol.model_validate(record) == old:
        raise ValueError("A new protocol version needs an actual definition change")
    definition = AbilityProtocol.model_validate({**record, "version": request.new_version})
    validate_native_definition_only(definition, base.manifest)
    digest = _candidate_digest(definition, base.manifest)
    preview = {"version": definition.version, "display_name": definition.protocol_name, "description": definition.description,
        "previous_display_name": old.protocol_name, "previous_description": old.description,
        "previous_material_sha256": protocol_content_hash(old), "material_sha256": protocol_content_hash(definition), "members": []}
    return digest, definition, preview


def graph_for_preview(definition: AbilityProtocol) -> dict:
    return definition.model_dump(mode="json", include={"entry_node", "nodes", "bindings"})


def stage(author, base, definition, digest, authorize):
    original = directory_files(candidate_path(author.store, base.candidate_id))
    inherited = {path: data for path, data in original.items() if path.startswith("materials/")}
    authorize()
    manifest, stored = author.store.save_portable_candidate(definition, materials=inherited, references=[],
        required_paths=base.manifest.required_paths, requirements=[])
    validate_native_definition_only(definition, manifest)
    if author._candidate(stored.name) != definition or _candidate_digest(definition, manifest) != digest:
        raise ValueError("The immutable staged protocol definition changed")
    return stored.name, definition, manifest, digest


def publish(author, base, staged, operation, fingerprint, commit_scope):
    candidate, definition, manifest, digest = staged
    if (author._candidate(candidate) != definition or author.store.inspect_portable_candidate(candidate) != manifest
            or _candidate_digest(definition, manifest) != digest):
        raise ValueError("The staged protocol content changed")
    result = author._register_candidate(candidate, definition, base.revision, operation, fingerprint,
        check=lambda: None, commit_scope=commit_scope)
    return {**result, "package_id": definition.protocol_id, "manifest_hash": digest, "operation_id": operation}


def receipt(author, identifier, digest, operation, fingerprint):
    if not (author.root / "registrations.sqlite3").exists():
        return None
    with closing(_read(author)) as connection:
        row = previous_operation(connection, operation, action="register", fingerprint=fingerprint)
    if row is None:
        return None
    registration, revision, actual, candidate, version, _ = row[:6]
    definition = author._candidate(candidate)
    manifest = author.store.inspect_portable_candidate(candidate)
    if (identifier, version, digest) != (actual, definition.version, _candidate_digest(definition, manifest)) or actual != definition.protocol_id:
        return None
    return {"package_id": actual, "version": version, "manifest_hash": digest, "registration_id": registration,
        "revision": revision, "operation_id": operation}
