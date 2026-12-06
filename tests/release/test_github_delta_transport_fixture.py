from __future__ import annotations

import base64
import hashlib
import json

import pytest
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey

from tools.verify import prepare_github_upgrade_transport_fixture as fixture


def test_signed_test_releases_exercise_repair_and_range_without_installable_payload(tmp_path, monkeypatch):
    monkeypatch.setattr(fixture, "ROOT", tmp_path)
    validation = tmp_path / ".validation"
    validation.mkdir()
    output = validation / "isolated-github"
    fixture.make_delta_fixture(output)
    receipt = json.loads((output / "local-receipt.json").read_bytes())
    assert receipt["repository_id"] == 1462061679 and receipt["production_key_used"] is False and receipt["installable"] is False
    assert receipt["upload_order"] == ["0.2.0", "0.2.1"]
    before, after = receipt["releases"].values()
    assert before["target"]["build_id"] != after["target"]["build_id"]
    ranges = []
    for version, row in receipt["releases"].items():
        folder = output / version
        files = {member.name: member.read_bytes() for member in folder.iterdir()}
        assert set(files) == {"update.json", "update.json.minisig", "update-delta.json", "update-delta.json.minisig",
                              "delta-manifest.json", "delta-001.bin"}
        assert all(fixture.sha(raw) == row["attachments"][name]["sha256"] for name, raw in files.items())
        public = base64.b64decode(row["minisign_test_public_key"], validate=True)
        verifier = Ed25519PublicKey.from_public_bytes(public[10:])
        for name in ("update.json", "update-delta.json"):
            _, signature, comment, trusted = files[name + ".minisig"].splitlines()
            signature = base64.b64decode(signature, validate=True)
            assert signature[:2] == b"ED" and signature[2:10] == public[2:10]
            verifier.verify(signature[10:], hashlib.blake2b(files[name]).digest())
            verifier.verify(base64.b64decode(trusted, validate=True), signature[10:] + comment.removeprefix(b"trusted comment: "))
        note, index, manifest = (json.loads(files[name]) for name in ("update.json", "update-delta.json", "delta-manifest.json"))
        assert "source_manifest_sha256" not in note and note["supported_sources"] == ([] if version == "0.2.0" else [before["target"]["build_id"]])
        assert index["target"] == row["target"] and note["manifest_sha256"] == fixture.sha(files["delta-manifest.json"])
        assert "Not an installable program" in manifest["product"] and "executable" not in manifest
        assert [{key: entry[key] for key in ("path", "size_bytes", "sha256")} for entry in index["files"]] == manifest["program_files"]
        sample = row["example_range"]
        body = files[sample["asset"]][sample["start"]:sample["end"] + 1]
        assert len(body) == sample["size_bytes"] and fixture.sha(body) == sample["sha256"]
        assert 0 < len(body) < row["unchanged_model_bytes"] < row["asset_size_bytes"]
        ranges.append((body, index["files"][0]["sha256"]))
    assert ranges[0][0] != ranges[1][0] and ranges[0][1] == ranges[1][1]
    with pytest.raises(ValueError, match="new direct child"):
        fixture.make_delta_fixture(output)
