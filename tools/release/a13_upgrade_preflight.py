"""Explain why a Windows A13 -> 0.2.2 Setup upgrade is on hold, without running it."""
from __future__ import annotations

import argparse
from collections import Counter
import hashlib
from pathlib import Path
import stat
import sys

ROOT = Path(__file__).resolve().parents[2]
if __name__ == "__main__":
    sys.dont_write_bytecode = True
sys.path.insert(0, str(ROOT))
from tools.architecture.check_release_schema_matrix import validate_persistent_catalog
from tools.release.formal_upgrade_policy import _digest
from tools.release.release_provenance import rows as snapshot_rows
from tools.release.release_source_inputs import HEX, _decode_json, plain

# The exact archived source pins in manifest/local_021_to_022.rs, not review input.
SOURCE_BUILD = "5e30d2b0ab78812a504b495162b61c3bdf6947aafe8f45ac426e64bc2fd6bf04"
SOURCE_MANIFEST = "f6e6faf5d84f0a8d34173ce43bb11d0cd15aa789a892905a7512b2c2fb41f8ca"
SOURCE_SUPPORT = "6d27602cc763e019fa0f8aa946240898630f97c30a39e55d3592bdda28916368"
TARGET_VERSION = "0.2.2"
SNAPSHOT = "release-source-inputs.json"
CATALOG = "architecture/persistent_owner_catalog.json"
REVIEW = "architecture/reviewed_local_upgrade_0_2_2.json"
MODEL_CATALOG = "runtime/maintenance/builtin-model-assets.json"


class Hold(ValueError):
    def __init__(self, reason, key, message):
        super().__init__(message)
        self.reason = reason
        self.key = key


def require(condition, reason, key, message):
    if not condition:
        raise Hold(reason, key, message)


def is_sha(value):
    return isinstance(value, str) and HEX.fullmatch(value) is not None


def read_control(path, key):
    try:
        path = plain(path.absolute())
        before = path.stat()
        limit = 32 * 1024 * 1024  # Maintenance manifest ceiling.
        if not stat.S_ISREG(before.st_mode) or before.st_nlink != 1 or not 0 < before.st_size <= limit:
            raise ValueError("not an ordinary bounded file")
        with path.open("rb") as stream:
            raw = stream.read(limit + 1)
        after = path.stat()
        identity = lambda info: (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns)
        if len(raw) != before.st_size or identity(before) != identity(after) or raw.startswith(b"\xef\xbb\xbf"):
            raise ValueError("file changed or is not BOM-free")
        document = _decode_json(raw)
        if not isinstance(document, dict):
            raise ValueError("not a JSON object")
        return document, hashlib.sha256(raw).hexdigest(), len(raw)
    except (OSError, ValueError, RecursionError) as error:
        raise Hold("input_invalid", key, "Expected a readable, unchanged UTF-8 JSON object in a plain file.") from error


def fields_match(document, expected, reason, key, message):
    require(isinstance(document, dict), reason, key, message)
    for field, value in expected.items():
        actual = document.get(field)
        require(type(actual) is type(value) and actual == value, reason, f"{key}.{field}", message)


def member(manifest, name, key):
    files = manifest.get("program_files")
    matches = [row for row in files if isinstance(row, dict) and row.get("path") == name] if isinstance(files, list) else []
    require(len(matches) == 1 and is_sha(matches[0].get("sha256"))
            and type(matches[0].get("size_bytes")) is int and matches[0]["size_bytes"] > 0,
            "manifest_mismatch", f"{key}.program_files[{name}]", "The expected program manifest member is missing or invalid.")
    return matches[0]


def check_manifest(manifest, key, version):
    fields_match(manifest, {"schema_version": 2, "version": version, "product": "\u6613\u8fb0",
                            "platform": "windows-x86_64", "executable": "yichen.exe", "data_directory": "data",
                            "distribution": "portable-release", "release_channel": "internal", "release_role": "update",
                            "package_profile": "internal", "temporary_auth_bypass_capable": False},
                 "manifest_mismatch", key, "Expected this version's normal-auth Windows internal update manifest.")
    activation_key = f"{key}.activation"
    activation = manifest.get("activation")
    expected = {"schema_version": 1, "startup_protocol": 2, "maintenance_policy": "program_only_no_migration",
                "selection": "whole_release"}
    fields_match(activation, expected, "manifest_mismatch", activation_key,
                 "Expected the short-slot, program-only activation contract.")
    predecessors = activation.get("validated_from_build_ids")
    require(type(predecessors) is list and 0 < len(predecessors) <= 128 and all(is_sha(item) for item in predecessors)
            and len(set(predecessors)) == len(predecessors) and (version != TARGET_VERSION or predecessors == [SOURCE_BUILD]),
            "manifest_mismatch", f"{activation_key}.validated_from_build_ids",
            "Expected valid predecessor IDs and the target's exact A13 binding.")
    # Rust's ReleaseActivation denies unknown fields. Matching its declaration does not authorize an upgrade.
    require(activation.keys() == expected.keys() | {"validated_from_build_ids"}, "manifest_mismatch", activation_key,
            "The activation declaration has unexpected fields.")
    expected_build = manifest.get("build_id")
    require(is_sha(expected_build) and (expected_build == SOURCE_BUILD if version != TARGET_VERSION else expected_build != SOURCE_BUILD),
            "manifest_mismatch", f"{key}.build_id", "The declared build does not match this side of the A13 upgrade.")
    member(manifest, MODEL_CATALOG, key)
    return member(manifest, SNAPSHOT, key)


def check_support(source, target):
    reason = "data_contract_mismatch"
    expected = {"schema_version": 3, "postgres_major_version": 17, "design_layout_version": 5,
                "helper": "runtime/maintenance/yichen-updater.exe"}
    old, new = source.get("maintenance"), target.get("maintenance")
    fields_match(old, expected, reason, "source.maintenance", "The A13 maintenance contract does not match.")
    fields_match(new, expected, reason, "target.maintenance", "The target maintenance contract does not match.")
    catalog = "persistent_owner_catalog"
    matrices = ("owner_schema_matrix", "sidecar_schema_matrix")
    require(set(new) == set(expected) | {catalog, *matrices}, reason, "target.maintenance",
            "The target does not declare the expected maintenance fields.")
    try:
        require(_digest(old) == SOURCE_SUPPORT, reason, "source.maintenance", "The A13 maintenance digest does not match.")
        for key in matrices:
            require(_digest(new[key]) == _digest(old[key]), reason, f"target.maintenance.{key}",
                    "The database contract differs from A13; this route cannot migrate it.")
        validate_persistent_catalog(new[catalog])
        return old[catalog], new[catalog], _digest(new)
    except Hold:
        raise
    except (TypeError, ValueError, RecursionError) as error:
        raise Hold(reason, "target.maintenance.persistent_owner_catalog", "The typed persistent contract is invalid.") from error


def _format_sources(descriptor):
    if descriptor["kind"] in {"integer", "literal"}:
        yield from descriptor["source_bindings"]
    elif descriptor["kind"] == "tuple":
        for field in descriptor["fields"]:
            yield from _format_sources(field["descriptor"])


def _sources(leaf):
    return {*leaf["root_binding"]["construction_sources"], *leaf["writer_bindings"], *leaf["reader_bindings"],
            *leaf["codec_bindings"], *leaf["probe_binding"]["reader_bindings"], *_format_sources(leaf["format_descriptor"])}


def affected_keys(before, after):
    # The key-only part of the historical derive_closure.exact_closure audit, matching Rust affected_items.
    reason = "data_contract_mismatch"
    for field in ("schema_version", "product", "coverage_profile"):
        require(before[field] == after[field], reason, f"persistent_owner_catalog.{field}", "Catalog profiles differ.")

    def indexed(catalog, field, identity):
        return {record[identity]: record for record in catalog[field]}

    old, new = (indexed(catalog, "source_bindings", "source_id") for catalog in (before, after))
    for key, row in old.items():
        require(key in new and row["path"] == new[key]["path"], reason, f"source:{key}", "A source was removed or moved.")
    changed = {key for key, row in new.items() if old.get(key) != row}

    old, new = (indexed(catalog, "roots", "root_id") for catalog in (before, after))
    for key, row in old.items():
        require(new.get(key) == row, reason, f"root:{key}", "An existing data root was removed or changed.")
    roots = {f"root:{key}" for key, row in new.items() if key not in old or changed.intersection(row["construction_sources"])}
    affected = roots | {f"source:{key}" for key in changed}

    old, new = (indexed(catalog, "owners", "owner") for catalog in (before, after))
    for owner in old:
        require(owner in new, reason, f"owner:{owner}", "An existing data owner was removed.")
    dependents = {}
    for owner, record in new.items():
        previous = indexed(old.get(owner, {"leaves": []}), "leaves", "leaf_id")
        leaves = indexed(record, "leaves", "leaf_id")
        for key in previous:
            require(key in leaves, reason, f"leaf:{owner}/{key}", "An existing data declaration was removed.")
        for key, row in leaves.items():
            item, prior = f"leaf:{owner}/{key}", previous.get(key)
            root = row["root_binding"]
            if prior is not None:
                for field in ("parent", "scope_binding", "preservation", "admission_status"):
                    require(prior[field] == row[field], reason, f"{item}.{field}", "An existing data declaration was changed incompatibly.")
                require(root["root_id"] == prior["root_binding"]["root_id"]
                        and set(prior["root_binding"]["paths"]) <= set(root["paths"]), reason, f"{item}.root_binding",
                        "An existing data path was removed or moved.")
            if (prior != row or changed & _sources(row) or f"root:{root['root_id']}" in roots
                    or roots.intersection(row["dependencies"])):
                affected.add(item)
            for dependency in row["dependencies"]:
                dependents.setdefault(dependency, set()).add(item)

    pending = list(affected)
    while pending:
        for item in dependents.get(pending.pop(), ()):
            if item not in affected:
                affected.add(item)
                pending.append(item)
    return sorted(affected)


def supplied_review(target_path, source_root, manifest_row, target_catalog):
    if source_root is None:
        raise Hold("review_missing", REVIEW, "Supply the target's frozen source root to inspect its review input.")
    snapshot, digest, size = read_control(target_path.with_name(SNAPSHOT), SNAPSHOT)
    require((digest, size) == (manifest_row["sha256"], manifest_row["size_bytes"]), "review_mismatch", SNAPSHOT,
            "The source snapshot does not match the target manifest.")
    try:
        rows = snapshot_rows(snapshot)
    except (ValueError, RecursionError) as error:
        raise Hold("review_mismatch", SNAPSHOT, "The bound source snapshot is invalid.") from error

    def bound_document(name):
        document, sha, length = read_control(source_root / name, name)
        require(rows.get(name) == {"path": name, "sha256": sha, "size_bytes": length}, "review_mismatch", name,
                "This file does not match the target's bound source snapshot.")
        return document

    require(bound_document(CATALOG) == target_catalog, "data_contract_mismatch", CATALOG,
            "The bound source catalog differs from the target manifest's owner catalog.")
    return bound_document(REVIEW)


def check_review(review, support_digest, required_items):
    reason = "review_mismatch"
    key = "review"
    binding = {"schema_version": 1, "source_build_id": SOURCE_BUILD, "source_manifest_sha256": SOURCE_MANIFEST,
               "target_version": TARGET_VERSION}
    fields_match(review, binding, reason, key, "The review identifies a different upgrade pair.")
    require(set(review) <= set(binding) | {"target_support_sha256", "evidence"}, reason, key,
            "The review contains fields the maintenance contract does not accept.")
    actual, evidence = review.get("target_support_sha256"), review.get("evidence")
    if actual is None and evidence == []:
        raise Hold("review_empty", "review.evidence", "The bound review input is empty. This is not an upgrade-capable candidate.")
    require(is_sha(actual) and actual == support_digest, reason, "review.target_support_sha256",
            "The review does not bind the target's current maintenance contract.")
    require(isinstance(evidence, list) and bool(evidence), reason, "review.evidence", "The review has no evidence entries.")
    items = []
    for index, row in enumerate(evidence):
        field = f"review.evidence[{index}]"
        require(isinstance(row, dict) and set(row) == {"item", "evidence_sha256"} and isinstance(row["item"], str),
                reason, field, "The evidence entry is not a named review key and evidence hash.")
        require(is_sha(row["evidence_sha256"]), reason, f"{field}.evidence_sha256",
                f"Invalid SHA-256 for {ascii(row['item'])[:130]}.")
        items.append(row["item"])
    missing, extra = set(required_items).difference(items), set(items).difference(required_items)
    if missing:
        raise Hold(reason, min(missing), f"No evidence entry for this key ({len(missing)} missing).")
    if extra:
        raise Hold(reason, "review.evidence", f"Unexpected evidence key {ascii(min(extra))[:130]} ({len(extra)} extra).")
    require(items == required_items and bool(required_items), reason, "review.evidence", "The exact keys must be sorted and unique.")
    raise Hold("review_untrusted", "review.evidence", "The evidence declarations match, but hashes do not authenticate release approval.")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source-manifest", type=Path, required=True, help="Original A13 manifest")
    parser.add_argument("--target-manifest", type=Path, required=True, help="Original 0.2.2 manifest next to its source snapshot")
    parser.add_argument("--target-source-root", type=Path, help="Optional frozen target source tree for review input inspection")
    args = parser.parse_args(argv)

    try:
        source, digest, _ = read_control(args.source_manifest, "source_manifest")
        check_manifest(source, "source", "0.2.1")
        require(digest == SOURCE_MANIFEST, "manifest_mismatch", "source.manifest_sha256",
                "These bytes are not the exact archived A13 manifest.")
        target, target_sha, _ = read_control(args.target_manifest, "target_manifest")
        member_row = check_manifest(target, "target", TARGET_VERSION)
        print("Manifest declarations match the A13 -> 0.2.2 Windows Setup route.")
        print(f"Target manifest SHA-256: {target_sha}")
        old, new, support = check_support(source, target)
        items = affected_keys(old, new)
        counts = Counter(key.split(":", 1)[0] for key in items)
        print(f"Target maintenance SHA-256: {support}")
        print(f"Affected review keys: {len(items)} ({counts['source']} source, {counts['leaf']} leaf, {counts['root']} root)")
        review = supplied_review(args.target_manifest, args.target_source_root, member_row, new)
        check_review(review, support, items)
    except Hold as error:
        print(f"Upgrade on hold [{error.reason}] ({error.key}): {error}")
    print("not_checked: trusted approval, compiled review and build binding, Setup volumes, and installed data.")
    return 2  # This diagnostic has no authorizing outcome.


if __name__ == "__main__":
    raise SystemExit(main())
