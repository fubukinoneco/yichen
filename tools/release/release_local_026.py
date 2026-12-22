"""Exact local Setup exception. No online or arbitrary catalog extension admission."""
from __future__ import annotations

import hashlib
import json

from release_provenance import canonical, need
from release_source_inputs import HEX, ROOT, _decode_json, plain

VERSION = "0.2.6"
POLICY_FILE = "architecture/windows_local_setup_0_2_6.json"
DISPOSITION = "reviewed_local_setup_preserve_data_then_owner_notebook_v3"
KIND = "yichen.local-setup-no-install-migration.v1"
EXTRA_CHECKS = {"notebook_receipt_migration", "protected_rolling_recovery"}
READER_KIND = "windows_local_setup_target_reader"
READER_STATUS = "local_setup_target_reader_only"
ERROR = "release.026_exact_local_contract_review_required"


def policy():
    pin = _decode_json(plain(ROOT / POLICY_FILE).read_bytes())
    need(isinstance(pin, dict) and set(pin) == {"schema_version", "target_version", "predecessors",
         "source_support_sha256", "target_support_sha256"}
         and type(pin["schema_version"]) is int and pin["schema_version"] == 1
         and pin["target_version"] == VERSION and isinstance(pin["predecessors"], list)
         and [s["version"] for s in pin["predecessors"]] == ["0.2.4", "0.2.5"]
         and all(set(s) == {"version", "build_id", "manifest_sha256"}
                 and all(isinstance(s[k], str) and HEX.fullmatch(s[k])
                         for k in ("build_id", "manifest_sha256")) for s in pin["predecessors"])
         and all(len({s[k] for s in pin["predecessors"]}) == 2 for k in ("build_id", "manifest_sha256"))
         and all(isinstance(pin[k], str) and HEX.fullmatch(pin[k])
                 for k in ("source_support_sha256", "target_support_sha256"))
         and pin["source_support_sha256"] != pin["target_support_sha256"], ERROR)
    return pin


def typed_digest(support):
    # The Rust type omits a None selector value, even on older manifests
    # that supplied an explicit null. No other member is projected away.
    catalog = support["persistent_owner_catalog"]
    bindings = [{k: v for k, v in row.items() if k != "value" or v is not None}
                for row in catalog["source_bindings"]]
    typed = {**support, "persistent_owner_catalog": {**catalog, "source_bindings": bindings}}
    raw = json.dumps(typed, ensure_ascii=False, sort_keys=True, separators=(",", ":"), allow_nan=False)
    return hashlib.sha256(raw.encode("utf-8")).hexdigest()


def expected_support(old, catalog):
    sidecars = old["sidecar_schema_matrix"]
    rows = sidecars["families"]
    previous = {"owner": "yichen.notebook", "engine": "sqlite", "schema_name": "notebook", "target_version": 2}
    need([row for row in rows if row["owner"] == previous["owner"]] == [previous], ERROR)
    families = [{**row, "target_version": 3} if row == previous else row for row in rows]
    return {**old, "persistent_owner_catalog": catalog, "sidecar_schema_matrix": {**sidecars, "families": families}}


def validate(source, source_sha, new):
    pin = policy()
    identity = {"version": source["version"], "build_id": source["build_id"], "manifest_sha256": source_sha}
    old = source["maintenance"]
    need(identity in pin["predecessors"] and typed_digest(old) == pin["source_support_sha256"]
         and typed_digest(new) == pin["target_support_sha256"]
         and canonical(expected_support(old, new["persistent_owner_catalog"])) == canonical(new),
         ERROR)
    return {field: pin[field] for field in ("source_support_sha256", "target_support_sha256")}
