from __future__ import annotations

import json

import pytest

from tools.architecture import check_release_schema_matrix as checker


def catalog() -> tuple[dict, dict]:
    value = json.loads(checker.PERSISTENT_CATALOG_PATH.read_text(encoding="utf-8"))
    owner = next(owner for owner in value["owners"] if owner["owner"] == "yichen.visual_preferences")
    return value, {leaf["leaf_id"]: leaf for leaf in owner["leaves"]}


def test_visual_preferences_catalog_binds_actual_storage_without_fictitious_palette_version() -> None:
    value, leaves = catalog()
    checker.validate_catalog_coverage(checker.validate_persistent_catalog(value))
    assert leaves["visual-global"]["root_binding"]["paths"] == [
        "localStorage/yichen.visual-preferences.v1.{person}",
    ]
    assert leaves["visual-global"]["format_descriptor"]["read_versions"] == [5, 6]
    assert leaves["visual-global"]["format_descriptor"]["write_versions"] == [6]
    assert leaves["visual-instance"]["root_binding"]["paths"] == [
        "localStorage/yichen.browser-instance-visual.v2.{person}.{owner}",
        "localStorage/yichen.instance-visual.v1.{person}.{owner}",
    ]
    assert leaves["named-palettes"]["root_binding"]["paths"] == [
        "localStorage/yichen.visual-palette-presets.v1.{person}",
    ]
    assert leaves["named-palettes"]["format_descriptor"] == {"kind": "unversioned_codec"}


@pytest.mark.parametrize(("leaf", "version"), [("visual-global", 5), ("visual-instance", 6)])
def test_visual_preferences_catalog_rejects_wrong_writer_versions(leaf, version) -> None:
    value, leaves = catalog()
    descriptor = leaves[leaf]["format_descriptor"]
    descriptor["read_versions"] = sorted({*descriptor["read_versions"], version})
    descriptor["write_versions"] = [version]
    with pytest.raises(ValueError, match="appearance"):
        checker.validate_catalog_coverage(checker.validate_persistent_catalog(value))
