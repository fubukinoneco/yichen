import json
import shutil
import zipfile
from pathlib import Path

import pytest

from core.beichen_hub.contracts import (
    AbilityProtocol,
    ProtocolDisclosure,
    ProtocolNode,
    ProtocolNodeType,
)
from core.beichen_hub.sequence_protocol import (
    AbilityProtocolRegistry,
    FileAbilityProtocolProvider,
    ProtocolPackageStore,
    StandardProtocolFileProvider,
    StaticAbilityProtocolProvider,
    TrustedScriptManifest,
    bundled_trusted_script_manifest,
)
from core.beichen_hub.errors import HubRuntimeError


def test_registry_get_accepts_unique_protocol_name() -> None:
    protocol = AbilityProtocol(
        protocol_id="example.named_protocol",
        protocol_name="自定义协议名",
        description="A protocol with a user-facing custom name.",
        disclosure=ProtocolDisclosure.CORE,
        entry_node="start",
        nodes=[
            ProtocolNode(
                node_id="start",
                node_type=ProtocolNodeType.OUTPUT,
                title="Start",
            )
        ],
    )
    registry = AbilityProtocolRegistry(
        providers=(StaticAbilityProtocolProvider("test", (protocol,)),)
    )
    registry.start()
    try:
        assert registry.get("example.named_protocol") == protocol
        assert registry.get("自定义协议名") == protocol
    finally:
        registry.stop()


def test_standard_protocol_provider_exposes_progressive_markdown(
    tmp_path,
) -> None:
    folder = tmp_path / "sample"
    folder.mkdir()
    (folder / "PROTOCOL.md").write_text(
        """---
protocol_id: example.sample_protocol
protocol_name: Sample Protocol
version: 0.1.0
description: Sample protocol for markdown disclosure.
disclosure: core
entry_node: start
nodes:
  - node_id: start
    node_type: output
    title: Start
    frontend_fields:
      emphasis: quiet
    metadata:
      timeout_seconds: 17
frontend_fields:
  section: examples
when_to_use: Use for tests.
---

# Sample Protocol

This markdown is read after the protocol is selected.
""",
        encoding="utf-8",
    )
    loaded = StandardProtocolFileProvider(tmp_path).load()
    assert len(loaded) == 1
    metadata = loaded[0].metadata
    assert metadata["source_protocol_md"] == "sample/PROTOCOL.md"
    assert "Sample Protocol [example.sample_protocol]" in (
        metadata["registration_prompt"]
    )
    assert "This markdown is read" in metadata["protocol_markdown"]
    assert loaded[0].frontend_fields == {"section": "examples"}
    assert loaded[0].nodes[0].frontend_fields == {"emphasis": "quiet"}
    assert loaded[0].nodes[0].metadata == {"timeout_seconds": 17}


def test_protocol_package_store_exports_complete_zip_and_renames_collisions(
    tmp_path,
) -> None:
    protocol = AbilityProtocol(
        protocol_id="example.upload_protocol",
        protocol_name="Upload Protocol",
        description="Package export test.",
        disclosure=ProtocolDisclosure.CORE,
        entry_node="start",
        nodes=[
            ProtocolNode(
                node_id="start",
                node_type=ProtocolNodeType.OUTPUT,
                title="Start",
            )
        ],
    )
    store = ProtocolPackageStore(tmp_path / "packages")

    first_zip = store.export_zip(protocol, tmp_path / "exports")
    second_zip = store.export_zip(protocol, tmp_path / "exports")

    assert first_zip.name == "example__upload_protocol.zip"
    assert second_zip.name == "example__upload_protocol(1).zip"
    with zipfile.ZipFile(first_zip) as archive:
        names = set(archive.namelist())
    assert {
        "PROTOCOL.md",
        "REPAIR.md",
        "bindings.yaml",
        "manifest.yaml",
        "nodes.yaml",
        "policies.md",
        "protocol.json",
        "package.json",
        "candidate_manifest.json",
    }.issubset(names)


def test_protocol_package_store_saves_same_protocol_without_overwrite(
    tmp_path,
) -> None:
    protocol = AbilityProtocol(
        protocol_id="example.same_name",
        protocol_name="Same Name",
        description="Rename test.",
        disclosure=ProtocolDisclosure.CORE,
        entry_node="start",
        nodes=[
            ProtocolNode(
                node_id="start",
                node_type=ProtocolNodeType.OUTPUT,
                title="Start",
            )
        ],
    )
    store = ProtocolPackageStore(tmp_path / "packages")

    store.save(protocol)
    store.save(protocol)

    assert (tmp_path / "packages" / "example__same_name").exists()
    assert (tmp_path / "packages" / "example__same_name(1)").exists()


def test_sd_protocol_preserves_published_script_timeouts() -> None:
    root = (
        Path(__file__).parents[2]
        / "core"
        / "beichen_hub"
        / "sequence_protocol"
    )
    protocol = next(
        item
        for item in StandardProtocolFileProvider(root).load()
        if item.protocol_id == "sd_image_generation.generate"
    )
    timeouts = {
        node.node_id: node.metadata.get("timeout_seconds")
        for node in protocol.nodes
        if node.metadata
    }
    assert timeouts == {
        "detect_backend": 15,
        "cap_webui": 20,
        "cap_comfyui": 20,
        "webui_txt2img": 130,
        "comfyui_run": 130,
        "health_fallback": 130,
        "qq_send_image": 15,
    }


def test_bundled_script_manifest_is_release_published_and_complete() -> None:
    summary = bundled_trusted_script_manifest().summary()
    assert summary["handler_count"] == 15
    assert summary["manifest_version"] == 1
    assert summary["profile"] == "bundled_published_v1"
    assert len(str(summary["manifest_hash"])) == 64


def test_published_script_manifest_rejects_changed_source(tmp_path) -> None:
    source_root = (
        Path(__file__).parents[2]
        / "core"
        / "beichen_hub"
        / "sequence_protocol"
    )
    for name in ("browser_automation", "general_search", "sd_image_generation"):
        shutil.copytree(source_root / name, tmp_path / name)
    shutil.copy2(
        source_root / "bundled_script_manifest.json",
        tmp_path / "bundled_script_manifest.json",
    )
    changed = tmp_path / "general_search" / "search_mcp_router.py"
    changed.write_text(
        changed.read_text(encoding="utf-8") + "\n# changed after publication\n",
        encoding="utf-8",
    )

    with pytest.raises(
        RuntimeError,
        match="source hash changed after publication",
    ):
        TrustedScriptManifest.from_published_file(
            tmp_path / "bundled_script_manifest.json",
            package_root=tmp_path,
        )


def _publication_receipt(kind: str, package_hash: str) -> dict[str, str]:
    return {
        "check_kind": kind,
        "receipt_id": f"receipt-{kind}",
        "status": "passed",
        "subject_package_hash": package_hash,
    }


def test_file_protocol_provider_requires_checked_publication_by_default(
    tmp_path,
) -> None:
    protocol = AbilityProtocol(
        protocol_id="example.checked_package",
        protocol_name="Checked Package",
        description="Publication boundary test.",
        disclosure=ProtocolDisclosure.CORE,
        entry_node="start",
        nodes=[
            ProtocolNode(
                node_id="start",
                node_type=ProtocolNodeType.OUTPUT,
                title="Start",
            )
        ],
    )
    store = ProtocolPackageStore(tmp_path / "packages")
    package, candidate = store.save_candidate(protocol)

    assert FileAbilityProtocolProvider(store.root).load() == ()
    assert FileAbilityProtocolProvider(
        store.root,
        require_published_manifest=False,
    ).load() == (protocol,)

    publication = store.publish_candidate(
        candidate,
        approval_ref="approval:test-only:123",
        static_check_receipt=_publication_receipt(
            "static",
            package.package_hash,
        ),
        sandbox_check_receipt=_publication_receipt(
            "sandbox",
            package.package_hash,
        ),
    )

    assert publication.name == "published_manifest.json"
    assert FileAbilityProtocolProvider(store.root).load() == (protocol,)

    protocol_path = candidate / "protocol.json"
    tampered = json.loads(protocol_path.read_text(encoding="utf-8"))
    tampered["description"] = "Changed after approval."
    protocol_path.write_text(json.dumps(tampered), encoding="utf-8")
    with pytest.raises(HubRuntimeError):
        FileAbilityProtocolProvider(store.root).load()


def test_protocol_publication_rejects_wrong_check_subject(
    tmp_path,
) -> None:
    protocol = AbilityProtocol(
        protocol_id="example.rejected_package",
        protocol_name="Rejected Package",
        description="Fail-closed publication test.",
        disclosure=ProtocolDisclosure.CORE,
        entry_node="start",
        nodes=[
            ProtocolNode(
                node_id="start",
                node_type=ProtocolNodeType.OUTPUT,
                title="Start",
            )
        ],
    )
    store = ProtocolPackageStore(tmp_path / "packages")
    package, candidate = store.save_candidate(protocol)

    with pytest.raises(HubRuntimeError):
        store.publish_candidate(
            candidate,
            approval_ref="approval:test-only:bad-receipt",
            static_check_receipt=_publication_receipt("static", "0" * 64),
            sandbox_check_receipt=_publication_receipt(
                "sandbox",
                package.package_hash,
            ),
        )
