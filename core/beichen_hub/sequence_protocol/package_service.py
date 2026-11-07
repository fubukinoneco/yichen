"""Original package owner adapters; imported bytes never register owner ports."""
from __future__ import annotations

from pathlib import Path
from typing import Any, Callable

from ..contracts import AbilityProtocol, ProtocolInterfaceCard, ProtocolInterfaceKind, ProtocolNodeType, sequence_canonical_hash
from .package import ProtocolPackageStore, _load_candidate
from .package_archive import MAX_PACKAGE_BYTES, hash_bytes, read_archive, read_owned_file
from .package_manifest import PackageReference, PackageRequirement, protocol_refs, verify_manifest
from .package_materials import current_attachment_bytes, declared_materials, public_definition_bytes, registered_skill_tree, reject_secret_fields, text_material_input_limits
from .package_portable import candidate_path, directory_files, summary
from .package_protocols import PackageProtocolDeclaration
from .package_nested import OwnedProtocolMaterial, merge_references, resolve_owned_definitions
from .package_owned_materials import OwnedMaterialMapping
from .protocol_pin import ProtocolVersionPin
from ..errors import HubRuntimeError


class SequencePackageService:
    def __init__(self, *, store: ProtocolPackageStore, project_root: Path, protocols: Any, interfaces: Any, interface_catalog: Callable[[Any], Any], registered_candidate: Callable[[str], str | None] | None = None, script_materials_provider: Callable[..., Any] | None = None, tool_package_author: Any = None) -> None:
        self.store = store
        self.project_root = project_root
        self.protocols = protocols
        self.interfaces = interfaces
        self.interface_catalog = interface_catalog
        self.registered_candidate = registered_candidate or (lambda identifier: None)
        self.script_materials_provider = script_materials_provider or (lambda protocol, ref_id, prefix: ({}, [f"{prefix}/source/UNRESOLVED_SCRIPT"]))
        self.artifact_root = project_root / "artifacts" / "sequence_packages"
        self.tool_package_author = tool_package_author

    @staticmethod
    def _nested_declarations(protocol: AbilityProtocol) -> list[PackageProtocolDeclaration]:
        declarations = []
        for node in protocol.nodes:
            binding = node.metadata.get("owner_binding", {})
            if node.node_type == ProtocolNodeType.PROTOCOL and binding.get("kind") == "protocol":
                declarations.append(PackageProtocolDeclaration(node_id=node.node_id, child_protocol_id=binding["ref_id"],
                    child_version=binding["version"], child_definition_hash=binding["definition_hash"]))
        return declarations

    def capture(self, protocol: AbilityProtocol, context: Any) -> tuple[Any, Path]:
        """Freeze owned bytes at ability creation; export never assembles later heads."""
        materials, references, required, captures = self._capture_resources(protocol, context)
        nested = self._nested_declarations(protocol)
        nested, child_refs, child_required, requirements = resolve_owned_definitions(protocol, materials, nested,
            lambda identifier: self._owned_protocol(identifier, context), owned_materials=captures,
            exact_loader=lambda declaration: self._owned_protocol(declaration.child_protocol_id, context,
                pin=ProtocolVersionPin(ref_id=declaration.child_protocol_id, version=declaration.child_version,
                    definition_hash=declaration.child_definition_hash))
                if declaration.child_version is not None and declaration.child_definition_hash is not None
                else self._owned_protocol(declaration.child_protocol_id, context))
        manifest, path = self.store.save_portable_candidate(protocol, materials=materials,
            references=merge_references([*references, *child_refs]), required_paths=sorted(set(required) | set(child_required)),
            requirements=requirements, nested_protocols=nested, owned_materials=captures)
        if not manifest.carried_materials_complete:
            raise ValueError("The ability's complete declared owned closure could not be captured: " + ", ".join(manifest.missing_materials[:8]))
        return manifest, path

    def _capture_resources(self, protocol: AbilityProtocol, context: Any) -> tuple[dict[str, bytes], list[PackageReference], list[str], list[OwnedMaterialMapping]]:
        from ..capabilities.tool_package_contracts import ToolBinding
        from ..capabilities.tool_package_storage import load_tool_candidate
        from .material_execution import read_material

        author = self.tool_package_author
        captures: list[OwnedMaterialMapping] = []
        owned: dict[tuple[str, str, str], tuple[str, Any, Any, dict[str, bytes], str | None]] = {}
        for node in protocol.nodes:
            candidate_id = None
            accepted_hash = None
            if node.node_type == ProtocolNodeType.TOOL and author is not None and node.interface_ref is not None:
                candidate_id = author.registered_candidate(node.interface_ref.ref_id)
                if candidate_id is not None:
                    head = author._head(node.interface_ref.ref_id)
                    from ..contracts import CapabilityDefinition
                    accepted = CapabilityDefinition.model_validate_json(head[4])
                    author.assert_dispatch_head(candidate_id, head[2], accepted, context)
                    accepted_hash = accepted.definition_hash
            elif node.node_type in {ProtocolNodeType.SCRIPT, ProtocolNodeType.SKILL, ProtocolNodeType.MCP} and node.metadata.get("owner_binding") is not None:
                if author is None:
                    raise ValueError("The complete owned material capture owner is unavailable")
                material_ref = node.metadata.get("material_execution_ref")
                if material_ref is not None:
                    definition, manifest, files = read_material(author, material_ref)
                    if definition.binding != ToolBinding.model_validate(node.metadata["owner_binding"]):
                        raise ValueError("The captured material does not match the exact node binding")
                    candidate_id = material_ref["candidate_id"]
                else:
                    binding = ToolBinding.model_validate(node.metadata["owner_binding"])
                    resolution = author.resolve_owned_binding(binding, context, binding_hash=node.metadata.get("owner_binding_hash"))
                    from ..capabilities.tool_package_provider import OwnedToolBindingHandler
                    if not resolution.execution_admissible or not isinstance(resolution.handler, OwnedToolBindingHandler):
                        raise ValueError("The exact original managed node tree cannot be captured")
                    candidate_id = resolution.handler.candidate_id
            if candidate_id is None:
                continue
            definition, manifest, files = load_tool_candidate(author.store, candidate_id)
            prefix = f"materials/owned/{manifest.manifest_hash}"
            captures.append(OwnedMaterialMapping(node_id=node.node_id, candidate_id=candidate_id,
                manifest_hash=manifest.manifest_hash, binding_hash=author.binding_hash(definition, manifest),
                material_root=prefix, accepted_tool_definition_hash=accepted_hash))
            kind = node.interface_ref.kind.value if node.interface_ref is not None else node.node_type.value
            ref_id = node.interface_ref.ref_id if node.interface_ref is not None else definition.binding.ref_id
            owned[(kind, ref_id, manifest.manifest_hash)] = (prefix, definition, manifest, files, accepted_hash)
        materials, references, required = self._snapshot_resources(protocol, context, skip_refs={(kind, ref_id) for kind, ref_id, _ in owned})
        for (kind, ref_id, _), (prefix, _, manifest, files, _) in owned.items():
            for name, data in files.items():
                path = f"{prefix}/{name}"
                if path in materials and materials[path] != data:
                    raise ValueError("Conflicting owned material snapshots")
                materials[path] = data
            references.append(PackageReference(kind=kind, ref_id=ref_id, paths=[f"{prefix}/{name}" for name in sorted(files)],
                requirements=manifest.requirements))
            required.extend(f"{prefix}/{name}" for name in manifest.required_paths)
        return materials, merge_references(references), sorted(set(required)), captures

    def create(self, arguments: dict[str, Any], context: Any) -> dict[str, Any]:
        reject_secret_fields(arguments["definition"])
        protocol = AbilityProtocol.model_validate(arguments["definition"])
        materials = declared_materials(context, attachments=arguments.get("materials", []),
            texts=arguments.get("text_materials", []))
        references = [PackageReference.model_validate(item) for item in arguments.get("references", [])]
        requirements = [PackageRequirement.model_validate(item) for item in arguments.get("requirements", [])]
        nested = [PackageProtocolDeclaration.model_validate(item) for item in arguments.get("nested_protocols", [])]
        nested, owned_refs, owned_required, owned_requirements = resolve_owned_definitions(protocol, materials, nested,
            lambda identifier: self._owned_protocol(identifier, context))
        manifest, path = self.store.save_portable_candidate(protocol, materials=materials, references=merge_references([*references, *owned_refs]),
            required_paths=sorted(set(arguments.get("required_paths", [])) | set(owned_required)),
            requirements=[*requirements, *owned_requirements], nested_protocols=nested)
        return summary(manifest, path.name)

    def import_attachment(self, attachment_id: str, context: Any) -> dict[str, Any]:
        manifest, path = self.store.import_portable_zip(current_attachment_bytes(context, attachment_id, max_bytes=MAX_PACKAGE_BYTES))
        return summary(manifest, path.name)

    def inspect(self, candidate_id: str) -> dict[str, Any]:
        manifest = self.store.inspect_portable_candidate(candidate_id)
        return {**summary(manifest, candidate_id), "text_material_input_limits": text_material_input_limits()}

    def list_candidates(self) -> list[dict[str, Any]]:
        if not self.store.root.exists():
            return []
        result = []
        for path in sorted(self.store.root.iterdir()):
            if not path.is_dir() or path.name.startswith("."):
                continue
            try:
                if (path / "portable_manifest.json").is_file():
                    item = self.inspect(path.name)
                    protocol, _, _ = _load_candidate(candidate_path(self.store, path.name))
                    item["protocol_name"] = protocol.protocol_name
                    result.append(item)
            except (ValueError, OSError, HubRuntimeError):
                result.append({"candidate_id": path.name, "state": "invalid", "registered": False, "execution_allowed": False})
        return result

    def _card(self, kind: str, ref_id: str, context: Any) -> ProtocolInterfaceCard:
        catalog = self.interface_catalog(context)
        card = next((item for item in catalog.interfaces if item.kind.value == kind and item.ref_id == ref_id), None)
        if card is None:
            raise ValueError("The interface is not in this current owner catalog")
        return card

    def wrap(self, kind: str, ref_id: str, context: Any) -> dict[str, Any]:
        card = self._card(kind, ref_id, context)
        digest = sequence_canonical_hash({"kind": kind, "ref_id": ref_id})
        node_kind = card.kind.value
        definition = {
            "protocol_id": f"portable.capability_{digest[:24]}",
            "protocol_name": card.display_name[:128], "version": card.version or "1.0.0",
            "description": card.description or "Passive capability material; execution requires the original owner.",
            "entry_node": "capability", "nodes": [
                {"node_id": "capability", "node_type": node_kind, "title": card.display_name[:128], "interface_ref": card.ref().model_dump(mode="json")},
                {"node_id": "done", "node_type": "output", "title": "Output"},
            ], "bindings": [{"from_node": "capability", "to_node": "done"}],
        }
        protocol = AbilityProtocol.model_validate(definition)
        return self._snapshot_protocol(protocol, context)

    def _owned_protocol(self, identifier: str, context: Any, *, pin: ProtocolVersionPin | None = None) -> OwnedProtocolMaterial | None:
        from ..errors import HUB_SEQUENCE_PROTOCOL_UNKNOWN
        try:
            protocol = self.protocols.get_exact(pin) if pin is not None else self.protocols.get(identifier)
        except HubRuntimeError as exc:
            if exc.code != HUB_SEQUENCE_PROTOCOL_UNKNOWN:
                raise
            return None
        if protocol.protocol_id != identifier:
            raise ValueError("Owned subdefinitions require exact protocol IDs, not aliases")
        original = self.registered_candidate(identifier, version=pin.version) if pin is not None else self.registered_candidate(identifier)
        if original:
            candidate = candidate_path(self.store, original)
            pinned, _, _ = _load_candidate(candidate)
            if pinned.protocol_id != identifier or pinned.version != protocol.version:
                raise ValueError("The original protocol head changed during package assembly")
            files = directory_files(candidate)
            files.pop("published_manifest.json", None)
            if "portable_manifest.json" in files:
                manifest = self.store.inspect_portable_candidate(original)
                nested = [PackageProtocolDeclaration(parent_definition_path=item.parent_definition_path,
                    node_id=item.node_id, child_protocol_id=item.child_protocol_id, child_version=item.child_version,
                    child_definition_hash=item.child_definition_hash, definition_path=item.definition_path)
                    for item in manifest.nested_protocols]
                return OwnedProtocolMaterial(pinned, files, manifest.references, manifest.required_paths, manifest.requirements, nested, manifest.owned_materials)
            protocol = pinned
        else:
            files = {}
        materials, references, required, captures = self._capture_resources(protocol, context)
        return OwnedProtocolMaterial(protocol, {**files, **materials}, references, required,
            nested_protocols=self._nested_declarations(protocol), owned_materials=captures)

    def _snapshot_resources(self, protocol: AbilityProtocol, context: Any, *, skip_refs: set[tuple[str, str]] | None = None) -> tuple[dict[str, bytes], list[PackageReference], list[str]]:
        materials: dict[str, bytes] = {}
        mappings = []
        required_paths = []
        catalog = self.interface_catalog(context)
        cards = {(item.kind.value, item.ref_id): item for item in catalog.interfaces} if catalog is not None else {}
        for kind, ref_id in sorted(protocol_refs(protocol)):
            if skip_refs is not None and (kind, ref_id) in skip_refs:
                continue
            card = cards.get((kind, ref_id))
            if card is None and kind != "script":
                continue  # Report an unresolved owned reference, not an invented external.
            prefix = f"materials/{kind}/{sequence_canonical_hash(ref_id)[:24]}"
            definition_path = f"{prefix}/interface.json"
            materials[definition_path] = public_definition_bytes(card.model_dump(mode="json") if card is not None else {"kind": kind, "ref_id": ref_id})
            paths = [definition_path]
            requirements = []
            if kind == "script":
                sources, missing = self.script_materials_provider(protocol, ref_id, prefix)
                materials.update(sources)
                paths.extend(sorted(sources))
                required_paths.extend(missing)
                requirements.append(PackageRequirement(requirement_id="yichen_sequence_framework", kind="owner_runtime", reason="Declared SCRIPT source is passive; Python, framework modules and any external libraries must be separately installed, verified and authorized by the destination owner."))
            elif card.kind == ProtocolInterfaceKind.SKILL:
                tree = registered_skill_tree(self.project_root, card.ref_id, f"{prefix}/skill")
                materials.update(tree)
                paths.extend(sorted(tree))
                requirements.append(PackageRequirement(requirement_id=f"skill_runtime:{ref_id}", kind="owner_runtime", reason="Skill material is passive; the destination must explicitly bind its skill owner and declared environment dependencies."))
            else:
                requirements.append(PackageRequirement(requirement_id=f"{kind}_runtime:{ref_id}", kind=("external_service" if card.kind == ProtocolInterfaceKind.MCP else "owner_runtime"), reason="The original interface/runtime must be installed and authorized separately; a public definition is not its execution authority."))
            mappings.append(PackageReference(kind=kind, ref_id=ref_id, paths=paths, requirements=requirements))
        return materials, mappings, sorted(set(required_paths))

    def _snapshot_protocol(self, protocol: AbilityProtocol, context: Any) -> dict[str, Any]:
        materials, mappings, required_paths = self._snapshot_resources(protocol, context)
        manifest, path = self.store.save_portable_candidate(protocol, materials=materials, references=mappings, required_paths=required_paths, requirements=[])
        return summary(manifest, path.name)

    def export(self, kind: str, identifier: str, context: Any = None, *, version: str | None = None) -> dict[str, Any]:
        if version is not None and kind != "protocol":
            raise ValueError("Only a protocol history request accepts an explicit version; candidates already have exact identities")
        if kind == "candidate":
            candidate_id = identifier
        elif kind == "protocol":
            original = (self.registered_candidate(identifier, version=version) if version is not None
                        else self.registered_candidate(identifier))
            if original:
                pinned, _, _ = _load_candidate(candidate_path(self.store, original))
                if pinned.protocol_id != identifier or (version is not None and pinned.version != version):
                    raise ValueError("The original accepted candidate does not match the exact history request")
                candidate_id = original
            else:
                protocol = self.protocols.get(identifier)
                if version is not None and (protocol.protocol_id != identifier or protocol.version != version):
                    raise ValueError("The exact protocol version is unavailable; export never substitutes its current head")
                original = self.registered_candidate(protocol.protocol_id)
                candidate_id = original or self._snapshot_protocol(protocol, context)["candidate_id"]
        elif kind in {item.value for item in ProtocolInterfaceKind}:
            candidate_id = self.wrap(kind, identifier, context)["candidate_id"]
        else:
            raise ValueError("Unsupported package export target")
        manifest, path = self.store.export_candidate_zip(candidate_id, self.artifact_root)
        result = summary(manifest, candidate_id)
        result.update(artifact_id=manifest.manifest_hash, filename=f"{manifest.manifest_hash}.zip", archive_sha256=hash_bytes(read_owned_file(path, max_bytes=MAX_PACKAGE_BYTES)))
        return result

    def artifact_path(self, artifact_id: str) -> Path:
        if len(artifact_id) != 64 or any(character not in "0123456789abcdef" for character in artifact_id):
            raise ValueError("Use the exact package artifact_id returned by the owner")
        return self.artifact_root / f"{artifact_id}.zip"

    def inspect_export(self, candidate_id: str, artifact_id: str) -> dict[str, Any]:
        # Canonical author candidates gain a portable manifest only in the ZIP.
        protocol, package, _ = _load_candidate(candidate_path(self.store, candidate_id))
        files = read_archive(read_owned_file(self.artifact_path(artifact_id), max_bytes=MAX_PACKAGE_BYTES))
        manifest = verify_manifest(files, protocol, package.package_hash)
        if manifest.manifest_hash != artifact_id:
            raise ValueError("The exported artifact does not match its exact owner identity")
        return summary(manifest, candidate_id)
