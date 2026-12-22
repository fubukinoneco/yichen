"""Verify the complete Windows 0.2.6 local media and upgrade evidence, without signing or uploading."""
from __future__ import annotations

import argparse
from contextlib import ExitStack
import hashlib
import importlib
import json
import os
from pathlib import Path
import sys

if __name__ == "__main__":
    script = Path(__file__).resolve()
    sys.path[:0] = [str(script.parent), str(script.parents[2])]

import release_data_guard as guard
import release_provenance as provenance
import release_rolling_upgrade as rolling
import release_upgrade_sources as sources
from release_provenance import canonical, need
from release_source_inputs import write_new_json

media = importlib.import_module("verify-public-github-release")
archive = media.archive
files = media.publisher


def _sealed_bytes(candidate, target, name, limit):
    row = guard._member(target, name)
    raw = files.read_metadata_bytes(candidate / name, limit)
    need(len(raw) == row["size_bytes"] and hashlib.sha256(raw).hexdigest() == row["sha256"],
         "release.026_sealed_member_mismatch:" + name)
    return raw


def _setup_origin(project, candidate, target, binding, inputs, executable, compiled):
    error = "release.026_setup_origin_mismatch"
    recipe = compiled.get("packaging_recipe")
    need(target.get("release_role") == compiled.get("release_role") == "update"
         and compiled.get("fresh_only") is False and compiled.get("update_existing_managed_installation") is True
         and compiled.get("update_existing_flat_default_installation") is True
         and compiled.get("update_scope") == "whole_release_program_only"
         and Path(compiled.get("source_root", "")) == candidate
         and isinstance(recipe, dict) and Path(recipe["record_path"]) ==
         Path(compiled["packaging_evidence_root"]) / "packaging-provenance.json", error)
    # Packaging can use a separately reviewed packaging-only change. Compare
    # the retained inputs, never the live development tree or a new compiler.
    record = provenance.compiled_record(candidate, executable, compiled, root=project)
    original = provenance.rows(inputs)
    current = provenance.rows(record["current_source_inputs"])
    changed = sorted(key for key in original.keys() | current.keys() if original.get(key) != current.get(key))
    program = {k: v for k, v in original.items() if k not in provenance.PACKAGING_PATHS}
    need(record["candidate"] == {"root": str(candidate), "build_id": binding["build_id"],
                                 "manifest_sha256": binding["manifest_sha256"],
                                 "source_snapshot_sha256": guard._member(target, "release-source-inputs.json")["sha256"]}
         and record["original_source_inputs"] == inputs and record["changed_source_paths"] == changed
         and set(changed).issubset(provenance.PACKAGING_PATHS)
         and record["program_inputs_sha256"] == provenance.digest(program)
         and record["recipe_sha256"] == provenance.digest(record["recipe"])
         and record["recipe"]["source_files"] == [current[name] for name in provenance.PACKAGING_PATHS]
         and record["mode"] == ("packaging_only" if changed else "sealed_source_match")
         and (not changed or sources.is_sha(record["reviewed_recipe_sha256"])
              and record["reviewed_recipe"] == provenance.review(record)), error)


def verify_local(plan_path: Path, plan_sha256: str):
    root = files.ROOT
    path, plan = sources.bound_json(root, {"path": str(plan_path), "sha256": plan_sha256})
    need(path.name == "approved.json" and rolling.local_026_plan(plan), "release.026_local_setup_approval_required")
    candidate = sources.scoped_path(root, plan["candidate"], ("build", "dist"))
    notice = plan["notices_and_sources"]
    notice_name = "YiChen-0.2.6-Notices-and-Sources.zip"
    need(isinstance(notice, dict) and set(notice) == media.ASSET_FIELDS and notice["name"] == notice_name
         and files.integer(notice["size_bytes"], files.MAX_ASSET) and sources.is_sha(notice["sha256"]),
         "release.026_notices_required")
    notice = {**notice, "path": sources.scoped_path(root, notice["path"], media.RELEASE_AREAS)}
    need(notice["path"].name == notice_name and not notice["path"].is_relative_to(candidate),
         "release.026_notices_required")
    review = plan["data_protection"]
    need(isinstance(review, dict) and set(review) == {"preserve_policy", "user_data_changes", "gate_receipt", "after_activation",
         "source_readers", "setup_rehearsal"} and review["preserve_policy"] == guard.POLICY
         and review["user_data_changes"] == [], "release.026_program_only_review_required")
    with ExitStack() as stack:
        files.verified_assets({notice_name: notice}, stack)
        # Retain full deployment checks including command runtime licensing.
        # signing=True here selects the stricter layout, not a signing operation.
        target, raw, models = archive._sealed_layout(candidate, signing=True, notices_and_sources=notice["path"])
        need(archive.setup_only(target), "release.026_local_setup_approval_required")
        archive.require_local_setup(target, models)
        binding, expanded = archive._program_binding(target, raw, models)
        need(canonical(binding) == canonical(plan["target"]), "release.026_candidate_pin_mismatch")
        trust = _sealed_bytes(candidate, target, guard.TRUST, 16 << 10)
        need(trust == files.read_metadata_bytes(root / "assets/maintenance/update.json", 16 << 10),
             "release.026_future_update_trust_mismatch")
        inputs = files.parse_json(_sealed_bytes(candidate, target, "release-source-inputs.json", 16 << 20))
        exe, volumes, whole_sha, compiled, descriptor = media.setup_inventory(
            plan["setup_receipt"], binding, models, local_expanded_size=expanded)
        need(not (exe["path"].is_relative_to(candidate) or candidate.is_relative_to(exe["path"].parent)),
             "release.installer_archive_overlaps_candidate")
        gate = sources.scoped_path(root, review["gate_receipt"], (".validation", "build"))
        # The native receipt lives inside the frozen project, not beside
        # the workspace-level approval plan. Never borrow another export.
        parts = candidate.relative_to(root).parts
        project = root
        if len(parts) >= 4 and parts[0].lower() == parts[2].lower() == "build":
            project = root / parts[0] / parts[1]
        need(gate.parent.parent == project / ".validation", "release.026_frozen_gate_workspace_mismatch")
        _setup_origin(project, candidate, target, binding, inputs, exe["path"], compiled)
        files.verified_assets({exe["name"]: exe}, stack)
        media.checked_setup_volumes(volumes, whole_sha, stack)
        native = guard.verify_gate(target, {**review, "manifest_sha256": binding["manifest_sha256"]},
                                   gate, inputs, compiled["maintenance_gate"], rolling=True)
        originals, contract, reviewed, delivery = sources.verify(root, review["source_readers"], target, binding["manifest_sha256"])
        setup_from = plan["setup_from"]
        need(delivery is None and sorted((identity for _, identity in originals), key=lambda row: row["version"]) == setup_from
             and reviewed == sorted(source["build_id"] for source in setup_from),
             "release.026_exact_q1_and_a25_sources_required")
        # Exact A25 remains required for the offline compatibility gate only.
        q1 = [source for source in originals if source[1] == setup_from[0]]
        rehearsals = rolling.verify(root, review["setup_rehearsal"], q1,
                                    sources.identity(target, binding["manifest_sha256"]), exe, descriptor)
        assets = [("setup_executable", exe), *(("setup_volume", v) for v in volumes), ("notices_and_sources", notice)]
        return {"schema_version": 1, "status": rolling.LOCAL_026_VERIFIED, "tag": plan["tag"],
                "plan_sha256": plan_sha256, "target": binding, "setup_from": setup_from,
                "setup_descriptor_sha256": descriptor,
                "local_assets": [{"role": role, **item, "path": item["path"].relative_to(root).as_posix()}
                                 for role, item in assets],
                "data_protection": {"contract_sha256": contract, "reviewed_codec_build_ids": reviewed,
                                    "after_activation": rolling.AFTER_ACTIVATION,
                                    "source_readers_sha256": review["source_readers"]["sha256"], **native, **rehearsals}}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--plan", type=Path, required=True)
    parser.add_argument("--plan-sha256", required=True)
    parser.add_argument("--report", type=Path, help="Write a new UTF-8 offline-verification.json alongside approved.json")
    args = parser.parse_args()
    try:
        need(os.name == "nt", "release.026_local_ntfs_required")
        if args.report is not None:
            output = sources.scoped_path(files.ROOT, args.report, (".validation",))
            approval = sources.scoped_path(files.ROOT, args.plan, (".validation",))
            need(output == approval.with_name("offline-verification.json") and not output.exists(),
                 "release.026_fresh_verification_report_required")
        report = verify_local(args.plan, args.plan_sha256)
        if args.report is not None:
            write_new_json(output, report)
    except ValueError as error:
        parser.exit(2, f"Local Setup verification stopped: {error}\n")
    except (OSError, KeyError, TypeError, AttributeError, StopIteration):
        parser.exit(2, "Local Setup verification stopped: invalid or unreadable evidence.\n")
    print(json.dumps(report, ensure_ascii=True, indent=2))


if __name__ == "__main__":
    main()
