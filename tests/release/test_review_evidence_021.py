import hashlib
import importlib
import json
from pathlib import Path

import pytest


def test_tree_rejects_substituted_git_file_even_if_tar_agrees(monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).resolve().parents[2] / "tools/release"))
    media = importlib.import_module("collect-windows-media-sources")
    oid = hashlib.sha1(b"blob 1\0x").hexdigest()
    directory = b"100644 a\0" + bytes.fromhex(oid)
    tree = hashlib.sha1(f"tree {len(directory)}\0".encode() + directory).hexdigest()
    item = dict(path="a", type="blob", mode="100644", sha=oid, size=1)
    index = {"truncated": False, "tree": [item]}
    assert media.tree_blobs(index, tree) == {"a": item}
    item["sha"] = "f" * 40
    with pytest.raises(ValueError, match="differs"):
        media.tree_blobs(index, tree)


def test_source_delta_never_inherits_an_unread_file_or_swallows_a_block(monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).resolve().parents[2] / "tools/release"))
    review = importlib.import_module("compare-private-source-reviews")
    row = dict(path="old.png", size_bytes=1, sha256="a" * 64)
    prior = {"kind": "d05_local_snapshot_receipt", "publication_authorized": False, "files": [row]}
    finding = {"severity": "block", "path": "new.py"}
    audit = {"kind": "private_source_snapshot_preparation", "source_issues": [], "enumeration_warning_present": False,
             "candidates": [{"path": "old.png", "size_bytes": 1}, dict(row, path="new.py")], "findings": [finding]}
    report = review.compare(prior, audit)
    assert not report["publication_authorized"] and report["paths"]["unmeasured"] == ["old.png"]
    assert report["paths"]["new"] == ["new.py"] and report["blocking_findings"] == [finding]


def test_previously_reviewed_assets_must_still_match_on_disk(tmp_path, monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).resolve().parents[2] / "tools/release"))
    review = importlib.import_module("compare-private-source-reviews")
    name = "assets/brand/image.png"
    path = tmp_path / name
    path.parent.mkdir(parents=True)
    path.write_bytes(b"a")
    after = {"state": "review_required", "size_bytes": 1}
    assert review.measure_reviewed_resource(tmp_path, name, {}, after) == after
    previous = {"asset_family": "brand"}
    assert review.measure_reviewed_resource(tmp_path, name, previous, after)["sha256"] == hashlib.sha256(b"a").hexdigest()
    path.write_bytes(b"b")
    assert review.measure_reviewed_resource(tmp_path, name, previous, after)["sha256"] != hashlib.sha256(b"a").hexdigest()


def test_wiring_compares_owners_not_just_global_tool_names(monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).resolve().parents[2] / "tools/release"))
    wiring = importlib.import_module("inventory-021-feature-wiring")
    src = {"desktop/client": {"names": ["read"]}, "sidecar/client": {"names": ["read"]}}
    dst = {"desktop/client": {"names": ["read", "show"]}}
    assert wiring.tool_changes(src, dst) == {"desktop/client": {"missing": [], "added": ["show"]},
                                             "sidecar/client": {"missing": ["read"], "added": []}}


def test_wiring_rejects_mismatched_bytes_and_dangling_dependency(tmp_path, monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).resolve().parents[2] / "tools/release"))
    w = importlib.import_module("inventory-021-feature-wiring")
    name = "dependency-catalog.json"
    raw = json.dumps({"artifacts": [{"id": "desktop", "depends_on": ["missing"]}]}).encode()
    p = tmp_path / name
    p.write_bytes(raw)
    row = w.inv.Member(name, len(raw), hashlib.sha256(raw).hexdigest())
    source = w.inv.Inventory(tmp_path, "0.2.0", "b"*64, "a"*64, {name: row})
    with pytest.raises(ValueError, match="missing edge"):
        w.registered(source)
    p.write_bytes(raw.replace(b"missing", b"changed"))
    with pytest.raises(ValueError, match="sealed bytes"):
        w.registered(source)
