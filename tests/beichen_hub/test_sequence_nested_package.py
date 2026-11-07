from __future__ import annotations

import json
from dataclasses import replace
from types import SimpleNamespace

import pytest

from core.beichen_hub import CapabilityRegistration, RuntimeStateConfig, RuntimeStateService
from core.beichen_hub.capabilities.builtins import _DescribeCapabilityHandler
from core.beichen_hub.contracts import AbilityProtocol, ProtocolInterfaceCatalogSnapshot, sequence_canonical_hash
from core.beichen_hub.errors import HubRuntimeError, HUB_SEQUENCE_PROTOCOL_PACKAGE_PROVIDER_INVALID
from core.beichen_hub.sequence_protocol import AbilityProtocolRegistry
from core.beichen_hub.sequence_protocol.management import ProtocolCompositionAuthor
from core.beichen_hub.sequence_protocol.package import FileAbilityProtocolProvider, ProtocolPackageStore
from core.beichen_hub.sequence_protocol.package_archive import MANIFEST_NAME, archive_bytes
from core.beichen_hub.sequence_protocol.package_portable import directory_files
from core.beichen_hub.sequence_protocol.package_protocols import PackageProtocolDeclaration
from core.beichen_hub.sequence_protocol.package_service import SequencePackageService
from .test_capability_executor import definition, FunctionHandler, setup_executor
from .test_sequence_complete_package import attachment_context, complete_protocol, materials, references, save_complete, service
from .test_sequence_standard_author import sample


def parent_protocol(identifier="synthetic.parent", *, metadata=None):
    return AbilityProtocol.model_validate({
        "protocol_id": identifier, "protocol_name": "Synthetic parent", "version": "1.0.0",
        "description": "Passive nested definitions; no PROTOCOL execution owner is installed.", "entry_node": "first",
        "nodes": [{"node_id": "first", "node_type": "protocol", "title": "First", "metadata": metadata or {}},
                  {"node_id": "second", "node_type": "protocol", "title": "Second"},
                  {"node_id": "done", "node_type": "output", "title": "Done"}],
        "bindings": [{"from_node": "first", "to_node": "second"}, {"from_node": "second", "to_node": "done"}],
    })


def test_protocol_nodes_without_explicit_material_mapping_are_missing_not_metadata_authority(tmp_path):
    owner = service(tmp_path, ProtocolPackageStore(tmp_path / "candidates"))
    result = owner.create({"definition": parent_protocol(metadata={"protocol_id": "synthetic.complete"}).model_dump(mode="json")}, None)
    assert not result["carried_materials_complete"]
    assert result["missing_materials"] == ["protocol-node:synthetic.parent:first", "protocol-node:synthetic.parent:second"]
    assert result["nested_protocol_mapping_count"] == 0 and not result["execution_allowed"]


@pytest.mark.parametrize("missing_dependency", [False, True])
def test_parent_shared_full_child_attachment_roundtrip_restart_without_foreign_owner_lookup(tmp_path, missing_dependency):
    child_path = "materials/protocol/child.json"
    carried = {**materials(), child_path: complete_protocol().model_dump_json(indent=2).encode()}
    required = list(carried)
    if missing_dependency:
        del carried["materials/script/deps/util.py"]
    artifact = tmp_path / "synthetic-closure.zip"
    artifact.write_bytes(archive_bytes({name.removeprefix("materials/"): value for name, value in carried.items()}))
    context, attachment_id = attachment_context(artifact)
    owner = service(tmp_path, ProtocolPackageStore(tmp_path / "source"))
    result = owner.create({"definition": parent_protocol().model_dump(mode="json"),
        "materials": [{"attachment_id": attachment_id, "destination": "materials", "format": "zip_tree"}],
        "references": [item.model_dump(mode="json") for item in references()], "required_paths": required,
        "nested_protocols": [{"node_id": node, "child_protocol_id": "synthetic.complete", "definition_path": child_path}
                             for node in ("first", "second")]}, context)
    assert result["carried_materials_complete"] is not missing_dependency
    assert result["nested_protocol_mapping_count"] == 2
    if missing_dependency:
        assert result["missing_materials"] == ["materials/script/deps/util.py"]
    source = owner.store.root / result["candidate_id"]
    manifest = owner.store.inspect_portable_candidate(source.name)
    assert {item.definition_path for item in manifest.nested_protocols} == {child_path}
    files = directory_files(source)
    assert {name: files[name] for name in carried} == carried
    assert len([name for name in files if name.endswith("owned-helper.exe")]) == 1
    _, exported = owner.store.export_candidate_zip(source.name, tmp_path / "export")
    target = ProtocolPackageStore(tmp_path / "target")
    _, imported = target.import_portable_zip(exported.read_bytes())
    assert directory_files(imported) == files and FileAbilityProtocolProvider(target.root).load() == ()
    _, restarted = ProtocolPackageStore(target.root).export_candidate_zip(imported.name, tmp_path / "restart-export")
    assert restarted.read_bytes() == exported.read_bytes()


def test_finite_definition_cycle_is_carried_once_without_execution(tmp_path):
    root = parent_protocol()
    child = parent_protocol("synthetic.child")
    child_path = "materials/protocol/child.json"
    declarations = [PackageProtocolDeclaration(node_id=node, child_protocol_id=child.protocol_id, definition_path=child_path) for node in ("first", "second")]
    declarations += [PackageProtocolDeclaration(parent_definition_path=child_path, node_id=node, child_protocol_id=root.protocol_id, definition_path="protocol.json") for node in ("first", "second")]
    store = ProtocolPackageStore(tmp_path / "source")
    manifest, candidate = store.save_portable_candidate(root, materials={child_path: child.model_dump_json().encode()},
        references=[], required_paths=[child_path], requirements=[], nested_protocols=declarations)
    assert manifest.carried_materials_complete and len(manifest.nested_protocols) == 4
    _, artifact = store.export_candidate_zip(candidate.name, tmp_path / "export")
    target = ProtocolPackageStore(tmp_path / "target")
    restored, imported = target.import_portable_zip(artifact.read_bytes())
    assert restored == manifest and directory_files(imported) == directory_files(candidate)
    assert FileAbilityProtocolProvider(target.root).load() == ()


def test_unknown_owned_child_is_an_explicit_gap_without_new_registry_or_permission(tmp_path):
    protocols = AbilityProtocolRegistry()
    protocols.start()
    try:
        owner = SequencePackageService(store=ProtocolPackageStore(tmp_path / "candidates"), project_root=tmp_path,
            protocols=protocols, interfaces=SimpleNamespace(), interface_catalog=lambda context: ProtocolInterfaceCatalogSnapshot.create(generation=1, interfaces=[]))
        result = owner.create({"definition": parent_protocol().model_dump(mode="json"),
            "nested_protocols": [{"node_id": node, "child_protocol_id": "synthetic.missing"} for node in ("first", "second")]}, None)
        assert not result["carried_materials_complete"]
        assert "protocol-node:synthetic.parent:first" in result["missing_materials"]
        assert any(path.endswith("UNRESOLVED_DEFINITION") for path in result["missing_materials"])
        assert not protocols.list_protocols()
    finally:
        protocols.stop()


def test_owned_registered_child_uses_original_immutable_candidate_and_shared_bytes(tmp_path):
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime")))
    state.start()
    author = ProtocolCompositionAuthor(tmp_path / "author", disclosures=state.capability_disclosures)
    protocols = AbilityProtocolRegistry(providers=(author,))
    author.registry = protocols
    protocols.start()
    echo = FunctionHandler(lambda arguments, context: arguments)
    registry, executor, _, _, context = setup_executor(tmp_path / "executor", [CapabilityRegistration(definition=definition("test.echo", "test_echo"), handler=echo)])
    context = replace(context, current_execution_id="exec_synthetic_pinned_child")
    try:
        child = AbilityProtocol.model_validate(sample())
        child_files = {"materials/tool/interface.json": b'{"ref_id":"test.echo"}',
                       "materials/owned/bin/child.exe": b"MZ\0synthetic-owned-passive",
                       "materials/owned/skills/sub/SKILL.md": b"# Passive declared dependency\r\n"}
        from core.beichen_hub.sequence_protocol.package_manifest import PackageReference
        _, candidate = author.store.save_portable_candidate(child, materials=child_files,
            references=[PackageReference(kind="tool", ref_id="test.echo", paths=["materials/tool/interface.json"])],
            required_paths=list(child_files), requirements=[])
        _DescribeCapabilityHandler(disclosure_repository=state.capability_disclosures).execute({"name": "test.echo"}, context)
        author.register(candidate.name, None, context)
        original_bytes = directory_files(candidate)
        calls = []
        def pinned(identifier):
            calls.append(identifier)
            return author.registered_candidate(identifier)
        # The current registry adds standard_registration_revision. Packaging
        # must prefer the original definition bytes, not that display metadata.
        assert "standard_registration_revision" in protocols.get(child.protocol_id).metadata
        owner = SequencePackageService(store=author.store, project_root=tmp_path, protocols=protocols,
            interfaces=SimpleNamespace(), interface_catalog=lambda context: ProtocolInterfaceCatalogSnapshot.create(generation=1, interfaces=[]),
            registered_candidate=pinned)
        result = owner.create({"definition": parent_protocol().model_dump(mode="json"),
            "nested_protocols": [{"node_id": node, "child_protocol_id": child.protocol_id} for node in ("first", "second")]}, context)
        assert result["carried_materials_complete"] and calls == [child.protocol_id]
        assembled = directory_files(owner.store.root / result["candidate_id"])
        paths = {item.definition_path for item in owner.store.inspect_portable_candidate(result["candidate_id"]).nested_protocols}
        assert len(paths) == 1
        prefix = next(iter(paths)).removesuffix("/protocol.json")
        assert {name: assembled[f"{prefix}/{name}"] for name in original_bytes} == original_bytes
        assert echo.calls == 0 and len(author.load()) == 1
        _, artifact = owner.store.export_candidate_zip(result["candidate_id"], tmp_path / "export")
        _, imported = ProtocolPackageStore(tmp_path / "other").import_portable_zip(artifact.read_bytes())
        assert directory_files(imported) == assembled
    finally:
        executor.stop()
        registry.stop()
        protocols.stop()
        state.stop()


@pytest.mark.parametrize("failure", ["identity", "duplicate", "non_protocol", "unreachable", "pin"])
def test_nested_mapping_failure_cannot_claim_complete_or_publish_partial(tmp_path, failure):
    store = ProtocolPackageStore(tmp_path / "candidates")
    root = parent_protocol()
    path = "materials/protocol/child.json"
    files = {path: complete_protocol().model_dump_json().encode(), **materials()}
    declarations = [PackageProtocolDeclaration(node_id=node, child_protocol_id="synthetic.complete", definition_path=path) for node in ("first", "second")]
    if failure == "identity": declarations[0] = declarations[0].model_copy(update={"child_protocol_id": "synthetic.wrong"})
    elif failure == "duplicate": declarations.append(declarations[0])
    elif failure == "non_protocol": declarations[0] = declarations[0].model_copy(update={"node_id": "done"})
    elif failure == "unreachable":
        files["materials/protocol/unreachable.json"] = parent_protocol("synthetic.unreachable").model_dump_json().encode()
        declarations.append(PackageProtocolDeclaration(parent_definition_path="materials/protocol/unreachable.json", node_id="first", child_protocol_id="synthetic.complete", definition_path=path))
    if failure != "pin":
        with pytest.raises(ValueError):
            store.save_portable_candidate(root, materials=files, references=references(), required_paths=list(files), requirements=[], nested_protocols=declarations)
        assert not store.root.exists() or list(store.root.iterdir()) == []
        return
    _, candidate = store.save_portable_candidate(root, materials=files, references=references(), required_paths=list(files), requirements=[], nested_protocols=declarations)
    files = directory_files(candidate)
    document = json.loads(files[MANIFEST_NAME])
    document["nested_protocols"][0]["child_definition_hash"] = "0" * 64
    document["manifest_hash"] = sequence_canonical_hash({key: value for key, value in document.items() if key != "manifest_hash"})
    files[MANIFEST_NAME] = json.dumps(document).encode()
    target = ProtocolPackageStore(tmp_path / "target")
    with pytest.raises(HubRuntimeError) as invalid:
        target.import_portable_zip(archive_bytes(files))
    assert invalid.value.code == HUB_SEQUENCE_PROTOCOL_PACKAGE_PROVIDER_INVALID
    assert isinstance(invalid.value.__cause__, ValueError)
    assert str(invalid.value.__cause__) == "Subdefinition child pin mismatch"
    assert list(target.root.iterdir()) == []


def test_version_one_without_nested_protocols_remains_byte_faithful(tmp_path):
    source = ProtocolPackageStore(tmp_path / "source")
    _, candidate = save_complete(source)
    files = directory_files(candidate)
    manifest = json.loads(files[MANIFEST_NAME])
    manifest["manifest_version"] = 1
    del manifest["nested_protocols"]
    manifest["manifest_hash"] = sequence_canonical_hash({key: value for key, value in manifest.items() if key != "manifest_hash"})
    files[MANIFEST_NAME] = json.dumps(manifest).encode()
    artifact = archive_bytes(files)
    target = ProtocolPackageStore(tmp_path / "target")
    restored, imported = target.import_portable_zip(artifact)
    assert restored.manifest_version == 1 and directory_files(imported) == files
    _, exported = target.export_candidate_zip(imported.name, tmp_path / "export")
    assert exported.read_bytes() == artifact
