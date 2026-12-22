"""Plan Windows inheritance evidence from release declarations. Never run a release gate."""
from __future__ import annotations

import argparse
from collections import Counter, defaultdict, deque
import importlib
import json
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[2]
if __name__ == "__main__":
    sys.dont_write_bytecode = True
    sys.path[:0] = [str(Path(__file__).resolve().parent), str(ROOT)]

import release_local_026 as local
from a13_upgrade_preflight import _format_sources, is_sha, read_control
from create_verified_release_archive import _validate_persistent_owner_matrix
from generate_local_024_upgrade_review import SUPPORT_INPUTS, SUPPORT_METADATA
from release_provenance import need, scoped
from tools.architecture.check_release_schema_matrix import CATALOG_ID, validate_persistent_catalog

delta = importlib.import_module("prepare-file-delta")
codec_review = importlib.import_module("stage-forward-codec-review")
MANIFEST = "yichen-release-manifest.json"
CATALOG = "persistent_owner_catalog"
SIDECARS = "sidecar_schema_matrix"
POSTGRES = "owner_schema_matrix"
AREAS = ("build", "dist", ".validation")
UNKNOWN = "not_compared_before_seal"

PROFILE = {"schema_version": 2, "product": "\u6613\u8fb0", "platform": "windows-x86_64",
           "data_directory": "data", "executable": "yichen.exe", "distribution": "portable-release",
           "release_channel": "internal", "package_profile": "internal", "temporary_auth_bypass_capable": False,
           "model_assets": "embedded"}
ACTIVATION = {"schema_version": 1, "startup_protocol": 2, "selection": "whole_release",
              "maintenance_policy": "program_only_no_migration"}
CONTROL_MEMBERS = ("yichen.exe", "maintenance.ps1", "repair.bat", "update.bat", "check-deps.bat", "update-deps.bat",
                   "dependency-catalog.json", "runtime/maintenance/dependencies.json",
                   "runtime/maintenance/yichen-updater.exe", "runtime/maintenance/update.json",
                   "runtime/maintenance/builtin-model-assets.json")
REQUIRED_MEMBERS = set(CONTROL_MEMBERS) - {"check-deps.bat", "update-deps.bat"}

# Family names in the native schema matrix are not always catalog owner IDs.
SIDECAR_OWNERS = {"yichen.component_instance_metadata": "yichen.component_instance",
                  "yichen.component_user_data.document": "yichen.component_user_data",
                  "yichen.personal_pixel_room": "yichen.pixel_room",
                  "yichen.transfer.conversation_receive_cache": "yichen.transfer",
                  "yichen.transfer.conversation_submitted_media": "yichen.transfer"}


def exact(value, fields):
    return isinstance(value, dict) and value.keys() == set(fields)


def matches(value, expected):
    return isinstance(value, dict) and all(type(value.get(k)) is type(v) and value.get(k) == v for k, v in expected.items())


def uint(value, *, minimum=1):
    return type(value) is int and minimum <= value <= 2**32 - 1


def checked_support(support):
    need(exact(support, SUPPORT_METADATA.keys() | SUPPORT_INPUTS.keys()) and matches(support, SUPPORT_METADATA),
         "unsupported or incomplete maintenance declaration")
    matrix = support[POSTGRES]
    need(exact(matrix, {"schema_version", "product", "platform", "postgres_major_version", "database_scopes"})
         and matches(matrix, {"schema_version": 1, "product": "yichen", "platform": PROFILE["platform"],
                              "postgres_major_version": support["postgres_major_version"]})
         and exact(matrix["database_scopes"], {"workspace"}), "unsupported PostgreSQL matrix")
    workspace = matrix["database_scopes"]["workspace"]
    need(exact(workspace, {"minimum_readable", "modules"}) and uint(workspace["minimum_readable"], minimum=0)
         and isinstance(workspace["modules"], list) and bool(workspace["modules"]), "invalid PostgreSQL workspace scope")
    modules = workspace["modules"]
    need(all(exact(row, {"module", "target_version"}) and isinstance(row["module"], str)
             and CATALOG_ID.fullmatch(row["module"]) and uint(row["target_version"])
             and row["target_version"] >= workspace["minimum_readable"] for row in modules)
         and len({row["module"] for row in modules}) == len(modules), "invalid or duplicate PostgreSQL module")
    need(_validate_persistent_owner_matrix(support[SIDECARS], current=True), "unsupported or incomplete sidecar matrix")
    catalog = support[CATALOG]
    need(isinstance(catalog, dict) and isinstance(catalog.get("source_bindings"), list)
         and all(isinstance(row, dict) for row in catalog["source_bindings"]), "invalid catalog binding list")
    # Rust serializes a missing and an explicitly null optional literal identically.
    catalog = {**catalog, "source_bindings": [codec_review.source_fields(row) for row in catalog["source_bindings"]]}
    validate_persistent_catalog(catalog)
    return {**support, CATALOG: catalog}


def checked_manifest(manifest):
    fields = {*PROFILE, "activation", "maintenance", "program_files", "release_role", "version", "build_id",
              "built_at_utc", "source_revision", "runtime_directories"}
    need(exact(manifest, fields) and matches(manifest, PROFILE), "unsupported Windows release manifest profile")
    codec_review.version(manifest["version"])
    need(is_sha(manifest["build_id"]) and isinstance(manifest["built_at_utc"], str) and bool(manifest["built_at_utc"])
         and isinstance(manifest["source_revision"], str) and re.fullmatch(r"[!-~]{1,160}", manifest["source_revision"]),
         "incomplete manifest identity")
    activation = manifest["activation"]
    need(exact(activation, ACTIVATION.keys() | {"validated_from_build_ids"}) and matches(activation, ACTIVATION),
         "unsupported short-slot activation declaration")
    builds = activation["validated_from_build_ids"]
    role = manifest["release_role"]
    need(isinstance(builds, list) and len(builds) <= 128 and all(is_sha(build) for build in builds)
         and len(set(builds)) == len(builds) and manifest["build_id"] not in builds
         and role in ("baseline", "update") and bool(builds) == (role == "update"), "invalid predecessor bindings")
    runtime = manifest["runtime_directories"]
    need(isinstance(runtime, list) and bool(runtime)
         and all(isinstance(path, str) and path.split("/")[0].upper() not in delta.RESERVED_FOLDED
                 and all(delta._component(part) for part in path.split("/")) for path in runtime)
         and len(set(path.casefold() for path in runtime)) == len(runtime), "invalid runtime layout")
    files = manifest["program_files"]
    need(isinstance(files, list) and all(exact(row, {"path", "size_bytes", "sha256"}) for row in files),
         "invalid program inventory fields")
    inventory = {row["path"]: row for row in delta._file_rows(manifest)}
    need(all(inventory.get(path, {}).get("size_bytes", 0) > 0 for path in REQUIRED_MEMBERS),
         "incomplete package controls")
    return checked_support(manifest["maintenance"]), inventory


def input_path(path, *, manifest, root=ROOT):
    need(path.name == (MANIFEST if manifest else Path(SUPPORT_INPUTS[CATALOG]).name), "unexpected input filename")
    if not manifest:
        need(path.parent.name == "architecture", "target catalog must have its architecture matrices alongside")
    areas = AREAS if manifest else ("architecture", *AREAS)
    path = path.absolute()
    need(path.is_relative_to(root) and all(delta._component(part) and part.casefold() not in {
         "data", "resource-data", "runtime_state", ".r", ".yu"} for part in path.relative_to(root).parts),
         "input must stay in the workspace's program metadata, outside live data and slots")
    return scoped(path, root, areas)


def pinned_manifest(path, expected):
    document, actual, _ = read_control(input_path(path, manifest=True), "manifest")
    need(is_sha(expected) and actual == expected, "original manifest SHA-256 does not match its reviewed pin")
    return document


def project_catalog(path):
    catalog = input_path(path, manifest=False)
    projected, inputs = dict(SUPPORT_METADATA), {}
    for field, relative in SUPPORT_INPUTS.items():
        projected[field], inputs[field], _ = read_control(catalog.with_name(Path(relative).name), field)
    return projected, inputs


def graph(support):
    catalog = support[CATALOG]
    nodes, links, paths, owners = {}, defaultdict(set), {}, defaultdict(set)

    def link(item, role, keys):
        links[item].update((role, key) for key in keys)

    def sources(item, role, ids):
        link(item, role, ("source:" + key for key in ids))

    for row in catalog["source_bindings"]:
        nodes["source:" + row["source_id"]] = row
    roots = {row["root_id"]: row for row in catalog["roots"]}
    for root, row in roots.items():
        item = "root:" + root
        nodes[item] = row
        sources(item, "root_constructor", row["construction_sources"])
        if root != "DATA" and row["backup_scope"] == "whole_data":
            link(item, "whole_data_root", ["root:DATA"])
    sidecars = defaultdict(list)
    for row in support[SIDECARS]["families"]:
        owner = row["owner"]
        item = "sidecar:" + owner
        nodes[item] = row
        sidecars[SIDECAR_OWNERS.get(owner, owner)].append(item)
    workspace = support[POSTGRES]["database_scopes"]["workspace"]
    modules = ["postgres:workspace/" + row["module"] for row in workspace["modules"]]
    nodes["postgres:workspace"] = {"minimum_readable": workspace["minimum_readable"], "modules": modules}
    link("postgres:workspace", "postgres_module", modules)
    for item, row in zip(modules, workspace["modules"]):
        nodes[item] = row

    for owner in catalog["owners"]:
        owner_id = owner["owner"]
        prefix = f"leaf:{owner_id}/"
        for leaf in owner["leaves"]:
            item = prefix + leaf["leaf_id"]
            binding = leaf["root_binding"]
            root = binding["root_id"]
            nodes[item] = leaf
            owners[owner_id].add(item)
            link(item, "data_root", ["root:" + root])
            link(item, "dependency", leaf["dependencies"])
            if leaf["parent"] is not None:
                link(item, "parent", [prefix + leaf["parent"]])
            sources(item, "initializer_or_path", binding["construction_sources"])
            for role in ("reader", "writer", "codec"):
                sources(item, role, leaf[role + "_bindings"])
            sources(item, "format", _format_sources(leaf["format_descriptor"]))
            sources(item, "probe_reader", leaf["probe_binding"]["reader_bindings"])
            link(item, "sidecar_schema", sidecars[owner_id])
            if ("postgres:workspace/" + owner_id in modules or item in
                    {"leaf:yichen.runtime/postgres-backup", "leaf:yichen.transfer/user-data-finalization"}):
                link(item, "postgres_schema", ["postgres:workspace"])
            # Whole-Data roots have comparable paths; external roots are comparable only within the same declaration.
            data_paths = codec_review.data_paths(roots, leaf)
            paths[item] = {(root if data_paths is None else "DATA", path.casefold()) for path in
                           (binding["paths"] if data_paths is None else data_paths)}
    return nodes, links, paths, owners


def changes(before, after):
    if before is None:
        return {"delta": "added"}
    if after is None:
        return {"delta": "removed"}
    fields = sorted(key for key in before.keys() | after.keys() if before.get(key) != after.get(key))
    return {"delta": "changed", "fields": fields} if fields else {"delta": "same"}


def impact(old, new):
    previous, old_links, old_paths, old_owners = graph(old)
    target, new_links, new_paths, new_owners = graph(new)
    nodes = sorted(previous.keys() | target.keys())
    rows = {item: changes(previous.get(item), target.get(item)) for item in nodes}
    links = {item: old_links.get(item, set()) | new_links.get(item, set()) for item in nodes}

    # Identical paths can share bytes without a logical dependency. A new or moved
    # path also requires review of potential overlaps, including an old path it replaced.
    paths_by_root = defaultdict(lambda: defaultdict(set))
    for mapping in (old_paths, new_paths):
        for item, paths in mapping.items():
            for root, path in paths:
                paths_by_root[root][path].add(item)
    for root_paths in paths_by_root.values():
        for items in root_paths.values():
            for item in items:
                links[item].update(("shared_path", peer) for peer in items - {item})
    for item in old_paths.keys() | new_paths.keys():
        for root, path in old_paths.get(item, set()) ^ new_paths.get(item, set()):
            for other, peers in paths_by_root[root].items():
                if codec_review.possible_overlap(path, other):
                    for peer in peers - {item}:
                        links[peer].add(("possible_path_overlap", item))

    dependents = defaultdict(set)
    for item, scoped_links in links.items():
        for _, cause in scoped_links:
            dependents[cause].add(item)
    def closure(seeds):
        reached = set(seeds)
        queue = deque(reached)
        while queue:
            for dependent in dependents[queue.popleft()] - reached:
                reached.add(dependent)
                queue.append(dependent)
        return reached

    affected = closure(item for item in nodes if rows[item]["delta"] != "same")
    uncomposed = closure(item for item in nodes if any(
        snapshot.get(item, {}).get("admission_status") == "not_composed" for snapshot in (previous, target)))

    for item in nodes:
        row = rows[item]
        row["boundary"] = ("changed" if row["delta"] != "same" else
                           "affected" if item in affected else "unchanged_declared")
        triggers = [{"role": role, "item": cause} for role, cause in sorted(links[item]) if cause in affected]
        if triggers:
            row["via"] = triggers
        if item.startswith("source:") and row["delta"] != "same":
            row["before"] = previous.get(item)
            row["after"] = target.get(item)
        if item.startswith("leaf:"):
            leaf = target.get(item) or previous[item]
            root = leaf["root_binding"]["root_id"]
            row["backup_scope"] = (target.get("root:" + root) or previous["root:" + root])["backup_scope"]
            row["recommendation"] = ("revalidate" if item in affected else
                                     "unknown_not_composed" if item in uncomposed else
                                     "conditionally_reuse_prior_evidence")
            if item in uncomposed:
                row["has_uncomposed_boundary"] = True
                row["via_uncomposed"] = [{"role": role, "item": cause}
                                          for role, cause in sorted(links[item]) if cause in uncomposed]
        if item.startswith(("sidecar:", "postgres:workspace/")) and item in affected:
            row.update(before_version=previous.get(item, {}).get("target_version"),
                       after_version=target.get(item, {}).get("target_version"))

    by_owner = {}
    for owner in sorted(old_owners.keys() | new_owners.keys()):
        leaves = old_owners.get(owner, set()) | new_owners.get(owner, set())
        counts = Counter(rows[leaf]["recommendation"] for leaf in leaves)
        membership = ("added" if owner not in old_owners else "removed" if owner not in new_owners else
                      "leaf_set_changed" if old_owners[owner] != new_owners[owner] else "same")
        by_owner[owner] = {"membership": membership, **counts}
    counts = defaultdict(Counter)
    for item, row in rows.items():
        counts[item.partition(":")[0]][row["boundary"]] += 1
    return rows, by_owner, counts


def package_controls(before, after):
    if after is None:
        return {"status": UNKNOWN, "reason": "No target manifest, program namespace, binaries or dependency lock."}
    old, old_files = before
    new, new_files = after

    def roots(files):
        return {path.partition("/")[0] for path in files}

    def runtime_members(manifest, files):
        return {path: {name: row for name, row in files.items() if name.startswith(path + "/")}
                for path in manifest["runtime_directories"]}

    old_runtime, new_runtime = runtime_members(old, old_files), runtime_members(new, new_files)
    members = {}
    for path in CONTROL_MEMBERS:
        members[path] = (changes(old_files.get(path), new_files.get(path))["delta"]
                         if path in old_files or path in new_files else "absent_on_both")

    return {"status": "manifest_declarations_only",
            "new_program_roots": sorted(set(roots(new_files)) - set(roots(old_files))),
            "removed_program_roots": sorted(set(roots(old_files)) - set(roots(new_files))),
            "runtime_layout": "same" if old["runtime_directories"] == new["runtime_directories"] else "changed",
            "declared_runtime_members": {path: (changes(old_runtime.get(path), new_runtime.get(path))["delta"]
                                                 if old_runtime.get(path) or new_runtime.get(path) else "unknown_empty")
                                         for path in sorted(old_runtime.keys() | new_runtime.keys())},
            "predecessor_binding": "candidate_declares_source_not_reader_proof",
            "members": members,
            "same_program_members": sum(new_files.get(path) == row for path, row in old_files.items()),
            "source_program_members": len(old_files), "target_program_members": len(new_files)}


def review_scope(source, source_sha, old, new, version, target):
    if version == local.VERSION:
        policy = local.policy()
        prior = {"version": source["version"], "build_id": source["build_id"], "manifest_sha256": source_sha}
        need(prior in policy["predecessors"] and local.typed_digest(old) == policy["source_support_sha256"], local.ERROR)
        if target is not None:
            need(set(target["activation"]["validated_from_build_ids"]) == {row["build_id"] for row in policy["predecessors"]},
                 local.ERROR)
        pinned = (local.typed_digest(new) == policy["target_support_sha256"]
                  and new == local.expected_support(old, new[CATALOG]))
        q1_live = source["version"] == "0.2.4"  # Already checked against the exact archive pin above.
        origins = {"online_origin": "upgraded", "protected_origin": "protected_local_024"} if q1_live else {}
        return {"route": "exact_local_026_setup_only", "target_support_matches_policy": pinned,
                "source_acceptance_scope": "offline_and_live_required" if q1_live else "offline_compatibility_only",
                "required_codec_review_checks": sorted(codec_review.required_checks(version)),
                "required_setup_cases_this_edge": ["fresh", *origins.values()] if q1_live else [],
                "required_setup_cases_total": 3, "required_successor_origins": origins}
    if old == new:
        return {"route": "same_typed_support", "required_codec_review_checks": []}
    if all(old[key] == new[key] for key in old.keys() - {CATALOG}):
        try:
            digest_changes, additions, leaves = codec_review.catalog_delta(old[CATALOG], new[CATALOG])
        except ValueError:
            pass
        else:
            if 0 < len(digest_changes) <= codec_review.MAX_DELTA and not additions and not leaves:
                return {"route": "candidate_for_hash_only_review",
                        "required_codec_review_checks": sorted(codec_review.required_checks(version))}
    return {"route": "specialist_review_required", "reason": "Not the ordinary same-support or hash-only path."}


def plan(source, source_sha, *, target=None, target_sha=None, target_version=None, projected=None, projection_inputs=None):
    need(is_sha(source_sha), "source original manifest pin required")
    old, old_files = checked_manifest(source)
    if target is None:
        need(target_sha is None and projected is not None, "target catalog projection required")
        new = checked_support(projected)
        target_identity = {"mode": "source_projection", "input_sha256": projection_inputs,
                           "version": target_version, "build_id": None, "manifest_sha256": None}
        sealed = None
    else:
        need(is_sha(target_sha) and projected is None and target_version is None, "sealed target manifest pin required")
        new, new_files = checked_manifest(target)
        need(target["release_role"] == "update" and source["build_id"] in target["activation"]["validated_from_build_ids"],
             "source not declared in this sealed target")
        target_version = target["version"]
        target_identity = {"mode": "sealed_manifest", "version": target_version, "build_id": target["build_id"],
                           "manifest_sha256": target_sha, "source_revision": target["source_revision"]}
        sealed = (target, new_files)
    need(codec_review.version(source["version"]) < codec_review.version(target_version), "a newer target version is required")
    review = review_scope(source, source_sha, old, new, target_version, target)
    boundaries, owners, counts = impact(old, new)
    return {"schema_version": 1, "kind": "windows_inheritance_evidence_plan", "runtime_verified": False,
            "status": "plan_only" if review.get("target_support_matches_policy", True) else "hold_target_support_pin_mismatch",
            "source": {"version": source["version"], "build_id": source["build_id"], "manifest_sha256": source_sha,
                       "support_sha256": local.typed_digest(old)},
            "target": {**target_identity, "support_sha256": local.typed_digest(new)},
            "review": review, "counts": counts, "owners": owners, "boundaries": boundaries,
            "leaf_recommendations": Counter(row["recommendation"] for row in boundaries.values() if "recommendation" in row),
            "package_controls": package_controls((source, old_files), sealed),
            "not_checked": ["source projections against actual producer files", "original evidence validity or scope",
                            "compiled bytes and dependency closure", "old/new native readers", "installed user data",
                            "Setup, fresh launch, refusal, recovery, rolling, and publication gates"]}


def render(report):
    print(f"{report['status']}: {report['source']['version']} -> {report['target']['version']} ({report['target']['mode']})")
    for side in ("source", "target"):
        edge = report[side]
        print(f"  {side}: manifest={edge['manifest_sha256'] or 'not sealed'}; support={edge['support_sha256']}")
    for category, counts in report["counts"].items():
        print(f"  {category}: " + ", ".join(f"{state}={count}" for state, count in sorted(counts.items())))
    print("Leaf recommendations: " + json.dumps(report["leaf_recommendations"], sort_keys=True))
    print("Review: " + json.dumps(report["review"], sort_keys=True))
    print("Program controls: " + json.dumps(report["package_controls"], sort_keys=True))
    print("Affected boundaries (unchanged details and per-owner decisions in --json):")
    for key, row in report["boundaries"].items():
        if row["boundary"] == "unchanged_declared":
            continue
        reasons = row.get("fields", []) + [entry["role"] + "=" + entry["item"] for entry in row.get("via", [])]
        print(f"  {key}: {row['boundary']}/{row['delta']}" + (" (" + "; ".join(reasons) + ")" if reasons else ""))
    print("No prior evidence or runtime results verified. The existing release, reader and rolling gates still apply.")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source-manifest", required=True, type=Path)
    parser.add_argument("--source-manifest-sha256", required=True)
    target = parser.add_mutually_exclusive_group(required=True)
    target.add_argument("--target-manifest", type=Path)
    target.add_argument("--target-catalog", type=Path)
    parser.add_argument("--target-manifest-sha256")
    parser.add_argument("--target-version", help="Required with --target-catalog; planning label, not a sealed build")
    parser.add_argument("--json", action="store_true", help="Write the plan, not an acceptance receipt, to stdout as JSON")
    args = parser.parse_args(argv)
    if args.target_catalog is not None and (args.target_version is None or args.target_manifest_sha256 is not None):
        parser.error("--target-catalog requires --target-version and no --target-manifest-sha256")
    if args.target_manifest is not None and (args.target_manifest_sha256 is None or args.target_version is not None):
        parser.error("--target-manifest requires --target-manifest-sha256 and no --target-version")
    try:
        source = pinned_manifest(args.source_manifest, args.source_manifest_sha256)
        if args.target_manifest is not None:
            target = pinned_manifest(args.target_manifest, args.target_manifest_sha256)
            report = plan(source, args.source_manifest_sha256, target=target, target_sha=args.target_manifest_sha256)
        else:
            support, inputs = project_catalog(args.target_catalog)
            report = plan(source, args.source_manifest_sha256, target_version=args.target_version,
                          projected=support, projection_inputs=inputs)
    except (AttributeError, KeyError, OSError, RecursionError, TypeError, ValueError) as error:
        print(f"HOLD: {error}", file=sys.stderr)
        return 2
    if args.json:
        print(json.dumps(report, indent=2, sort_keys=True))
    else:
        render(report)
    return 0 if report["status"] == "plan_only" else 2


if __name__ == "__main__":
    raise SystemExit(main())
