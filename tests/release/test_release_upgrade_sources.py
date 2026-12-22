"""Inert fixtures for the exact local exception and ordinary forward gates."""
from contextlib import ExitStack
from copy import deepcopy
import hashlib
import importlib
import json
from pathlib import Path

import pytest

from tests.release.fixtures.local_setup_026 import stage_pair


@pytest.fixture
def pair(tmp_path, monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).resolve().parents[2] / "tools/release"))
    gate = importlib.import_module("release_upgrade_sources")
    stage = importlib.import_module("stage-forward-codec-review")
    guard = importlib.import_module("release_data_guard")
    catalog = {"roots": [{"root_id": "DATA", "backup_scope": "whole_data"}],
               "owners": [{"owner": "yichen.maintenance", "leaves": [{"leaf_id": "ownership",
                           "root_binding": {"root_id": "DATA", "paths": ["installation.json"]}}]}],
               "source_bindings": [{"source_id": "s0142", "selector": "rust:const:STORE_VERSION",
                                    "value": 2, "sha256": "a" * 64}]}
    support = {"schema_version": 3, "helper": guard.HELPER, "persistent_owner_catalog": catalog,
               "owner_schema_matrix": {"db": 17}, "sidecar_schema_matrix": {"version": 2, "families": [
                   {"owner": "yichen.notebook", "engine": "sqlite", "schema_name": "notebook", "target_version": 2}]}}
    common = {"maintenance": support, "executable": "yichen.exe", "data_directory": "data", "model_assets": "embedded",
              "activation": {"startup_protocol": 2, "maintenance_policy": "program_only_no_migration", "selection": "whole_release"},
              "program_files": [{"path": p, "size_bytes": 23, "sha256": "1" * 64}
                                for p in (guard.TRUST, guard.MODEL_INVENTORY, guard.HELPER, "docs/readme.txt")]}
    sources = [{**common, "version": v, "build_id": b * 64} for v, b in (("0.2.4", "a"), ("0.2.5", "b"))]
    target = {**deepcopy(common), "version": "0.2.6", "source_revision": "source-export:test",
              "package_profile": "internal", "build_id": "c" * 64}
    target["activation"]["validated_from_build_ids"] = [s["build_id"] for s in sources]
    target["maintenance"]["sidecar_schema_matrix"]["families"][0]["target_version"] = 3
    new = target["maintenance"]["persistent_owner_catalog"]
    new["source_bindings"][0].update(value=3, sha256="b" * 64)
    for number, (leaf, path) in enumerate((("update-network-policy", "update-network-v1.json"),
                                          ("control-staging", "maintenance-control-staging/{hash}.next.json"),
                                          ("local-save-recovery", "local-save-recovery-v1/{hash}/admission"))):
        sid = f"s{740 + number:04}"
        new["source_bindings"].append({"source_id": sid, "path": f"apps/{leaf}.rs", "selector": "rust:module", "sha256": "d" * 64})
        new["owners"][0]["leaves"].append({"leaf_id": leaf, "preservation": "authoritative",
            "root_binding": {"root_id": "DATA", "paths": [path]}, "probe_binding": {"sources": [sid]}})
    new["owners"][0]["leaves"].sort(key=lambda row: row["leaf_id"])
    pins = [(s, stage.canonical(s)) for s in sources]
    reviews = stage_pair(tmp_path, monkeypatch, pins, target)
    return gate, guard, pins, reviews, target


@pytest.mark.parametrize("fault", [None, "source", "wrong_sealed_evidence", "failed_check", "missing_receipt",
                                    "network_path", "staging_root", "save_policy", "probe", "selector", "extra_leaf",
                                    "store", "matrix", "relabel", "unreviewed_pair", "borrowed_approval", "model_lock"])
def test_local_review_binds_the_entire_pair(pair, tmp_path, fault):
    gate, guard, pins, reviews, target = pair
    sources = [s for s, _ in pins]
    first, second = [s["build_id"] for s in sources]
    folder = (tmp_path / reviews[first]["path"]).parent
    new = target["maintenance"]["persistent_owner_catalog"]
    leaves = {row["leaf_id"]: row for row in new["owners"][0]["leaves"]}
    if fault == "source":
        sources[0]["maintenance"]["sidecar_schema_matrix"]["version"] += 1
    elif fault == "wrong_sealed_evidence":
        target["program_files"][-1]["sha256"] = "e" * 64
    elif fault == "failed_check":
        (folder / "interrupted_recovery.json").write_bytes(b'{"status":"failed"}')
    elif fault == "missing_receipt":
        (folder / "notebook_receipt_migration.json").write_bytes(b"{}")
    elif fault == "network_path":
        leaves["update-network-policy"]["root_binding"]["paths"] = ["unrelated-data.json"]
    elif fault == "staging_root":
        leaves["control-staging"]["root_binding"]["root_id"] = "USER_ORIGINALS"
    elif fault == "save_policy":
        leaves["local-save-recovery"]["preservation"] = "disposable"
    elif fault == "probe":
        leaves["local-save-recovery"]["probe_binding"]["sources"] = []
    elif fault == "selector":
        new["source_bindings"][-1]["selector"] = "rust:const:STORE_VERSION"
    elif fault == "extra_leaf":
        new["owners"][0]["leaves"].append({"leaf_id": "anything"})
    elif fault == "store":
        new["source_bindings"][0]["value"] = 2
    elif fault == "matrix":
        target["maintenance"]["owner_schema_matrix"]["db"] += 1
    elif fault == "relabel":
        target["version"] = "0.2.7"
    elif fault == "borrowed_approval":
        reviews[first] = reviews[second]
    elif fault == "model_lock":
        target["program_files"][1]["sha256"] = "e" * 64

    def verify():
        with ExitStack() as stack:
            reviewed = {s["build_id"]: gate._verify_codec_review(
                tmp_path, reviews[s["build_id"]], s, target, hashlib.sha256(raw).hexdigest(), stack)
                for s, raw in pins if fault != "unreviewed_pair" or s["build_id"] == first}
            return guard.check_contracts(sources, target, reviewed=reviewed)
    if fault:
        with pytest.raises(ValueError):
            verify()
    else:
        assert verify() == guard.digest(target["maintenance"])
        with pytest.raises(ValueError):
            guard.check_contracts(sources, target)


def test_local_target_reader_cannot_stand_in_for_shipped_forward_reader(pair):
    gate, guard, pins, _, target = pair
    old, raw = pins[0]
    sha = hashlib.sha256(raw).hexdigest()
    row = {"schema_version": 1, "status": gate.local.READER_STATUS, "target_version": target["version"],
           "source_version": old["version"], "source_build_id": old["build_id"], "source_manifest_sha256": sha,
           "source_updater_sha256": "1" * 64, "target_build_id": target["build_id"], "target_manifest_sha256": "6" * 64,
           "target_updater_sha256": "1" * 64}
    guard.check_reader(old, target, sha, "6" * 64, row)
    forward = {**row, "status": "metadata_compatible_only"}
    forward.pop("target_updater_sha256")
    with pytest.raises(ValueError):
        guard.check_reader(old, target, sha, "6" * 64, forward)
    with pytest.raises(ValueError):
        guard.check_reader(old, {**target, "version": "0.2.7"}, sha, "6" * 64, {**row, "target_version": "0.2.7"})


def test_following_edge_can_review_changed_code_but_not_reuse_the_local_exception(pair, tmp_path):
    gate, guard, _, _, previous = pair
    stage = importlib.import_module("stage-forward-codec-review")
    target = deepcopy(previous)
    build, revision = previous["build_id"], "source-export:next"
    target.update(version="0.2.7", build_id="d" * 64, source_revision=revision)
    target["activation"]["validated_from_build_ids"] = [build]
    before = previous["maintenance"]["persistent_owner_catalog"]
    after = target["maintenance"]["persistent_owner_catalog"]
    after["source_bindings"][0]["sha256"] = "a" * 64
    folder = tmp_path / ".validation/next" / build
    folder.mkdir(parents=True)
    raw = stage.canonical(previous)
    sha = hashlib.sha256(raw).hexdigest()
    (folder / "source-manifest.json").write_bytes(raw)
    binding = {"source_manifest_sha256": sha, "target_version": target["version"], "target_source_revision": revision}
    checks = {}
    for name in stage.required_checks(target["version"]):
        receipt = stage.canonical({**binding, "check": name, "status": "passed"})
        (folder / (name + ".json")).write_bytes(receipt)
        checks[name] = hashlib.sha256(receipt).hexdigest()
    approval = stage.canonical({**binding, "reviewer": "inert", "disposition": "reviewed_program_only_no_migration",
        "source_build_id": build, "changes": stage.catalog_delta(before, after)[0], "checks": checks})
    (folder / "approval.json").write_bytes(approval)
    ref = {"path": str(folder / "approval.json"), "sha256": hashlib.sha256(approval).hexdigest()}
    documents = stage.prepare(folder, build, target["version"], revision, after)
    assert json.loads(documents["review.json"])["kind"] == "yichen.program-only-codec-review.v1"
    target["program_files"].extend({"path": f"docs/maintenance/forward/{build}/{name}",
                                    "size_bytes": len(raw), "sha256": hashlib.sha256(raw).hexdigest()}
                                   for name, raw in documents.items())
    with ExitStack() as stack:
        result = gate._verify_codec_review(tmp_path, ref, previous, target, sha, stack)
        assert guard.check_contracts([previous], target, reviewed={build: result})
        after["owners"][0]["leaves"][-1]["preservation"] = "disposable"
        with pytest.raises(ValueError):
            guard.check_contracts([previous], target, reviewed={build: result})
        with pytest.raises(ValueError, match="existing data leaf changed"):
            gate._verify_codec_review(tmp_path, ref, previous, target, sha, stack)
