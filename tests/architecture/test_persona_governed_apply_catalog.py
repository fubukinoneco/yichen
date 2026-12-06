from __future__ import annotations

import json

from tools.architecture import check_release_schema_matrix as checker


def test_persona_apply_proofs_have_an_independent_preserved_owner() -> None:
    catalog = json.loads(checker.PERSISTENT_CATALOG_PATH.read_text(encoding="utf-8"))
    checker.validate_persistent_catalog(catalog, reference=catalog)
    checker.validate_catalog_coverage(catalog)
    owner = next(item for item in catalog["owners"] if item["owner"] == "beichen.settings")
    leaf = next(item for item in owner["leaves"] if item["leaf_id"] == "persona-governed-apply")
    assert leaf["root_binding"]["root_id"] == "BEICHEN"
    assert leaf["root_binding"]["paths"] == [
        "runtime_state/beichen_hub/beichen_persona.governed-apply/pending.v1.json",
        "runtime_state/beichen_hub/beichen_persona.governed-apply/{file}",
    ]
    assert leaf["scope_binding"] == "identity_sidecar"
    assert leaf["parent"] == "persona"
    assert leaf["preservation"] == "pending_responsibility"
    assert leaf["admission_status"] == "same_contract_only"
    assert leaf["format_descriptor"]["read_versions"] == [1]
    assert leaf["format_descriptor"]["write_versions"] == [1]
    sources = {source["source_id"]: source for source in catalog["source_bindings"]}
    for identifier in leaf["codec_bindings"]:
        source = sources[identifier]
        actual = checker.source_snapshot(checker.ROOT / source["path"], source["selector"])
        assert actual["sha256"] == source["sha256"]
