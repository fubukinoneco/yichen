from __future__ import annotations

import copy
import json

import pytest

from tools.architecture import check_release_schema_matrix as checker


def catalog() -> dict:
    return json.loads(checker.PERSISTENT_CATALOG_PATH.read_text(encoding="utf-8"))


def test_browser_module_storage_is_separate_from_shared_kernel_and_layout_contract() -> None:
    value = catalog()
    checker.validate_persistent_catalog(value)
    checker.validate_catalog_coverage(value)
    browser = next(owner for owner in value["owners"] if owner["owner"] == "yichen.browser_service")
    for leaf in browser["leaves"]:
        assert leaf["root_binding"]["root_id"] == "IDENTITY"
        if leaf["leaf_id"] == "retired-legacy":
            assert leaf["root_binding"]["paths"] == [
                ".browser-profile-retired-v1/{file}", ".browser-service-retired-v1/{file}",
                "browser-profile/{file}", "browser-service/{file}",
            ]
        else:
            assert all(path.startswith("browser-module-v2/") for path in leaf["root_binding"]["paths"])
        assert leaf["probe_binding"]["runtime_status"] == "not_runtime_verified"
    layout = next(owner for owner in value["owners"] if owner["owner"] == "yichen.desktop")
    leaves = {leaf["leaf_id"]: leaf for leaf in layout["leaves"]}
    assert leaves["layout"]["format_descriptor"]["write_versions"] == [2]
    assert leaves["browser-cutover"]["root_binding"]["paths"] == ["layouts/{id}.layout.browser-v2.json"]
    assert leaves["browser-cutover"]["parent"] == "layout"


@pytest.mark.parametrize("leaf_id", ["artifacts", "operations", "recipes", "settings"])
def test_browser_service_cannot_silently_restore_old_root_or_drop_owner_construction(leaf_id: str) -> None:
    original = catalog()
    for mutation in ("old-root", "drop-owner"):
        changed = copy.deepcopy(original)
        owner = next(owner for owner in changed["owners"] if owner["owner"] == "yichen.browser_service")
        leaf = next(leaf for leaf in owner["leaves"] if leaf["leaf_id"] == leaf_id)
        if mutation == "old-root":
            leaf["root_binding"]["paths"] = [path.removeprefix("browser-module-v2/") for path in leaf["root_binding"]["paths"]]
        else:
            leaf["root_binding"]["construction_sources"].remove("s0363")
        with pytest.raises(ValueError):
            checker.validate_catalog_coverage(changed)


def test_forward_switch_rejects_changed_pending_migration_body(monkeypatch) -> None:
    snapshot = checker.source_snapshot

    def changed(path, selector):
        if selector == "rust:definition:RECYCLE_EXCLUSION_LOOKUP_SQL":
            return {"sha256": "0" * 64}
        return snapshot(path, selector)

    monkeypatch.setattr(checker, "source_snapshot", changed)
    assert checker.browser_switch_localfiles_migration_failures() == [
        "reviewed browser cutover local-files migration changed: entity_effects.rs rust:definition:RECYCLE_EXCLUSION_LOOKUP_SQL",
    ]
