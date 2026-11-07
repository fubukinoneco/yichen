"""Finite reviewed declaration delta; never open user Data or protected secrets."""
from __future__ import annotations

import ast
import copy
import gzip
import hashlib
import importlib.util
import json
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("managed_catalog_checker", ROOT / "tools/architecture/check_release_schema_matrix.py")
CHECKER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CHECKER)
OLD_SOURCES = {
    "s0189": "196cdc24e9a06141a17084f1210c82a3ae92a5ea2ad8749eacf4a4dbd82e23ee",
    "s0247": "1952d4113662a2e41288cf7c91eb318b510cebb2a3dca205058562787fdee225",
}


def catalog():
    return json.loads(CHECKER.PERSISTENT_CATALOG_PATH.read_text(encoding="utf-8"))


def original_catalog():
    path = ROOT / "apps/yichen-maintenance/tests/fixtures/t13-20261105/yichen-release-manifest.json.gz"
    with gzip.open(path, "rb") as stream:
        raw = stream.read(32 * 1024 * 1024 + 1)
    assert len(raw) <= 32 * 1024 * 1024
    assert hashlib.sha256(raw).hexdigest() == "edcd04ed0b5cbcc07834a9f10eff88037301d23bcdd7ca79132c139218936f0e"
    return json.loads(raw)["maintenance"]["persistent_owner_catalog"]


def projection(value):
    value = copy.deepcopy(value)
    value["roots"] = [item for item in value["roots"] if item["root_id"] != "MANAGED_INSTALLATION"]
    value["owners"] = [item for item in value["owners"] if item["owner"] != "yichen.maintenance"]
    value["source_bindings"] = [item for item in value["source_bindings"] if item["source_id"] <= "s0308"]
    for source in value["source_bindings"]:
        if source["source_id"] in OLD_SOURCES:
            source["sha256"] = OLD_SOURCES[source["source_id"]]
    return value


def test_only_two_memory_sources_and_exact_additive_maintenance_declarations_change():
    current = catalog()
    CHECKER.validate_persistent_catalog(current)
    CHECKER.validate_catalog_coverage(current)
    assert projection(current) == original_catalog()
    assert len(current["source_bindings"]) == 317
    managed = next(owner for owner in current["owners"] if owner["owner"] == "yichen.maintenance")
    assert len(managed["leaves"]) == 13
    roots = {root["root_id"]: root for root in current["roots"]}
    assert roots["MANAGED_INSTALLATION"] == {
        "root_id": "MANAGED_INSTALLATION", "backup_scope": "external_preserve",
        "path_template": "canonical-installation-parent/yc-{hash}", "construction_sources": ["s0309", "s0315"],
    }
    leaves = {leaf["leaf_id"]: leaf for leaf in managed["leaves"]}
    assert leaves["github-token"]["root_binding"]["root_id"] == "OS_PROTECTED"
    assert "never included in Data" in leaves["github-token"]["probe_binding"]["gap"]
    for name in ("dependency-state", "environment-receipts", "python-index", "auth-refresh", "download-partials", "update-prepared", "update-staging"):
        assert leaves[name]["preservation"] == "pending_responsibility"
    assert leaves["check-cache"]["preservation"] == leaves["download-cache"]["preservation"] == "derived_with_authority"
    assert all(leaf["probe_binding"]["runtime_status"] == "not_runtime_verified" for leaf in managed["leaves"])


@pytest.mark.parametrize("mutation", ["root_alias", "backup", "token_backup", "missing_leaf", "path", "pending", "source", "version"])
def test_maintenance_declaration_cannot_be_relabelled_or_reduced(mutation):
    current = catalog()
    root = next(root for root in current["roots"] if root["root_id"] == "MANAGED_INSTALLATION")
    owner = next(owner for owner in current["owners"] if owner["owner"] == "yichen.maintenance")
    leaf = next(leaf for leaf in owner["leaves"] if leaf["leaf_id"] == "dependency-state")
    if mutation == "root_alias":
        leaf["root_binding"]["root_id"] = "INSTALLATION"
    elif mutation == "backup":
        root["backup_scope"] = "whole_data"
    elif mutation == "token_backup":
        next(item for item in owner["leaves"] if item["leaf_id"] == "github-token")["root_binding"]["root_id"] = "DATA"
    elif mutation == "missing_leaf":
        owner["leaves"].pop()
    elif mutation == "path":
        leaf["root_binding"]["paths"] = ["../another-installation/state.json"]
    elif mutation == "pending":
        leaf["preservation"] = "derived_with_authority"
    elif mutation == "source":
        next(source for source in current["source_bindings"] if source["source_id"] == "s0315")["selector"] = "rust:fn:another_digest"
    else:
        leaf["format_descriptor"]["fields"][0]["descriptor"]["write_versions"] = [2]
    with pytest.raises(ValueError):
        CHECKER.validate_persistent_catalog(current)
        CHECKER.validate_catalog_coverage(current)


@pytest.mark.parametrize("source_id", sorted(OLD_SOURCES))
def test_reverse_only_startup_memory_wiring_recovers_the_exact_previous_source(source_id, tmp_path):
    source = next(item for item in catalog()["source_bindings"] if item["source_id"] == source_id)
    path = ROOT / source["path"]
    assert CHECKER.source_snapshot(path, source["selector"])["sha256"] == source["sha256"]
    tree = ast.parse(path.read_text(encoding="utf-8"))
    if source_id == "s0189":
        node = next(node for node in tree.body if isinstance(node, ast.ClassDef) and node.name == "SovitsPaths")
        removed = [item for item in node.body if isinstance(item, ast.AnnAssign) and isinstance(item.target, ast.Name)
                   and item.target.id == "runtime_binding"]
        assert len(removed) == 1
        node.body.remove(removed[0])
    else:
        owner = next(node for node in tree.body if isinstance(node, ast.ClassDef) and node.name == "BeichenApplication")
        node = next(node for node in owner.body if isinstance(node, ast.FunctionDef) and node.name == "__init__")
        index = next(index for index, arg in enumerate(node.args.kwonlyargs) if arg.arg == "sovits_dependency_snapshot")
        del node.args.kwonlyargs[index]
        del node.args.kw_defaults[index]
        node.body = [item for item in node.body if not (isinstance(item, ast.ImportFrom)
            and item.module == "core.llm_core.local_deploy.sovits_runtime")
            and not (isinstance(item, ast.Assign) and any(isinstance(target, ast.Name)
                and target.id == "sovits_resource_root" for target in item.targets))]
        assignment = next(item for item in node.body if isinstance(item, ast.Assign)
            and any(isinstance(target, ast.Attribute) and target.attr == "sovits_paths" for target in item.targets))
        assert isinstance(assignment.value, ast.Call) and len(assignment.value.args) == 3
        assignment.value.args = [assignment.value.args[0], ast.parse(
            "Path(resource_root or Path(__file__).resolve().parents[2])", mode="eval").body]
    scratch = tmp_path / path.name
    scratch.write_text(ast.unparse(tree), encoding="utf-8")
    assert CHECKER.source_snapshot(scratch, source["selector"])["sha256"] == OLD_SOURCES[source_id]
