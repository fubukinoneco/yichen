"""Stage a reviewed, exact program-only compatibility edge for a future Windows update."""
import argparse
import hashlib
import json
from pathlib import Path
import re

import release_local_026 as local
from release_source_inputs import _decode_json, plain

HEX = re.compile(r"[0-9a-f]{64}")
VERSION = re.compile(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)")
CHECKS = {"old_data_readback", "new_data_reopened", "interrupted_recovery", "framework_only_update"}
MAX_DELTA = 256
EXCLUDED_BROWSERS = (
    "identities/{person}/browser-profile", "identities/{person}/browser-service",
    "identities/{person}/.browser-profile-retired-v1", "identities/{person}/.browser-service-retired-v1",
    "identities/{person}/browser-module-v2/profile",
)
EXACT_FIELDS = {"reviewer", "disposition", "source_build_id", "source_manifest_sha256",
                "target_version", "target_source_revision", "changes", "checks"}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def raw_file(path, limit):
    path = plain(path)
    info = path.stat()
    require(path.is_file() and info.st_nlink == 1 and 0 < info.st_size <= limit, "invalid input: " + path.name)
    with path.open("rb") as stream:
        raw = stream.read(limit + 1)
    require(len(raw) == info.st_size, "input changed: " + path.name)
    return raw


def canonical(value):
    return json.dumps(value, ensure_ascii=True, separators=(",", ":"), allow_nan=False).encode("ascii")


def version(s):
    require(isinstance(s, str) and VERSION.fullmatch(s), "stable version required")
    return tuple(map(int, s.split(".")))


def source_fields(row):
    return {field: value for field, value in row.items() if field != "value" or value is not None}


def catalog_digest(catalog):
    # Rust hashes typed data after omitting absent optional source values.
    data = dict(catalog, source_bindings=[source_fields(row) for row in catalog["source_bindings"]])
    raw = json.dumps(data, ensure_ascii=False, sort_keys=True, separators=(",", ":"), allow_nan=False)
    return hashlib.sha256(raw.encode("utf-8")).hexdigest()


def indexed_rows(rows, key, error):
    require(isinstance(rows, list) and all(isinstance(row, dict) and isinstance(row.get(key), str)
                                         for row in rows), error)
    ids = [row[key] for row in rows]
    require(ids == sorted(set(ids)), error)
    return dict(zip(ids, rows))


def data_paths(roots, leaf):
    binding = leaf["root_binding"]
    root_id = binding["root_id"]
    root = roots.get(root_id)
    if root is None or root["backup_scope"] != "whole_data":
        return None
    if root_id == "DATA":
        return binding["paths"]
    return [root["path_template"] + "/" + path for path in binding["paths"]]


def possible_overlap(left, right):
    for a, b in zip(left.split("/"), right.split("/")):
        if any("{file}" in part or "{filename}" in part for part in (a, b)):
            return True
        if "{" not in a and "{" not in b and a.upper() != b.upper():
            return False
    return True


def check_new_data_paths(before, after, additions):
    roots = indexed_rows(after["roots"], "root_id", "invalid roots")
    occupied = list(EXCLUDED_BROWSERS)
    for owner in before["owners"]:
        for leaf in owner["leaves"]:
            occupied.extend(data_paths(roots, leaf) or [])
    count = 0
    for _, _, leaf in additions:
        paths = data_paths(roots, leaf)
        require(paths and leaf["admission_status"] == "same_contract_only", "new leaf has no admitted backup scope")
        count += len(paths)
        require(count <= MAX_DELTA, "too many new paths")
        for path in paths:
            require(re.fullmatch(r"[A-Za-z0-9/_.{}-]+", path)
                    and not any(not p or p.endswith(".") or re.fullmatch(r"CON|PRN|AUX|NUL|COM[0-9]|LPT[0-9]", p.split(".")[0].upper())
                                for p in path.split("/"))
                    and not any(possible_overlap(old_path, path) for old_path in occupied),
                    "new leaf path is unsafe or may overlap old data")
        occupied.extend(paths)


def catalog_delta(before, after):
    require({k: v for k, v in before.items() if k not in ("source_bindings", "owners")} ==
            {k: v for k, v in after.items() if k not in ("source_bindings", "owners")}, "typed data owners or layouts changed")
    old_owners = indexed_rows(before["owners"], "owner", "typed data owners changed")
    new_owners = indexed_rows(after["owners"], "owner", "typed data owners changed")
    require(list(old_owners) == list(new_owners), "typed data owners changed")
    added_leaves = []
    for owner, old in old_owners.items():
        new = new_owners[owner]
        require({k: v for k, v in old.items() if k != "leaves"} == {k: v for k, v in new.items() if k != "leaves"},
                "typed data owners changed")
        old_leaves = indexed_rows(old["leaves"], "leaf_id", "invalid old leaves")
        new_leaves = indexed_rows(new["leaves"], "leaf_id", "invalid new leaves")
        require(all(new_leaves.get(key) == leaf for key, leaf in old_leaves.items()), "existing data leaf changed")
        added_leaves.extend((owner, key, leaf) for key, leaf in new_leaves.items() if key not in old_leaves)
    old_rows = indexed_rows(before["source_bindings"], "source_id", "invalid old source bindings")
    new_rows = indexed_rows(after["source_bindings"], "source_id", "invalid new source bindings")
    changes = []
    for key, a in old_rows.items():
        b = new_rows.get(key)
        require(b is not None and {k: v for k, v in source_fields(a).items() if k != "sha256"} ==
                {k: v for k, v in source_fields(b).items() if k != "sha256"}, "source selector, path or typed value changed")
        if a["sha256"] != b["sha256"]:
            require(all(HEX.fullmatch(v["sha256"]) for v in (a, b)), "invalid source hash")
            changes.append([key, a["sha256"], b["sha256"]])
    added_sources = [key for key in new_rows if key not in old_rows]
    require(all(HEX.fullmatch(new_rows[key]["sha256"]) for key in added_sources), "invalid added source hash")
    return changes, added_sources, added_leaves


def required_checks(target_version):
    return CHECKS | local.EXTRA_CHECKS if target_version == local.VERSION else CHECKS


def prepare(folder, source, target_version, revision, target_catalog, target_profile="internal"):
    previous_raw = raw_file(folder / "source-manifest.json", 64 << 20)
    previous = _decode_json(previous_raw)
    inputs = _decode_json(raw_file(folder / "approval.json", 65536))
    require(previous["build_id"] == source == inputs["source_build_id"]
            and hashlib.sha256(previous_raw).hexdigest() == inputs["source_manifest_sha256"]
            and version(target_version) > version(previous["version"]) >= (0, 2, 1)
            and inputs["target_version"] == target_version and inputs["target_source_revision"] == revision
            and 0 < len(revision) <= 160 and revision.isascii()
            and target_profile in {"internal", "official"}, "edge identity mismatch")
    setup = target_version == local.VERSION
    disposition = local.DISPOSITION if setup else "reviewed_program_only_no_migration"
    require(inputs["disposition"] == disposition
            and re.fullmatch(r"[A-Za-z0-9_.-]{1,48}", inputs["reviewer"]), "explicit review required")
    old_catalog = previous["maintenance"]["persistent_owner_catalog"]
    extension = {}
    if setup:
        # This is not a program-only codec extension. The exact old/new typed
        # contracts, including every leaf and source digest, are pinned as a whole.
        require(target_profile == "internal" and re.fullmatch(r"[!-~]{1,160}", revision), local.ERROR)
        new = local.expected_support(previous["maintenance"], target_catalog)
        extension = local.validate(previous, inputs["source_manifest_sha256"], new)
        require(set(inputs) == (EXACT_FIELDS - {"changes"}) | set(extension)
                and all(inputs[k] == v for k, v in extension.items()), local.ERROR)
        v2 = False
    else:
        changes, added_sources, added_leaves = catalog_delta(old_catalog, target_catalog)
        v2 = target_profile == "official" or bool(added_sources or added_leaves)
    if v2:
        require(version(target_version) >= (0, 2, 3) and version(previous["version"]) >= (0, 2, 2)
                and re.fullmatch(r"[!-~]{1,160}", revision), "unsupported additive edge")
        check_new_data_paths(old_catalog, target_catalog, added_leaves)
        extension = dict(target_package_profile=target_profile, target_catalog_sha256=catalog_digest(target_catalog),
                         added_sources=added_sources, added_leaves=[[o, key] for o, key, _ in added_leaves])
    if not setup:
        require(set(inputs) == EXACT_FIELDS | set(extension), "unexpected approval fields")
        require(len(changes) + len(added_sources) + len(added_leaves) <= MAX_DELTA
                and (v2 or changes) and inputs["changes"] == changes
                and all(inputs[key] == value for key, value in extension.items()), "unreviewed source or leaf change set")
    checks = inputs["checks"]
    require(isinstance(checks, dict) and set(checks) == required_checks(target_version), "independent check results required")
    # The reviewed originals stay with engineering; only their hashes and a bounded disposition ship.
    for check, expected in checks.items():
        receipt = raw_file(folder / (check + ".json"), 32 << 20)
        checked = _decode_json(receipt)
        require(isinstance(expected, str) and HEX.fullmatch(expected)
                and hashlib.sha256(receipt).hexdigest() == expected
                and isinstance(checked, dict) and checked.get("status") == "passed"
                and checked.get("check") == check and checked.get("target_version") == target_version
                and checked.get("target_source_revision") == revision
                and checked.get("source_manifest_sha256") == inputs["source_manifest_sha256"]
                and (not setup or all(checked.get(k) == v for k, v in extension.items()))
                and (not v2 or all(checked.get(key) == extension[key]
                                    for key in ("target_package_profile", "target_catalog_sha256"))),
                "missing, unbound or failed check: " + check)
    evidence = canonical(dict(reviewer=inputs["reviewer"], disposition=inputs["disposition"],
                              checks={k: checks[k] for k in sorted(checks)}))
    kind = local.KIND if setup else "yichen.program-only-codec-review." + ("v2" if v2 else "v1")
    review = canonical(dict(kind=kind, source_version=previous["version"],
                            source_build_id=source, source_manifest_sha256=inputs["source_manifest_sha256"],
                            target_version=target_version, target_source_revision=revision,
                            evidence_sha256=hashlib.sha256(evidence).hexdigest(),
                            **({} if setup else {"changes": changes}), **extension))
    return {"review.json": review, "evidence.json": evidence}


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("reviews", "candidate", "catalog"):
        p.add_argument("--" + name, required=True, type=Path)
    p.add_argument("--target-version", required=True)
    p.add_argument("--revision", required=True)
    p.add_argument("--from-build", nargs="+", required=True)
    args = p.parse_args()
    allowed = set(args.from_build)
    require(all(HEX.fullmatch(b) for b in allowed), "invalid source build ID")
    folders = list(plain(args.reviews.absolute()).iterdir())
    require(folders and all(plain(f).is_dir() and f.name in allowed for f in folders), "undeclared source directory")
    if args.target_version == local.VERSION:
        require(len(args.from_build) == 2 and {f.name for f in folders} == allowed
                == {s["build_id"] for s in local.policy()["predecessors"]}, local.ERROR)
    catalog = _decode_json(raw_file(args.catalog, 16 << 20))
    header = _decode_json(raw_file(args.candidate / "yichen-release-manifest.json", 64 << 20))
    profile = (header.get("package_profile"), header.get("release_channel"), header.get("release_role"))
    require(header.get("version") == args.target_version and header.get("distribution") == "portable-release"
            and header.get("temporary_auth_bypass_capable") is False
            and profile in {("internal", "internal", "update"), ("official", None, None)}, "unadmitted target profile")
    staged = [(f.name, prepare(f, f.name, args.target_version, args.revision, catalog, profile[0])) for f in folders]
    out = plain(args.candidate.absolute() / "docs/maintenance/forward")
    out.mkdir(parents=True, exist_ok=False)
    for name, files in staged:
        base = out / name
        base.mkdir()
        for file, raw in files.items():
            with (base / file).open("xb") as stream:
                stream.write(raw)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, TypeError, KeyError, OSError) as error:
        raise SystemExit(str(error))
