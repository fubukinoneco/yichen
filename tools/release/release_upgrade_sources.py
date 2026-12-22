"""Bind each online predecessor reader, or the exact local-only Setup reader."""
from __future__ import annotations

import argparse
from contextlib import ExitStack
import hashlib
import importlib
import json
import os
from pathlib import Path
import stat
import sys

if __name__ == "__main__":
    script = Path(__file__).resolve()
    sys.path[:0] = [str(script.parent), str(script.parents[2])]

from release_archive_io import open_asset
import release_local_026 as local
from release_data_guard import HELPER, ReviewedEdge, _member, check_contracts, check_reader
from release_provenance import canonical, digest as contract_digest, need, scoped
from release_source_inputs import HEX, ROOT, _decode_json, plain, write_new_json
from verify_internal_maintenance import _ntfs_required, _read_bound
from verify_internal_release_fresh import StepObservationFailure, run_step

KIND = "public_windows_upgrade_source_readers"
STATUS = "metadata_compatible_only"
RELEASE_AREAS = ("build", "dist", ".validation")
MANIFEST = "yichen-release-manifest.json"
MAX_INDEX = 256 * 1024


def is_sha(value):
    return isinstance(value, str) and HEX.fullmatch(value) is not None


def scoped_path(root, value, areas):
    path = Path(value)
    path = path if path.is_absolute() else root / path
    need(any(path.is_relative_to(root / area) and path != root / area for area in areas)
         and not any(":" in part or part.endswith((" ", ".")) or part.casefold() in {"data", "resource-data"}
                     for part in path.relative_to(root).parts), "release.upgrade_evidence_invalid_path")
    return scoped(path, root, areas)


def bound_json(root, ref, *, areas=(".validation",), limit=MAX_INDEX):
    need(isinstance(ref, dict) and set(ref) == {"path", "sha256"} and is_sha(ref["sha256"]),
         "release.upgrade_evidence_pin_required")
    path = scoped_path(root, ref["path"], areas)
    raw = _read_bound(path, limit)
    need(hashlib.sha256(raw).hexdigest() == ref["sha256"], "release.upgrade_evidence_digest_changed")
    return path, _decode_json(raw)


def public_plan(root, ref):
    # Publication and subsequent readback must accept the same approved
    # bytes, including a Windows BOM. Never re-encode an archived plan.
    need(isinstance(ref, dict) and set(ref) == {"path", "sha256"} and is_sha(ref["sha256"]),
         "release.upgrade_evidence_pin_required")
    path = scoped_path(root, ref["path"], (".validation",))
    publisher = importlib.import_module("publish-private-github-release")
    return path, publisher.read_file(path, MAX_INDEX, ref["sha256"])


def _open_bound(stack, path, *, max_size, size=None):
    plain(path)
    file = stack.enter_context(open_asset(path))
    info = os.fstat(file.fileno())
    need(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and 0 < info.st_size <= max_size
         and (size is None or info.st_size == size), "release.upgrade_source_not_ordinary_bounded_file")
    return file


def identity(manifest, sha256):
    return {"version": manifest["version"], "build_id": manifest["build_id"], "manifest_sha256": sha256}


def _verify_codec_review(root, ref, source, target, source_sha, stack):
    """Reproduce the already reviewed archive members, never approve a codec change here."""
    review = importlib.import_module("stage-forward-codec-review")
    path, approval = bound_json(root, ref, limit=65536)
    build = source["build_id"]
    need(path.name == "approval.json" and path.parent.name == build and approval.get("source_manifest_sha256") == source_sha,
         "release.upgrade_source_codec_review_unbound")
    for name, limit in [("approval.json", 65536), ("source-manifest.json", 64 << 20),
                        *((check + ".json", 32 << 20) for check in sorted(review.required_checks(target["version"])))]:
        _open_bound(stack, path.parent / name, max_size=limit)
    need(ref["sha256"] == hashlib.sha256(_read_bound(path, 65536)).hexdigest(),
         "release.upgrade_source_codec_review_changed")
    catalog = target["maintenance"]["persistent_owner_catalog"]
    setup = target["version"] == local.VERSION
    if setup:
        local.validate(source, source_sha, target["maintenance"])
    else:
        changes, added_sources, added_leaves = review.catalog_delta(source["maintenance"]["persistent_owner_catalog"], catalog)
        need(bool(changes) and not added_sources and not added_leaves,
             "release.upgrade_only_reviewed_source_hash_changes_supported")
    expected = review.prepare(path.parent, build, target["version"], target["source_revision"], catalog,
                              target["package_profile"])
    for name, raw in expected.items():
        bound = _member(target, f"docs/maintenance/forward/{build}/{name}")
        need(bound["size_bytes"] == len(raw) and bound["sha256"] == hashlib.sha256(raw).hexdigest(),
             "release.upgrade_source_codec_review_not_sealed")
    return ReviewedEdge(source_sha, contract_digest(source["maintenance"]), contract_digest(target["maintenance"]), setup)


def _load_sources(root, target, index, stack):
    archive = importlib.import_module("prepare-signed-update")
    future = not archive.setup_only(target) and archive.rolling_successor(target)
    fields = {"schema_version", "sources"} | ({"predecessor"} if future else set())
    need(isinstance(index, dict) and set(index) == fields and type(index["schema_version"]) is int
         and index["schema_version"] == (2 if future else 1)
         and isinstance(index["sources"], list) and 1 <= len(index["sources"]) <= 100,
         "release.upgrade_exact_source_index_required")
    sources, seen, normalized, reviewed, total_bytes = [], set(), set(), {}, 0
    for entry in index["sources"]:
        fields = {"path", "sha256", "build_id"}
        need(isinstance(entry, dict) and set(entry) in (fields, fields | {"codec_review"})
             and is_sha(entry["sha256"]) and is_sha(entry["build_id"]), "release.upgrade_source_pin_required")
        path = scoped_path(root, entry["path"], RELEASE_AREAS)
        need(path.name == MANIFEST and path not in normalized, "release.upgrade_archived_source_manifest_required")
        raw = _open_bound(stack, path, max_size=archive.MAX_MANIFEST_BYTES).read()
        total_bytes += len(raw)
        need(total_bytes <= archive.MAX_MANIFEST_BYTES, "release.upgrade_source_manifests_unbounded")
        _, digest = archive.bind_setup_source(raw, target, [entry["build_id"]])
        need(digest == entry["sha256"] and digest not in seen, "release.upgrade_source_manifest_digest_changed")
        source = _decode_json(raw)
        if "codec_review" in entry:
            reviewed[source["build_id"]] = _verify_codec_review(root, entry["codec_review"], source, target, digest, stack)
        sources.append((path.parent, source, digest))
        seen.add(digest)
        normalized.add(path)
    contract = check_contracts([manifest for _, manifest, _ in sources], target, reviewed=reviewed)
    delivery = None
    if future:
        from release_rolling_upgrade import DELIVERY, delivered_source
        try:
            delivery = delivered_source(root, index["predecessor"])
        except (AttributeError, KeyError, OSError, TypeError, ValueError) as error:
            raise ValueError(DELIVERY) from error
        need(sum(identity(src, sha) == delivery.identity for _, src, sha in sources) == 1, DELIVERY)
    return sources, contract, sorted(reviewed), delivery


def _hold_reader(stack, source_root, source):
    helper = source_root / HELPER
    expected = _member(source, HELPER)
    file = _open_bound(stack, helper, max_size=128 * 1024**2, size=expected["size_bytes"])
    need(hashlib.file_digest(file, "sha256").hexdigest() == expected["sha256"],
         "release.upgrade_original_updater_digest_changed")
    return helper


def _verify_reader(log_root, label, observed, source, target, source_sha256, target_sha256):
    need(isinstance(observed, dict) and set(observed) == {"process", "stdout_sha256"}
         and is_sha(observed["stdout_sha256"]), "release.upgrade_source_reader_receipt_invalid")
    process = observed["process"]
    started = _decode_json(_read_bound(log_root / f"{label}.started.json", 4096))
    ended = _decode_json(_read_bound(log_root / f"{label}.exit.json", 4096))
    stdout = _read_bound(log_root / f"{label}.stdout.log", 16384)
    need(isinstance(process, dict) and set(process) == {
        "name", "pid", "started_at_utc", "exited_at_utc", "natural_exit_code"
    } and canonical(process) == canonical(ended) and process["name"] == label
         and type(process["natural_exit_code"]) is int and process["natural_exit_code"] == 0
         and type(process["pid"]) is int and process["pid"] > 0
         and all(isinstance(process[k], str) and process[k] for k in ("started_at_utc", "exited_at_utc"))
         and process["started_at_utc"] <= process["exited_at_utc"]
         and canonical(started) == canonical({key: process[key] for key in ("pid", "started_at_utc")})
         and hashlib.sha256(stdout).hexdigest() == observed["stdout_sha256"],
         "release.upgrade_source_reader_natural_exit_unproved")
    check_reader(source, target, source_sha256, target_sha256, _decode_json(stdout))


def execute(candidate, target_sha, index_ref, evidence, *, root=ROOT):
    """Use only a pinned reader and two sealed manifests. No installation or Data."""
    _ntfs_required(root)
    candidate = scoped_path(root, candidate, RELEASE_AREAS)
    evidence = scoped_path(root, evidence, (".validation",))
    need(evidence.parent.is_dir() and not evidence.exists() and not evidence.is_relative_to(candidate),
         "release.upgrade_source_reader_fresh_evidence_required")
    _, index = bound_json(root, index_ref)
    with ExitStack() as stack:
        archive = importlib.import_module("prepare-signed-update")
        raw_target = _open_bound(stack, candidate / MANIFEST, max_size=archive.MAX_MANIFEST_BYTES).read()
        need(is_sha(target_sha) and hashlib.sha256(raw_target).hexdigest() == target_sha,
             "release.upgrade_candidate_manifest_digest_changed")
        target = _decode_json(raw_target)
        sources, _, _, _ = _load_sources(root, target, index, stack)
        locations = [candidate, *(directory for directory, _, _ in sources)]
        need(all(not (evidence.is_relative_to(directory) or directory.is_relative_to(evidence)) for directory in locations)
             and all(not (candidate.is_relative_to(directory) or directory.is_relative_to(candidate)) for directory in locations[1:]),
             "release.upgrade_source_reader_disjoint_programs_required")
        evidence.mkdir()
        setup = target["version"] == local.VERSION
        report = {"schema_version": 1, "kind": local.READER_KIND if setup else KIND, "status": "HOLD_failed_or_unknown_no_replay",
                  "source_index": index_ref, "target": identity(target, target_sha), "readers": []}
        try:
            target_reader = _hold_reader(stack, candidate, target) if setup else None
            for number, (directory, source, sha256) in enumerate(sources, 1):
                helper = _hold_reader(stack, directory, source)
                label = f"source-{number:03}"
                command = [str(target_reader), "check-local-setup-edge"] if setup else [str(helper), "check-forward-edge"]
                process = run_step(evidence, label, [*command, str(directory), str(candidate)], {0})
                raw = _read_bound(evidence / f"{label}.stdout.log", 16384)
                check_reader(source, target, sha256, target_sha, _decode_json(raw))
                report["readers"].append({"process": process, "stdout_sha256": hashlib.sha256(raw).hexdigest()})
            report["status"] = local.READER_STATUS if setup else STATUS
        except StepObservationFailure as error:
            report["failed_process"] = error.step
            raise
        finally:
            write_new_json(evidence / "receipt.json", report)
    return report


def verify(root, ref, target, target_sha):
    path, report = bound_json(root, ref)
    setup = target["version"] == local.VERSION
    need(path.name == "receipt.json" and path.parent != root / ".validation" and isinstance(report, dict)
         and set(report) == {"schema_version", "kind", "status", "source_index", "target", "readers"}
         and type(report["schema_version"]) is int and report["schema_version"] == 1
         and report["kind"] == (local.READER_KIND if setup else KIND)
         and report["status"] == (local.READER_STATUS if setup else STATUS)
         and report["target"] == identity(target, target_sha),
         "release.upgrade_source_reader_gate_required")
    _, index = bound_json(root, report["source_index"])
    with ExitStack() as stack:
        sources, contract, reviewed_hashes, delivery = _load_sources(root, target, index, stack)
        readers = report["readers"]
        need(isinstance(readers, list) and len(readers) == len(sources), "release.upgrade_source_reader_coverage_incomplete")
        for number, (directory, source, sha256) in enumerate(sources, 1):
            _hold_reader(stack, directory, source)
            _verify_reader(path.parent, f"source-{number:03}", readers[number - 1], source, target, sha256, target_sha)
    return [(source, identity(source, sha256)) for _, source, sha256 in sources], contract, reviewed_hashes, delivery


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--execute", action="store_true", required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--target-manifest-sha256", required=True)
    parser.add_argument("--source-index", type=Path, required=True)
    parser.add_argument("--source-index-sha256", required=True)
    parser.add_argument("--evidence-root", type=Path, required=True)
    args = parser.parse_args()
    try:
        index = {"path": str(args.source_index), "sha256": args.source_index_sha256}
        report = execute(args.candidate, args.target_manifest_sha256, index, args.evidence_root)
    except (ValueError, OSError, KeyError, TypeError, AttributeError) as error:
        parser.exit(2, f"Public predecessor metadata check stopped: {error}\n")
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
