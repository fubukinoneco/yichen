import json

import pytest

from tools.release import generate_local_022_upgrade_review as review


def test_exact_projection_and_evidence_are_deterministic():
    if not all(p.is_file() for p in (review.SOURCE, review.PREVIOUS_TARGET, review.OVERLAY)):
        pytest.skip("requires retained comparison manifests and the local v16 projection")
    raw, plan = review.generate()
    assert raw == (review.ROOT / review.gate.REVIEW).read_bytes()
    assert plan["changes"][:-1] == json.loads(review.OVERLAY.read_bytes())["changes"]
    value = json.loads(raw)
    keys = [entry["item"] for entry in value["evidence"]]
    source = review.document(review.SOURCE, review.gate.SOURCE_MANIFEST)
    candidate = {**source["maintenance"], "persistent_owner_catalog": json.loads(
        (review.ROOT / review.gate.CATALOG).read_bytes())}
    before, after, digest = review.gate.check_support(source, {"maintenance": candidate})
    assert keys == review.gate.affected_keys(before, after)
    assert value["target_support_sha256"] == digest
    # The existing independent diagnostic accepts the shape, not authority.
    with pytest.raises(review.gate.Hold) as result:
        review.gate.check_review(value, value["target_support_sha256"], keys)
    assert result.value.reason == "review_untrusted"


@pytest.mark.parametrize("failure", ["held_key", "duplicate_owner", "missing_receipt"])
def test_evidence_cannot_be_replaced_by_complete_key_names(failure, tmp_path, monkeypatch):
    monkeypatch.setattr(review, "ROOT", tmp_path)
    (tmp_path / "receipt").write_bytes(b"bounded result")
    keys = [f"source:s{i:04}" for i in range(8)]
    def record(items):
        return {"items": items, "decision": "compatible", "rationale": "fixture", "evidence": ["fixture"]}
    groups = {name: {"records": [record(keys[i::4])]} for i, name in enumerate(sorted(review.GROUPS))}
    row = next(iter(groups.values()))["records"][0]
    ref = {"path": "receipt", "sha256": review.sha256(b"bounded result").hexdigest()}
    bundle = {"basis": {}, "provenance": {}, "groups": groups,
              "witnesses": [{"scope": "fixture", "items": keys[:2], "references": [ref]}],
              "coverage": {"total": 8, "partial_prior_witness": 2, "engineering_review_without_indexed_runtime_witness": 6,
                           "review_records": 4, "forward_upgrade_defects_confirmed": []}}
    assert len(review.bindings(bundle, keys, [])) == len(keys)
    if failure == "held_key":
        row["decision"] = "hold"
    elif failure == "duplicate_owner":
        row["items"].append(keys[1])
    else:
        ref["sha256"] = "0" * 64
    with pytest.raises(ValueError):
        review.bindings(bundle, keys, [])
