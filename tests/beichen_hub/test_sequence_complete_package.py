from __future__ import annotations

import io
import json
import stat
import zipfile
from contextlib import contextmanager
from pathlib import Path
from dataclasses import replace
from types import SimpleNamespace

import pytest
from jsonschema import Draft202012Validator

from core.beichen_hub.contracts import AbilityProtocol, AttachmentContentPart, AttachmentLocator, AttachmentLocatorKind, AttachmentMediaType, AttachmentReference, LogicalWorkThreadRef, ProtocolInterfaceCard, ProtocolInterfaceCatalogSnapshot, ProtocolInterfaceKind, ToolCallItem, ToolExecutionStatus
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.sequence_protocol.management import ProtocolCompositionAuthor
from core.beichen_hub.sequence_protocol.package import FileAbilityProtocolProvider, ProtocolPackageStore, _load_candidate
from core.beichen_hub.sequence_protocol.package_archive import MANIFEST_NAME, archive_bytes, hash_bytes, read_archive
from core.beichen_hub.sequence_protocol.package_capabilities import SequencePackageCapabilityProvider, SequencePackageHandler
from core.beichen_hub.sequence_protocol.package_manifest import PackageReference, PackageRequirement
from core.beichen_hub.sequence_protocol.package_materials import current_attachment_bytes
from core.beichen_hub.sequence_protocol.package_portable import directory_files
from core.beichen_hub.sequence_protocol.package_service import SequencePackageService
from .test_capability_executor import setup_executor
from .runtime_factories import message_event


def complete_protocol():
    return AbilityProtocol.model_validate({
        "protocol_id": "synthetic.complete", "protocol_name": "Synthetic complete material",
        "version": "1.0.0", "description": "No user material, credentials or provider requests.", "entry_node": "script",
        "nodes": [
            {"node_id": "script", "node_type": "script", "title": "Script", "interface_ref": {"kind": "script", "ref_id": "synthetic.script"}},
            {"node_id": "choice", "node_type": "condition", "title": "Choice"},
            {"node_id": "mcp", "node_type": "mcp", "title": "MCP", "interface_ref": {"kind": "mcp", "ref_id": "synthetic.mcp"}},
            {"node_id": "skill", "node_type": "skill", "title": "Skill", "interface_ref": {"kind": "skill", "ref_id": "synthetic.skill"}},
            {"node_id": "done", "node_type": "output", "title": "Done"},
        ],
        "bindings": [{"from_node": "script", "to_node": "choice"},
                     {"from_node": "choice", "to_node": "mcp", "label": "remote"},
                     {"from_node": "choice", "to_node": "skill", "is_default": True},
                     {"from_node": "mcp", "to_node": "skill"}, {"from_node": "skill", "to_node": "done"}],
        "metadata": {"custom_passive": {"future_field": [1, "kept"], "approval_ref": "not-authority"}},
    })


def materials():
    return {
        "materials/script/main.py": b"raise RuntimeError('must never execute')\r\n",
        "materials/script/deps/util.py": b"VALUE = 7\n",
        "materials/mcp/definition.json": b'{"transport":"https","url":"https://synthetic.invalid","custom":{"keep":true}}\n',
        "materials/skill/SKILL.md": b"# Synthetic\n[Reference](references/nested.md)\n",
        "materials/skill/references/nested.md": b"See ../skills/sub/SKILL.md\n",
        "materials/skill/skills/sub/SKILL.md": b"# Nested skill\n",
        "materials/skill/skills/sub/scripts/helper.py": b"VALUE = 8\r\n",
        "materials/skill/templates/template.txt": b"literal template\n",
        "materials/skill/assets/picture.png": b"\x89PNG\r\n\x1a\nsynthetic-resource\0",
        "materials/skill/bin/owned-helper.exe": b"MZ\0synthetic-declared-passive-owned-bytes\xff",
    }


def references():
    return [
        PackageReference(kind="script", ref_id="synthetic.script", paths=["materials/script/main.py", "materials/script/deps/util.py"]),
        PackageReference(kind="mcp", ref_id="synthetic.mcp", paths=["materials/mcp/definition.json"], requirements=[PackageRequirement(requirement_id="synthetic_remote", kind="external_service", reason="A separately authorized destination MCP service is required; do not connect on import.")]),
        PackageReference(kind="skill", ref_id="synthetic.skill", paths=[path for path in materials() if path.startswith("materials/skill/")]),
    ]


def save_complete(store, *, files=None, required=None):
    return store.save_portable_candidate(complete_protocol(), materials=materials() if files is None else files,
        references=references(), required_paths=list(materials()) if required is None else required,
        requirements=[PackageRequirement(requirement_id="synthetic_secret_setup", kind="secret", reason="Destination must configure its own credential; no credential bytes are carried.")])


@pytest.mark.parametrize("content", [b"", b"short material"])
def test_owned_material_read_scales_with_file_and_detects_growth(tmp_path, monkeypatch, content):
    from core.beichen_hub.sequence_protocol import package_archive

    path = tmp_path / "note.md"
    path.write_bytes(content)
    fdopen = package_archive.os.fdopen
    requested = []

    @contextmanager
    def observe(fd, mode):
        with fdopen(fd, mode) as stream:
            def read(size):
                requested.append(size)
                if len(requested) == 2:
                    with path.open("ab") as writer:
                        writer.write(b"more")
                return stream.read(size)

            yield SimpleNamespace(fileno=stream.fileno, read=read)

    with monkeypatch.context() as patch:
        patch.setattr(package_archive.os, "fdopen", observe)
        assert package_archive.read_owned_file(path) == content
        with pytest.raises(ValueError, match="changed during read"):
            package_archive.read_owned_file(path)
        with pytest.raises(ValueError, match="bounded"):
            package_archive.read_owned_file(path, max_bytes=len(content) + 1)
    assert requested == [len(content) + 1] * 2


def test_complete_roundtrip_without_registration_restart_and_every_byte(tmp_path):
    source = ProtocolPackageStore(tmp_path / "source-candidates")
    manifest, original = save_complete(source)
    assert manifest.carried_materials_complete and not manifest.runtime_dependencies_verified
    _, archive = source.export_candidate_zip(original.name, tmp_path / "source-artifacts")
    source_files = directory_files(original)
    assert read_archive(archive.read_bytes()) == source_files
    target = ProtocolPackageStore(tmp_path / "target-candidates")
    imported, candidate = target.import_portable_zip(archive.read_bytes())
    assert imported == manifest and directory_files(candidate) == source_files
    assert _load_candidate(candidate)[0] == complete_protocol()
    assert FileAbilityProtocolProvider(target.root).load() == ()
    assert not (candidate / "published_manifest.json").exists()
    restarted = ProtocolPackageStore(target.root)
    _, exported = restarted.export_candidate_zip(candidate.name, tmp_path / "target-artifacts")
    assert exported.read_bytes() == archive.read_bytes()
    _, repeated = restarted.import_portable_zip(archive.read_bytes())
    assert repeated == candidate and len(list(target.root.iterdir())) == 1
    assert directory_files(candidate)["materials/skill/bin/owned-helper.exe"] == materials()["materials/skill/bin/owned-helper.exe"]
    author = ProtocolCompositionAuthor(tmp_path / "not-an-authority")
    author.store = restarted
    with pytest.raises(ValueError, match="metadata|only TOOL"):
        author._candidate(candidate.name)
    with pytest.raises(HubRuntimeError, match="does not grant"):
        target.publish_candidate(candidate.name, approval_ref="forged", static_check_receipt={}, sandbox_check_receipt={})
    assert FileAbilityProtocolProvider(target.root).load() == ()


def test_missing_dependency_is_incomplete_not_relabeled_external_and_version_is_immutable(tmp_path):
    store = ProtocolPackageStore(tmp_path / "candidates")
    _, old = save_complete(store)
    original = directory_files(old)
    files = materials()
    del files["materials/script/deps/util.py"]
    missing, changed = save_complete(store, files=files)
    assert changed != old
    assert not missing.carried_materials_complete
    assert "materials/script/deps/util.py" in missing.missing_materials
    assert all(item.requirement_id != "materials/script/deps/util.py" for item in missing.requirements)
    assert directory_files(old) == original
    _, artifact = store.export_candidate_zip(changed.name, tmp_path / "artifacts")
    restored, _ = ProtocolPackageStore(tmp_path / "other").import_portable_zip(artifact.read_bytes())
    assert restored.missing_materials == missing.missing_materials


@pytest.mark.parametrize("damage", ["extra", "missing", "corrupt", "manifest", "published"])
def test_archive_tamper_never_exposes_partial_candidate(tmp_path, damage):
    source = ProtocolPackageStore(tmp_path / "source")
    _, candidate = save_complete(source)
    files = directory_files(candidate)
    if damage == "extra": files["materials/extra.txt"] = b"undeclared"
    elif damage == "missing": del files["materials/skill/assets/picture.png"]
    elif damage == "corrupt": files["materials/script/main.py"] = b"altered"
    elif damage == "manifest": files[MANIFEST_NAME] = files[MANIFEST_NAME].replace(b'"inert"', b'"registered"')
    else: files["published_manifest.json"] = b'{"approval_ref":"not-authority"}'
    target = ProtocolPackageStore(tmp_path / "target")
    with pytest.raises((ValueError, HubRuntimeError)):
        target.import_portable_zip(archive_bytes(files))
    assert not target.root.exists() or list(target.root.iterdir()) == []


@pytest.mark.parametrize("names", [
    ["../outside"], ["C:/outside"], ["materials/a:stream"], ["materials/CON"],
    ["materials/a."], ["materials/a\\b"], ["materials/a", "materials/A"],
    ["materials/a", "materials/a/b"], ["materials/.env"],
    ["materials/e\u0301", "materials/\u00e9"],
])
def test_archive_path_admission_before_any_write(names):
    output = io.BytesIO()
    with zipfile.ZipFile(output, "w") as archive:
        for name in names: archive.writestr(name, b"passive")
    data = output.getvalue()
    # Windows ZipInfo writers normalize separators before emitting headers.
    # Make the actual wire name noncanonical, not only the Python input.
    for name in names:
        if "\\" in name:
            data = data.replace(name.replace("\\", "/").encode(), name.encode())
    with pytest.raises((ValueError, HubRuntimeError)):
        read_archive(data)


def test_link_and_expansion_budgets_are_rejected_without_native_faults(monkeypatch):
    output = io.BytesIO()
    with zipfile.ZipFile(output, "w") as archive:
        item = zipfile.ZipInfo("materials/link")
        item.external_attr = (stat.S_IFLNK | 0o777) << 16
        archive.writestr(item, "../outside")
    with pytest.raises((ValueError, HubRuntimeError)):
        read_archive(output.getvalue())
    from core.beichen_hub.capabilities.engineering.filesystem import EngineeringFileService
    monkeypatch.setattr(EngineeringFileService, "_MAX_ZIP_BYTES", 2)
    with pytest.raises((ValueError, HubRuntimeError)):
        read_archive(archive_bytes({"materials/plain": b"three"}))


def attachment_context(path):
    attachment = AttachmentReference(media_type=AttachmentMediaType.FILE, filename=path.name, size_bytes=path.stat().st_size,
        locators=[AttachmentLocator(kind=AttachmentLocatorKind.LOCAL_PATH, value=str(path))])
    event = message_event("synthetic-package-attachment")
    event = event.model_copy(update={"payload": event.payload.model_copy(update={"content": [*event.payload.content, AttachmentContentPart(attachment=attachment)]})})
    return SimpleNamespace(root_event=event, event_id=event.event_id, source=event.source, actor=event.actor, session=event.session,
                           current_execution_id="exec_" + "a" * 32), attachment.attachment_id


def service(tmp_path, store, cards=()):
    catalog = ProtocolInterfaceCatalogSnapshot.create(generation=1, interfaces=list(cards))
    return SequencePackageService(store=store, project_root=tmp_path, protocols=SimpleNamespace(), interfaces=SimpleNamespace(), interface_catalog=lambda context: catalog)


def test_actual_attachment_and_original_executor_receipt_and_model_guard(tmp_path):
    source = ProtocolPackageStore(tmp_path / "source")
    _, candidate = save_complete(source)
    _, archive = source.export_candidate_zip(candidate.name, tmp_path / "source-artifacts")
    target_service = service(tmp_path, ProtocolPackageStore(tmp_path / "target"))
    context, attachment_id = attachment_context(archive)
    result = SequencePackageHandler(target_service, "import").execute({"attachment_id": attachment_id}, context)
    assert result.effect_receipt.owner_id == "beichen.sequence_protocol"
    assert result.output["state"] == "imported" and not result.output["registered"] and not result.output["execution_allowed"]
    assert target_service.inspect(result.output["candidate_id"])["manifest_hash"] == result.output["manifest_hash"]
    with pytest.raises(ValueError): current_attachment_bytes(context, "att_" + "0" * 32)
    with pytest.raises(ValueError): current_attachment_bytes(SimpleNamespace(**{**vars(context), "event_id": "evt_" + "0" * 32}), attachment_id)
    registrations = SequencePackageCapabilityProvider(target_service).load()
    from core.beichen_hub.capabilities.labels import CAPABILITY_DISPLAY_NAMES
    for registration in registrations:
        Draft202012Validator.check_schema(registration.definition.input_schema)
        assert any("\u4e00" <= character <= "\u9fff" for character in CAPABILITY_DISPLAY_NAMES[registration.definition.capability_id])
        assert any("\u4e00" <= character <= "\u9fff" for character in registration.definition.description)
    registry, executor, _, catalog, owner_context = setup_executor(tmp_path / "executor", registrations)
    try:
        model_context = replace(owner_context, logical_work_thread=LogicalWorkThreadRef())
        denied = executor.execute_ordered([ToolCallItem(tool_name="beichen_sequence_inspect_package", arguments={"candidate_id": candidate.name})], catalog=catalog, context=model_context).results[0]
        assert denied.status == ToolExecutionStatus.DENIED
        imported_event = context.root_event
        local = replace(owner_context, root_event=imported_event, event_id=imported_event.event_id, source=imported_event.source, actor=imported_event.actor, session=imported_event.session)
        imported = executor.execute_ordered([ToolCallItem(tool_name="beichen_sequence_import_package", arguments={"attachment_id": attachment_id})], catalog=catalog, context=local).results[0]
        assert imported.status == ToolExecutionStatus.SUCCEEDED, imported
        assert imported.output["candidate_id"] == result.output["candidate_id"]
    finally:
        executor.stop()
        registry.stop()


def test_registered_skill_wrap_preserves_nested_and_compiled_bytes_and_secret_blocks(tmp_path):
    root = tmp_path / "skills" / "synthetic"
    for relative, content in {"SKILL.md": b"# Synthetic\n", "skills/sub/SKILL.md": b"# Nested\n", "bin/tool.exe": b"MZ\0passive", "assets/image.png": b"PNG\0"}.items():
        path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content)
    card = ProtocolInterfaceCard(kind=ProtocolInterfaceKind.SKILL, ref_id="skills/synthetic/SKILL.md", display_name="Synthetic skill")
    owner = service(tmp_path, ProtocolPackageStore(tmp_path / "candidates"), (card,))
    wrapped = owner.wrap("skill", card.ref_id, None)
    assert wrapped["carried_materials_complete"] and not wrapped["execution_allowed"]
    files = directory_files(owner.store.root / wrapped["candidate_id"])
    assert any(path.endswith("/skills/sub/SKILL.md") for path in files)
    assert next(value for path, value in files.items() if path.endswith("/bin/tool.exe")) == b"MZ\0passive"
    (root / ".env").write_bytes(b"SYNTHETIC_SECRET_CANARY")
    with pytest.raises(ValueError, match="credential"):
        owner.wrap("skill", card.ref_id, None)
    assert all(b"SYNTHETIC_SECRET_CANARY" not in value for value in files.values())
    definition = complete_protocol().model_dump(mode="json")
    definition["metadata"]["api_key"] = "SYNTHETIC_SECRET_CANARY"
    with pytest.raises(ValueError, match="Secret-bearing"):
        owner.create({"definition": definition}, None)


def test_script_without_original_material_owner_reports_internal_gap(tmp_path):
    card = ProtocolInterfaceCard(kind=ProtocolInterfaceKind.SCRIPT, ref_id="synthetic.script", display_name="Synthetic script")
    owner = service(tmp_path, ProtocolPackageStore(tmp_path / "candidates"), (card,))
    wrapped = owner.wrap("script", card.ref_id, None)
    assert not wrapped["carried_materials_complete"]
    assert any(path.endswith("UNRESOLVED_SCRIPT") for path in wrapped["missing_materials"])


def test_conversation_zip_tree_create_export_and_original_attachment_import(tmp_path):
    material_zip = tmp_path / "synthetic-materials.zip"
    material_zip.write_bytes(archive_bytes({name.removeprefix("materials/"): value for name, value in materials().items()}))
    context, attachment_id = attachment_context(material_zip)
    owner = service(tmp_path, ProtocolPackageStore(tmp_path / "candidates"))
    created = SequencePackageHandler(owner, "create").execute({
        "definition": complete_protocol().model_dump(mode="json"),
        "materials": [{"attachment_id": attachment_id, "destination": "materials", "format": "zip_tree"}],
        "references": [reference.model_dump(mode="json") for reference in references()],
        "required_paths": list(materials()),
    }, context)
    # A tree needs a directory prefix, not permission to resolve a model path.
    assert created.output["carried_materials_complete"]
    carried = directory_files(owner.store.root / created.output["candidate_id"])
    assert {name: carried[name] for name in materials()} == materials()
    exported = SequencePackageHandler(owner, "export").execute({"kind": "candidate", "id": created.output["candidate_id"]}, context)
    attachment = exported.output["_response_attachments"][0]
    archive = Path(attachment["locators"][0]["value"])
    assert attachment["size_bytes"] == archive.stat().st_size
    imported_context, exported_id = attachment_context(archive)
    target = service(tmp_path / "target", ProtocolPackageStore(tmp_path / "target-candidates"))
    imported = SequencePackageHandler(target, "import").execute({"attachment_id": exported_id}, imported_context)
    assert imported.output["manifest_hash"] == created.output["manifest_hash"]
    assert directory_files(target.store.root / imported.output["candidate_id"]) == carried


def test_declared_script_owner_static_closure_and_hash_pin_without_execution(tmp_path, monkeypatch):
    from core.beichen_hub.sequence_protocol import package_script_materials
    from core.beichen_hub.sequence_protocol.script_manifest import TrustedScriptHandler, TrustedScriptManifest

    root = tmp_path / "synthetic-script-owner"
    sources = {"main.py": b"from .nested import helper\nraise RuntimeError('must not run')\r\n",
               "nested/__init__.py": b"# declared initializer\n",
               "nested/helper.py": b"from . import deep\nVALUE = deep.VALUE\n",
               "nested/deep.py": b"VALUE = 7\n"}
    for name, value in sources.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(value)
    monkeypatch.setattr(package_script_materials, "__file__", str(root / "package_script_materials.py"))
    handler = TrustedScriptHandler(protocol_id="synthetic.complete", node_id="script",
        module_name="core.beichen_hub.sequence_protocol.main", source_path=root / "main.py",
        source_sha256=hash_bytes(sources["main.py"]), interface_ref_id="synthetic.script")
    manifest = TrustedScriptManifest((handler,))
    carried, missing = package_script_materials.script_materials(manifest, complete_protocol(), "synthetic.script", "materials/script")
    assert not missing
    assert carried == {f"materials/script/source/{name}": value for name, value in sources.items()}
    (root / "main.py").write_bytes(b"ALTERED_OWNER_SOURCE")
    with pytest.raises(ValueError, match="owner-pinned hash"):
        package_script_materials.script_materials(manifest, complete_protocol(), "synthetic.script", "materials/script")
    (root / "main.py").write_bytes(sources["main.py"])
    (root / "nested/helper.py").write_bytes(b"import importlib\nimportlib.import_module('unknown')\n")
    _, missing = package_script_materials.script_materials(manifest, complete_protocol(), "synthetic.script", "materials/script")
    assert missing == ["materials/script/source/UNRESOLVED_DYNAMIC_IMPORT"]


def test_archive_reader_failure_and_export_headroom_are_bounded(monkeypatch):
    from core.beichen_hub.sequence_protocol import package_archive

    with pytest.raises(ValueError, match="readable"):
        read_archive(b"not-a-zip")
    highly_compressible = {"materials/passive.bin": b"\0" * (2 * 1024 * 1024)}
    assert read_archive(archive_bytes(highly_compressible)) == highly_compressible
    monkeypatch.setattr(package_archive, "MAX_PACKAGE_BYTES", 200)
    with pytest.raises(ValueError, match="archive byte budget"):
        archive_bytes({"materials/plain": b"a" * 100})


def test_imported_tool_graph_requires_original_disclosure_registration_and_execution_guards(tmp_path):
    from core.beichen_hub import CapabilityRegistration, RuntimeStateConfig, RuntimeStateService
    from core.beichen_hub.capabilities.builtins import _DescribeCapabilityHandler
    from .test_capability_executor import definition, FunctionHandler
    from .test_sequence_standard_author import sample

    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "synthetic-runtime")))
    state.start()
    author = ProtocolCompositionAuthor(tmp_path / "author", disclosures=state.capability_disclosures)
    echo = FunctionHandler(lambda arguments, context: arguments)
    registry, executor, _, _, context = setup_executor(tmp_path / "executor", [CapabilityRegistration(definition=definition("test.echo", "test_echo"), handler=echo)])
    context = replace(context, logical_work_thread=LogicalWorkThreadRef(), current_execution_id="exec_synthetic_import_registration")
    try:
        source = ProtocolPackageStore(tmp_path / "source")
        _, candidate = source.save_portable_candidate(AbilityProtocol.model_validate(sample()),
            materials={"materials/tool/interface.json": b'{"ref_id":"test.echo"}'},
            references=[PackageReference(kind="tool", ref_id="test.echo", paths=["materials/tool/interface.json"])],
            required_paths=["materials/tool/interface.json"], requirements=[])
        _, artifact = source.export_candidate_zip(candidate.name, tmp_path / "artifacts")
        _, imported = author.store.import_portable_zip(artifact.read_bytes())
        assert author.load() == ()
        with pytest.raises(ValueError, match="Describe every"):
            author.register(imported.name, None, context)
        _DescribeCapabilityHandler(disclosure_repository=state.capability_disclosures).execute({"name": "test.echo"}, context)
        admitted = author.register(imported.name, None, context)
        assert admitted["revision"] == 1 and author.load()[0].protocol_id == "synthetic.echo"
        denied = executor.execute_ordered([ToolCallItem(tool_name="test_echo", arguments={"value": 7})],
            catalog=context.catalog_snapshot, context=context).results[0]
        assert denied.status == ToolExecutionStatus.DENIED and echo.calls == 0
        assert ProtocolCompositionAuthor(author.root, disclosures=state.capability_disclosures).load()[0].version == "1.0.0"
    finally:
        executor.stop()
        registry.stop()
        state.stop()
