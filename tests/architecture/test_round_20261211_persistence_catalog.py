from __future__ import annotations

import json

import pytest

from tools.architecture import check_release_schema_matrix as checker


@pytest.fixture
def declarations():
    catalog = json.loads(checker.PERSISTENT_CATALOG_PATH.read_text(encoding="utf-8"))
    roots = {root["root_id"]: root for root in catalog["roots"]}
    leaves = {
        (owner["owner"], leaf["leaf_id"]): leaf
        for owner in catalog["owners"]
        for leaf in owner["leaves"]
    }
    return catalog, roots, leaves


def test_new_stores_keep_existing_physical_roots_and_preservation(declarations):
    catalog, roots, leaves = declarations
    checker.validate_catalog_coverage(checker.validate_persistent_catalog(catalog))
    for owner, name, root, backup, preservation, path in [
        (
            "beichen.settings", "note-format-preference", "BEICHEN", "whole_data", "authoritative",
            "runtime_state/beichen_hub/note-format-{hash}.json",
        ),
        (
            "yichen.conversation_framework", "note-format-preference", "WORKBENCH", "whole_data", "authoritative",
            "conversation_framework/note-format-{hash}.json",
        ),
        (
            "beichen.conversation_history", "original-attachment-recovery", "BEICHEN", "whole_data",
            "pending_responsibility", "runtime_state/beichen_hub/conversation_original_cache.sqlite3",
        ),
        (
            "yichen.visual_preferences", "conversation-workbench-branch-bookmarks", "WEBVIEW", "external_preserve",
            "authoritative", "localStorage/yichen.workbench-presentation.v1.{person}.branches.{workspace}",
        ),
        (
            "yichen.resource", "database-job-store", "WORKSPACE", "whole_data", "pending_responsibility",
            "database-index/index.sqlite3",
        ),
        (
            "yichen.resource", "database-collections", "WORKSPACE", "whole_data", "authoritative",
            "database-index/collections.sqlite3",
        ),
        (
            "yichen.resource", "database-settings", "WORKSPACE", "whole_data", "authoritative",
            "database-index/database-index-settings.json",
        ),
        (
            "beichen.resource_knowledge", "settings", "BEICHEN", "whole_data", "authoritative",
            "runtime_state/beichen_hub/resource_knowledge/{hash}/settings.json",
        ),
        (
            "beichen.resource_knowledge", "learned-sources", "BEICHEN", "whole_data", "authoritative",
            "runtime_state/beichen_hub/resource_knowledge/{hash}/learned.json",
        ),
        (
            "beichen.resource_knowledge", "unverified-writes", "BEICHEN", "whole_data", "pending_responsibility",
            "runtime_state/beichen_hub/resource_knowledge/{hash}/unverified-writes/knowledge_{id}.json",
        ),
    ]:
        record = leaves[owner, name]
        assert record["root_binding"]["root_id"] == root
        assert roots[root]["backup_scope"] == backup
        if name in {"original-attachment-recovery", "database-job-store", "database-collections"}:
            assert record["root_binding"]["paths"] == [path, f"{path}-journal"]
        else:
            assert record["root_binding"]["paths"] == [path]
        assert record["preservation"] == preservation
        assert record["format_descriptor"] == {"kind": "unversioned_codec"}
        assert record["probe_binding"]["runtime_status"] == "not_runtime_verified"


def test_portable_publication_is_the_readback_source_not_the_job_store(declarations):
    _, roots, leaves = declarations
    data = leaves["yichen.resource", "database-published-artifacts"]
    images = leaves["yichen.resource", "database-published-images"]
    transfer = leaves["yichen.resource", "database-readback-transfer"]
    durable = leaves["yichen.resource", "database-in-flight"]
    assert {leaf["root_binding"]["root_id"] for leaf in (data, images)} == {"USER_ORIGINALS"}
    assert roots["USER_ORIGINALS"]["backup_scope"] == "external_preserve"
    assert data["parent"] == "portable-ycr"
    assert images["parent"] == "database-published-artifacts"
    assert transfer["root_binding"]["paths"] == ["database-index/readback/{hash}.json"]
    assert transfer["dependencies"] == ["leaf:yichen.resource/database-published-artifacts"]
    assert transfer["preservation"] == "derived_with_authority"
    assert set(durable["root_binding"]["paths"]) >= {
        "database-index/handoff/database_slice_{id}.json",
        "database-index/work/{hash}/{binding}/{hash}/material",
        "database-index/work/{hash}/{binding}/{hash}/slices/{id}",
    }
    assert durable["preservation"] == "pending_responsibility"


@pytest.mark.parametrize(
    "change",
    [
        "bookmark-to-data",
        "drop-handoff",
        "infer-rebuild",
        "missing-authority",
        "project-reader-as-writer",
        "drop-cold-history-retention",
    ],
)
def test_catalog_refuses_scope_loss_or_paper_reconstruction(declarations, change):
    catalog, _, leaves = declarations
    if change == "bookmark-to-data":
        leaves["yichen.visual_preferences", "conversation-workbench-branch-bookmarks"]["root_binding"]["root_id"] = "DATA"
    elif change == "drop-handoff":
        leaves["yichen.resource", "database-in-flight"]["root_binding"]["paths"].remove(
            "database-index/handoff/database_slice_{id}.json"
        )
    elif change == "infer-rebuild":
        leaves["yichen.resource", "database-job-store"]["preservation"] = "derived_with_authority"
    elif change == "missing-authority":
        leaves["yichen.resource", "database-readback-transfer"]["dependencies"] = []
    elif change == "project-reader-as-writer":
        package = leaves["beichen.sequence", "immutable-packages"]
        package["writer_bindings"].append("s0675")
    else:
        history = leaves["yichen.llm_workbench", "business-history-tool-images"]
        history["root_binding"]["construction_sources"].remove("s0676")
    with pytest.raises(ValueError, match="audited owner/leaf/root/codec footprint"):
        checker.validate_catalog_coverage(checker.validate_persistent_catalog(catalog))


@pytest.mark.parametrize(
    ("owner", "leaf", "unreviewed"),
    [
        ("yichen.conversation_framework", "directory-and-permissions", 3),
        ("yichen.conversation_framework", "history-and-queue", 3),
        ("yichen.llm_workbench", "business-history", 2),
        ("yichen.llm_workbench", "business-history-tool-images", 1),
    ],
)
def test_distinct_formats_do_not_claim_unreviewed_reader_versions(declarations, owner, leaf, unreviewed):
    catalog, _, leaves = declarations
    descriptor = leaves[owner, leaf]["format_descriptor"]
    descriptor["read_versions"] = sorted({*descriptor["read_versions"], unreviewed})
    with pytest.raises(ValueError, match=f"{leaf} must retain its exact versioned owner contract"):
        checker.validate_catalog_coverage(checker.validate_persistent_catalog(catalog))


def test_history_event_contract_binds_actual_typed_tuple(declarations, tmp_path):
    catalog, _, leaves = declarations
    history = leaves["yichen.conversation_framework", "history-and-queue"]["format_descriptor"]
    [binding] = [source for source in catalog["source_bindings"] if source["source_id"] in history["source_bindings"]]
    actual = checker.source_snapshot(checker.ROOT / binding["path"], binding["selector"])
    assert actual["value"] == history["read_versions"] == history["write_versions"] == [1, 2]
    assert actual["sha256"] == binding["sha256"]

    fixture = tmp_path / "bad-version.py"
    fixture.write_text("HISTORY_EVENT_VERSIONS = (True, 2)\n", encoding="ascii")
    with pytest.raises(ValueError, match="typed string or positive u32"):
        checker.source_snapshot(fixture, binding["selector"])
