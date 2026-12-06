from hashlib import sha256
import json
import sys
from unittest.mock import patch

import pytest

from tools.release import generate_local_022_upgrade_review as gen


def owner_bundle():
    groups = {}
    for name in gen.GROUPS:
        record = {"id": name, "items": [f"leaf:test/{name}"], "decision": "compatible",
                  "rationale": "unchanged fixture reader", "evidence": ["fixture"]}
        groups[name] = {"records": [record], "review_sha256": "b" * 64}
    return {"groups": groups, "witnesses": [], "basis": {"overlay_sha256": "c" * 64}, "provenance": {},
            "coverage": {"partial_prior_witness": 0, "engineering_review_without_indexed_runtime_witness": 4,
                         "total": 4, "review_records": 4, "forward_upgrade_defects_confirmed": []}}


def test_exact_owner_keys_not_a_magic_count():
    bundle = owner_bundle()
    keys = sorted(f"leaf:test/{name}" for name in gen.GROUPS)
    delta = keys[:1]
    name = delta[0].split("/")[-1]
    with pytest.raises(ValueError, match="fresh reviews"):
        gen.bindings(bundle, keys, delta)
    record = bundle["groups"][name]["records"][0]
    for invalid in ({}, {delta[0]: "  "}, {keys[-1]: "wrong owner"}):
        record["item_review_from_v17"] = invalid
        with pytest.raises(ValueError, match="individual W22T06 review"):
            gen.bindings(bundle, keys, delta)
    record["item_review_from_v17"] = {delta[0]: "fixture field read with the original typed decoder"}
    result = gen.bindings(bundle, keys, delta)
    assert [entry["item"] for entry in result] == keys
    bundle["basis"]["overlay_sha256"] = "d" * 64
    assert all(a != b for a, b in zip(result, gen.bindings(bundle, keys, delta), strict=True))
    with pytest.raises(ValueError, match="affected_items"):
        gen.bindings(bundle, [*keys[:-1], "source:s9999"], delta)
    bundle["coverage"]["partial_prior_witness"] = 1
    with pytest.raises(ValueError, match="witness coverage"):
        gen.bindings(bundle, keys, delta)


def test_old_stage_or_publication_cannot_supply_the_decision():
    bundle = {"schema_version": 1, "kind": "local_setup_forward_engineering_review_for_internal_W22T06_only",
              "decision": "compatible_for_one_internal_A13_Setup_preservation_test",
              "upgrade_observed": False, "publication_authorized": False, "groups": {}}
    assert gen.resolve_groups(bundle) == bundle
    for field, wrong in [("kind", "local_setup_forward_engineering_review_for_internal_W22T04_only"),
                         ("kind", "local_setup_forward_engineering_review_for_internal_W22T05_only"),
                         ("publication_authorized", True), ("upgrade_observed", True)]:
        with pytest.raises(ValueError, match="internal prebuild"):
            gen.resolve_groups({**bundle, field: wrong})


def test_exact_delta_preserves_parent_and_non_delta_rows(monkeypatch):
    monkeypatch.setattr(gen, "DELTA_PATHS", {"changed", "added"})
    previous = {"parent_receipt_sha256": "p", "publication_authorized": False, "changes": [
        {"path": "unchanged", "before_sha256": "a", "after": {"sha256": "b"}},
        {"path": "changed", "before_sha256": "c", "after": {"sha256": "d"}},
    ]}
    same, old = previous["changes"]
    edited = {**old, "after": {"sha256": "e"}}
    added = {"path": "added", "before_sha256": None, "after": {"sha256": "f"}}
    current = {**previous, "changes": [same, edited, added]}
    assert gen.verify_overlay_continuity(previous, current) == {
        row["path"]: row for row in current["changes"]
    }
    for bad in ({**current, "publication_authorized": True},
                {**current, "changes": [edited, added]},
                {**current, "changes": [same, {**edited, "before_sha256": None}, added]},
                {**current, "changes": [same, {**edited, "after": None}, added]}):
        with pytest.raises(ValueError, match="v19"):
            gen.verify_overlay_continuity(previous, bad)


def test_catalog_projection_recomputes_only_selectors_in_reviewed_sources(tmp_path, monkeypatch):
    old = {"source_id": "s1", "path": "owner.py", "selector": "python:class:Owner", "sha256": "a" * 64}
    other = {**old, "source_id": "s2", "path": "retained.py"}
    before = {"owners": ["unchanged declaration"], "source_bindings": [old, other]}
    (tmp_path / "owner.py").write_text("class Owner: pass\n", encoding="utf-8")
    monkeypatch.setattr(gen, "DELTA_PATHS", {"owner.py"})
    projected = gen.project_catalog(before, tmp_path)
    assert projected == {**before, "source_bindings": [
        {**old, **gen.source_snapshot(tmp_path / "owner.py", old["selector"])}, other]}
    assert projected != before


def test_write_replaces_only_previous_checkout_not_parent_or_unknown(tmp_path, monkeypatch):
    path = tmp_path / gen.gate.REVIEW
    path.parent.mkdir()
    old, raw = b"old reviewed checkout", gen.encoded({"evidence": []})
    plan = {"changes": [{"before_sha256": sha256(b"empty parent review").hexdigest()}]}
    monkeypatch.setattr(gen, "ROOT", tmp_path)
    monkeypatch.setattr(gen, "PLAN", tmp_path / "plan.json")
    monkeypatch.setattr(gen, "PREVIOUS_WORKSPACE_REVIEW", sha256(old).hexdigest())
    monkeypatch.setattr(gen, "generate", lambda tree, manifest: (raw, plan))
    for initial in [b"empty parent review", b"unreviewed edit"]:
        path.write_bytes(initial)
        with patch.object(sys, "argv", ["review", "--write"]), pytest.raises(SystemExit):
            gen.main()
        assert path.read_bytes() == initial
    path.write_bytes(old)
    with patch.object(sys, "argv", ["review", "--write"]):
        gen.main()
    assert path.read_bytes() == raw
    with patch.object(sys, "argv", ["review", "--check"]):
        gen.main()
    assert not gen.PLAN.exists()
    with patch.object(sys, "argv", ["review", "--plan"]):
        gen.main()
        assert json.loads(gen.PLAN.read_bytes()) == plan
        gen.PLAN.write_bytes(b"unrelated plan")
        with pytest.raises(SystemExit):
            gen.main()
        assert gen.PLAN.read_bytes() == b"unrelated plan"
