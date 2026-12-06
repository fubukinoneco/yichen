from base64 import b64encode
from hashlib import sha256
from threading import Event
from uuid import uuid4

import pytest

from core.beichen_hub.contracts import AbilityProtocol, canonical_json_hash
from core.beichen_hub.sequence_protocol.management import ProtocolCompositionAuthor
from core.beichen_hub.sequence_protocol.registry import AbilityProtocolRegistry
from core.beichen_hub.sequence_protocol.repo_install import RepositorySequenceError, SequenceRepositoryOwner


def fixture(tmp_path):
    source = ProtocolCompositionAuthor(tmp_path / "source")
    protocol = AbilityProtocol.model_validate({"protocol_id": "user.repository", "protocol_name": "Declarative",
        "version": "1", "description": "Read-only warehouse fixture", "entry_node": "done",
        "nodes": [{"node_id": "done", "node_type": "output", "title": "Done"}]})
    manifest, path = source.store.save_portable_candidate(protocol, materials={}, references=[], required_paths=[], requirements=[])
    _, archive = source.store.export_candidate_zip(path.name, tmp_path / "export")
    return protocol, manifest, archive.read_bytes()


def test_native_repository_registers_at_original_owner_and_recovers_exact_receipt(tmp_path, monkeypatch):
    protocol, manifest, raw = fixture(tmp_path)
    author = ProtocolCompositionAuthor(tmp_path / "owner")
    registry = AbilityProtocolRegistry(providers=(author,))
    registry.start()
    author.registry = registry
    owner = SequenceRepositoryOwner(author, 7)
    actor = {"owner_person_id": "person.local", "workspace_id": "workspace.local", "identity_epoch": "epoch-1", "worker_generation": 7}
    cancel = Event()
    transfer = uuid4().hex
    pending = "pending.repository"
    key = uuid4().hex

    def dispatch(phase, **payload):
        return owner.dispatch({"phase": phase, **actor, **payload}, cancelled=cancel)

    start = {"transfer_id": transfer, "pending_id": pending, "protocol_id": protocol.protocol_id,
             "version": protocol.version, "zip_sha256": sha256(raw).hexdigest(), "zip_size": len(raw)}
    assert dispatch("begin", **start)["next_offset"] == 0
    with pytest.raises(RepositorySequenceError, match="capture_missing"):
        dispatch("append", transfer_id=transfer, offset=0, content_base64=b64encode(raw).decode(), workspace_id="other")
    assert dispatch("append", transfer_id=transfer, offset=0, content_base64=b64encode(raw).decode())["next_offset"] == len(raw)
    preview = dispatch("finish", transfer_id=transfer)
    assert preview["binding"]["owner_content_sha256"] == manifest.manifest_hash
    assert not author.root.exists(), "inert archive inspection writes no candidate or active record"
    proof = {"candidate_id": preview["candidate_id"], "delivery_id": key, "pending_id": pending,
        "review_id": "modstore-review:fixture", "binding_sha256": canonical_json_hash(preview["binding"]),
        "zip_sha256": start["zip_sha256"], "owner_content_sha256": manifest.manifest_hash}
    with pytest.raises(RepositorySequenceError, match="integrity_mismatch"):
        dispatch("commit", **{**proof, "owner_content_sha256": "0" * 64})
    cancel.set()
    with pytest.raises(RepositorySequenceError, match="unavailable"):
        dispatch("commit", **proof)
    cancel.clear()
    assert dispatch("receipt", delivery_id=key) == {"receipt": None}
    def failed_reload():
        raise RuntimeError("fixture catalog reload failed")

    with monkeypatch.context() as context:
        context.setattr(registry, "reload", failed_reload)
        receipt = dispatch("commit", **proof)
    assert receipt["package_id"] == protocol.protocol_id and receipt["owner_record_ref"].startswith("seqreg_")
    assert author.is_active(protocol.protocol_id) and len(author.load()) == 1
    assert receipt["active"] is False, "durable registration alone does not mean the catalog loaded it"
    registry.reload()
    assert dispatch("receipt", delivery_id=key) == {"receipt": {**receipt, "active": True}}
    assert dispatch("commit", **proof) == {**receipt, "active": True}
    with pytest.raises(RepositorySequenceError, match="integrity_mismatch"):
        dispatch("commit", **{**proof, "binding_sha256": "d" * 64})
    owner = SequenceRepositoryOwner(ProtocolCompositionAuthor(author.root), 8)
    actor.update(worker_generation=8, identity_epoch="epoch-2")
    assert dispatch("receipt", delivery_id=key) == {"receipt": receipt}
    assert dispatch("receipt", delivery_id=key, workspace_id="other") == {"receipt": None}
