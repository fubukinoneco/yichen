from copy import deepcopy
import json

import pytest

from tools.architecture import check_release_schema_matrix as checker
from tools.release import generate_local_024_upgrade_review as review
from tools.release.a13_upgrade_preflight import Hold, affected_keys


@pytest.fixture
def declarations():
    catalog = json.loads(checker.PERSISTENT_CATALOG_PATH.read_text(encoding="utf-8"))
    owner = next(row for row in catalog["owners"] if row["owner"] == "yichen.interconnect")
    pending = next(row for row in owner["leaves"] if row["leaf_id"] == "pending-intents")
    binding = next(row for row in catalog["source_bindings"] if row["source_id"] == "s0044")
    return catalog, pending, binding


def test_local_and_remote_slots_share_identity_backup_not_binding(declarations):
    catalog, pending, _ = declarations
    checker.validate_catalog_coverage(checker.validate_persistent_catalog(catalog))
    assert pending["root_binding"] == {
        "root_id": "IDENTITY",
        "paths": [
            "personal-conversation-intents/{binding}/pending-a.json",
            "personal-conversation-intents/{binding}/pending-b.json",
            "personal-conversation-remote-intents/{binding}/pending-a.json",
            "personal-conversation-remote-intents/{binding}/pending-b.json",
        ],
        "construction_sources": ["s0044"],
    }
    assert next(root for root in catalog["roots"] if root["root_id"] == "IDENTITY")["backup_scope"] == "whole_data"
    assert pending["scope_binding"] == "person"
    assert pending["preservation"] == "pending_responsibility"
    assert pending["admission_status"] == "same_contract_only"
    assert pending["probe_binding"]["runtime_status"] == "not_runtime_verified"


@pytest.mark.parametrize(("field", "versions"), [
    ("group", [1, 2, 3, 4]), ("group", [2]), ("intent", [2, 3, 4]), ("intent", [1, 2, 3, 4, 5]),
])
def test_pending_intent_catalog_rejects_overclaimed_or_missing_wire_versions(declarations, field, versions):
    catalog, pending, _ = declarations
    descriptor = next(row["descriptor"] for row in pending["format_descriptor"]["fields"] if row["name"] == field)
    descriptor["read_versions"] = descriptor["write_versions"] = versions
    with pytest.raises(ValueError, match="exact A/B envelope versions"):
        checker.validate_catalog_coverage(checker.validate_persistent_catalog(catalog))


@pytest.mark.parametrize("change", ["drop-local", "drop-remote", "rebind-workspace"])
def test_pending_intent_catalog_rejects_lost_slots_and_scope_rebinding(declarations, change):
    catalog, pending, _ = declarations
    if change == "drop-local":
        pending["root_binding"]["paths"].pop(0)
    elif change == "drop-remote":
        pending["root_binding"]["paths"].pop()
    else:
        pending["scope_binding"] = "workspace"
    with pytest.raises(ValueError, match="owner/leaf/root/codec footprint"):
        checker.validate_catalog_coverage(checker.validate_persistent_catalog(catalog))


def test_s0044_binds_actual_slot_construction_and_future_version_fence(declarations, tmp_path):
    _, _, binding = declarations
    path = checker.ROOT / binding["path"]
    expected = {"sha256": binding["sha256"]}
    assert checker.source_snapshot(path, binding["selector"]) == expected

    original = path.read_text(encoding="utf-8")
    fixture = tmp_path / path.name
    for before, after in (
        ('store.namespace = "personal-conversation-remote-intents";', 'store.namespace = "unrelated-intents";'),
        ("self.schema_version.max(required)", "required"),
        ("if matches!(a, Slot::Future) || matches!(b, Slot::Future)", "if false"),
    ):
        assert before in original
        fixture.write_text(original.replace(before, after, 1), encoding="utf-8")
        assert checker.source_snapshot(fixture, binding["selector"]) != expected


@pytest.mark.skipif(not review.SOURCE_MANIFEST.is_file(), reason="W23T03 sealed program controls not retained here")
def test_pending_intent_amendment_keeps_exact_w23t03_old_slot_paths(declarations):
    _, amended, source = declarations
    old, _ = review.load_source(review.SOURCE_MANIFEST)
    prior = old[review.CATALOG]
    projection = deepcopy(prior)
    owner = next(row for row in projection["owners"] if row["owner"] == "yichen.interconnect")
    pending_slot = next(i for i, row in enumerate(owner["leaves"]) if row["leaf_id"] == "pending-intents")
    previous = owner["leaves"][pending_slot]
    source_slot = next(i for i, row in enumerate(projection["source_bindings"]) if row["source_id"] == "s0044")
    owner["leaves"][pending_slot] = deepcopy(amended)
    projection["source_bindings"][source_slot] = source
    assert {"source:s0044", "leaf:yichen.interconnect/pending-intents"} <= set(affected_keys(prior, projection))
    for path in previous["root_binding"]["paths"]:
        patched_paths = owner["leaves"][pending_slot]["root_binding"]["paths"]
        patched_paths.remove(path)
        with pytest.raises(Hold, match="existing data path was removed or moved"):
            affected_keys(prior, projection)
        patched_paths.append(path)
        patched_paths.sort()
