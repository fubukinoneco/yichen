"""Verify a reviewed public Windows release locally; emit an upload allowlist, never upload."""
from __future__ import annotations

import argparse
from contextlib import ExitStack, contextmanager
import hashlib
import importlib
import json
import os
from pathlib import Path
import re
import sys
from unicodedata import category

if __name__ == "__main__":
    script = Path(__file__).resolve()
    sys.path[:0] = [str(script.parent), str(script.parents[2])]

from release_archive_io import open_asset
import release_data_guard
import release_rolling_upgrade
import release_upgrade_sources
from verify_internal_maintenance import verify_compiled_gate

publisher = importlib.import_module("publish-private-github-release")
archive = importlib.import_module("prepare-signed-update")
require, sha, integer = publisher.require, publisher.sha, publisher.integer
PLAN_FIELDS = {
    "schema_version", "kind", "repository", "repository_id", "tag", "source_commit", "title", "notes",
    "build_id", "manifest_sha256", "dependency_lock_sha256", "source_build_ids", "source_manifest_sha256", "assets",
}
PUBLIC_FIELDS = {"setup_receipt", "notices_and_sources", "data_protection"}
ASSET_FIELDS = {"name", "path", "size_bytes", "sha256"}
RELEASE_AREAS = ("build", "dist", ".validation")


def release_path(value, areas=RELEASE_AREAS):
    path = Path(os.path.abspath(publisher.ROOT / value))
    relative = path.relative_to(publisher.ROOT) if path.is_relative_to(publisher.ROOT) else Path()
    require(len(relative.parts) >= 2 and relative.parts[0] in areas
            and not any(":" in part for part in relative.parts), "file is outside the reviewed release directories")
    return publisher.plain_path(path)


def archive_parts(program):
    invalid = "invalid program archive binding"
    require(isinstance(program, dict) and set(program) == {"name", "format", "parts", "size_bytes", "sha256", "expanded_size_bytes"}
            and program["name"] == "program.zip" and program["format"] in ("zip", "7zip_split_zip")
            and integer(program["size_bytes"], 128 * 1024**3) and integer(program["expanded_size_bytes"], 256 * 1024**3)
            and sha(program["sha256"]), invalid)
    parts = program["parts"]
    split = program["format"] == "7zip_split_zip"
    require(isinstance(parts, list) and 1 <= len(parts) <= 100 and split == (len(parts) > 1), invalid)
    for n, part in enumerate(parts, 1):
        name = f"program.zip.{n:03}" if split else "program.zip"
        require(isinstance(part, dict) and set(part) == {"name", "size_bytes", "sha256"} and part["name"] == name
                and integer(part["size_bytes"], publisher.MAX_ASSET) and sha(part["sha256"]), invalid)
    require(sum(part["size_bytes"] for part in parts) == program["size_bytes"]
            and (split or parts[0]["sha256"] == program["sha256"]), invalid)
    return parts


def signed_framework_parts(note):
    # A valid signature is not enough if the deployed updater cannot deserialize the note.
    require(set(note) == {
        "schema_version", "platform", "version", "build_id", "supported_sources", "source_manifest_sha256", "notice",
        "known_risks", "preserve_policy", "user_data_changes", "official_provider_ids", "dependency_lock_sha256",
        "manifest_sha256", "program",
    } and type(note["schema_version"]) is int and note["preserve_policy"] == "all_user_data_and_external_dependencies",
            "the signed update note differs from the deployed updater's schema")

    def bounded(text, limit):
        return isinstance(text, str) and len(text.encode("utf-8")) <= limit and "\0" not in text

    risks, changes, ids = (note[key] for key in ("known_risks", "user_data_changes", "official_provider_ids"))
    require(bounded(note["notice"], 32768) and note["notice"]
            and isinstance(risks, list) and len(risks) <= 32 and all(bounded(row, 4096) for row in risks)
            and isinstance(changes, list) and len(changes) <= 32 and all(bounded(row, 4096) and row.strip()
                and all(ch in "\n\r\t" or category(ch) != "Cc" for ch in row) for row in changes)
            and isinstance(ids, list) and len(ids) <= 64 and all(isinstance(row, str) and len(row) <= 128
                and re.fullmatch(r"(?:beichen|yichen)(?:\.[a-z][a-z0-9_]*)+", row) for row in ids)
            and len(set(ids)) == len(ids) and set(archive.OFFICIAL_IDS) <= set(ids),
            "the signed update note contains unsupported notice metadata")
    return archive_parts(note["program"])


def setup_inventory(ref, note, model_rows, *, local_expanded_size=None):
    require(isinstance(ref, dict) and set(ref) == {"path", "sha256"} and sha(ref["sha256"]),
            "the compiled Setup receipt and its reviewed digest are required")
    receipt = release_path(ref["path"], ("build", "dist"))
    version = note["version"]
    require(receipt.name in {f"YiChen-{version}-Setup.exe.json", f"YiChen-{version}-Internal-Test-Setup.exe.json"},
            "the compiled receipt must sit beside the original versioned Setup executable")
    executable = receipt.with_suffix("")
    compiled = publisher.read_file(receipt, 1024 * 1024, ref["sha256"])
    target = {key: note[key] for key in ("version", "build_id", "manifest_sha256", "dependency_lock_sha256")}
    binding = compiled["program_archive"]
    require(type(compiled["schema_version"]) is int and compiled["schema_version"] == 2
            and compiled["status"] == "compiled_not_runtime_accepted" and compiled["package_profile"] == "internal"
            and compiled["version"] == version and compiled["build_id"] == target["build_id"]
            and compiled["startup_protocol"] == 2 and compiled["human_install_payload_directory"] == "payload"
            and compiled["verified_program_archive_v1"] is True and compiled["repair_same_build_v1"] is True
            and (version == "0.2.5" or compiled.get("installer_pending_setup_recovery_v1") is True)
            and Path(compiled["output"]) == executable and integer(compiled["length"], publisher.MAX_ASSET)
            and sha(compiled["sha256"]) and isinstance(binding, dict)
            and type(binding.get("schema_version")) is int and binding["schema_version"] == 2
            and binding.get("status") == "sealed_catalog_layout_admitted" and Path(binding["archive_root"]) == receipt.parent
            and sha(binding["descriptor_sha256"]) and all(binding.get(key) == value for key, value in target.items()),
            "the compiled Setup does not bind the signed target or original volume directory")
    verify_compiled_gate(compiled.get("maintenance_gate"), build_id=target["build_id"],
                         manifest_sha256=target["manifest_sha256"])
    descriptor = publisher.read_file(receipt.parent / archive.INSTALLER_DESCRIPTOR, archive.MAX_DESCRIPTOR_BYTES,
                                     binding["descriptor_sha256"])
    program = binding["program"]
    require(type(descriptor.get("schema_version")) is int and descriptor == {
        "schema_version": 1, "kind": archive.INSTALLER_KIND, **target, "program": program,
    }, "the full Setup archive descriptor differs from the compiled receipt")
    proof = publisher.parse_json(publisher.read_metadata_bytes(receipt.parent / archive.ARCHIVE_VERIFICATION, 4096))
    require(type(proof.get("schema_version")) is int and proof == {
        "schema_version": 1, "kind": "whole_program_archive_matches_seal", "descriptor_sha256": binding["descriptor_sha256"],
    }, "the full Setup archive is missing its verified seal binding")
    parts = archive_parts(program)
    if local_expanded_size is not None:
        require(archive.setup_only(note) and model_rows and program["expanded_size_bytes"] == local_expanded_size,
                "the local Setup must match the complete sealed program and models")
        archive.reject_online_controls(receipt.parent)
    else:
        online = note["program"]
        require(model_rows and program["expanded_size_bytes"] == online["expanded_size_bytes"] + sum(row["size_bytes"] for row in model_rows)
                and program["sha256"] != online["sha256"], "the Setup must use the full archive, not the online framework ZIP")
    require({p.name for p in receipt.parent.glob("program.zip*")} == {part["name"] for part in parts},
            "the Setup directory does not contain the exact full volume set")
    exe = {"name": executable.name, "path": executable, "size_bytes": compiled["length"], "sha256": compiled["sha256"]}
    return (exe, [{**part, "path": receipt.parent / part["name"]} for part in parts], program["sha256"],
            compiled, binding["descriptor_sha256"])


def checked_setup_volumes(volumes, expected_sha256, stack):
    combined = hashlib.sha256()
    files = {}
    for row in volumes:
        path = publisher.plain_path(row["path"])
        stream = stack.enter_context(open_asset(path))
        require(archive._hash_volume(path, stream, combined) == {key: value for key, value in row.items() if key != "path"},
                "the full Setup volume differs from its compiled descriptor")
        files[row["name"]] = stream
    require(combined.hexdigest() == expected_sha256, "the full Setup archive digest differs from the compiled descriptor")
    return files


def range_sample(rows, assets, files):
    candidates = (row for row in rows.values() if 0 < row["size_bytes"] <= 65536
                  and row["size_bytes"] < assets[row["asset"]]["size_bytes"])
    sample = max(candidates, key=lambda row: (row["offset"] > 0, row["size_bytes"]), default=None)
    require(sample is not None, "no bounded signed extent for anonymous GitHub Range verification")
    publisher.read_delta_extent(files, sample, 65536)
    name, start, count = sample["asset"], sample["offset"], sample["size_bytes"]
    end, total = start + count - 1, assets[name]["size_bytes"]
    return {"name": name, "range": f"bytes={start}-{end}", "expected_content_range": f"bytes {start}-{end}/{total}",
            "expected_status": 206, "size_bytes": count, "sha256": sample["sha256"]}


def _public_latest(pin, online, target_version, delivery):
    """The most recent public release need not be the installed source program."""
    error = "an independently reviewed latest public release, tag and commit are required"
    require(isinstance(pin, dict) and set(pin) == {"release_id", "tag", "source_commit"}
            and integer(pin["release_id"], 2**53 - 1)
            and isinstance(pin["tag"], str) and len(pin["tag"]) <= 40 and publisher.APPLICATION_TAG.fullmatch(pin["tag"])
            and isinstance(pin["source_commit"], str) and re.fullmatch("[0-9a-f]{40}", pin["source_commit"]), error)
    require(delivery is not None and delivery.identity == online and delivery.latest == pin
            and tuple(map(int, online["version"].split("."))) < tuple(map(int, target_version.split("."))),
            release_rolling_upgrade.DELIVERY)
    return pin


@contextmanager
def verified_release(plan_path, plan_sha256, minisign, minisign_sha256):
    """Keep the very same verified handles open through any separately authorized upload."""
    require(sha(plan_sha256), "the reviewed public plan digest is required")
    _, plan = release_upgrade_sources.public_plan(publisher.ROOT, {"path": plan_path, "sha256": plan_sha256})
    require(isinstance(plan, dict) and type(plan.get("schema_version")) is int,
            "a public successor plan must bind one exact online predecessor")
    legacy = plan["schema_version"] == 2
    fields = PLAN_FIELDS | PUBLIC_FIELDS | ({"source_manifest"} if legacy else {"expected_latest_public"})
    require(set(plan) == fields and plan["schema_version"] in {2, 4}
            and plan["kind"] == "application" and publisher.APPLICATION_TAG.fullmatch(plan["tag"])
            and (plan["tag"] == "v0.2.5" if legacy else tuple(map(int, plan["tag"][1:].split("."))) > (0, 2, 5))
            and isinstance(plan["source_build_ids"], list) and len(plan["source_build_ids"]) == 1
            and sha(plan["source_manifest_sha256"]), "a public successor plan requires one exact online predecessor and current evidence schema")
    require(plan["tag"] != "v0.2.6", "release.026_local_setup_only")
    for row in plan["assets"]:
        release_path(row["path"])
    machine_plan, machine = publisher.validate_release_plan({**{key: plan[key] for key in PLAN_FIELDS}, "schema_version": 2})
    notice = plan["notices_and_sources"]
    notice_name = f"YiChen-{plan['tag'][1:]}-Notices-and-Sources.zip"
    require(isinstance(notice, dict) and set(notice) == ASSET_FIELDS and notice["name"] == notice_name
            and integer(notice["size_bytes"], publisher.MAX_ASSET) and sha(notice["sha256"]),
            "the reviewed target-version Notices-and-Sources asset is required")
    notice = {**notice, "path": release_path(notice["path"])}
    require(notice["path"].name == notice_name, "the Notices-and-Sources file must keep its reviewed name")

    with ExitStack() as stack:
        files = publisher.verified_assets({**machine, notice_name: notice}, stack)
        note, target, rows, models = publisher.verify_delta_for_stage(
            machine_plan, machine, files, minisign, minisign_sha256, notices_and_sources=notice["path"])
        framework_parts = signed_framework_parts(note)
        exe, volumes, full_sha256, compiled, descriptor_sha = setup_inventory(plan["setup_receipt"], note, models)
        compiled_gate = compiled["maintenance_gate"]
        guard = plan["data_protection"]
        inputs = publisher.parse_json(publisher.read_delta_extent(files, rows.get("release-source-inputs.json"), 16 << 20))
        if legacy:
            source = release_path(plan["source_manifest"])
            raw = archive.read_bounded(source, archive.MAX_MANIFEST_BYTES)
            _, digest = archive._bind_online_source(raw, target, plan["source_build_ids"])
            require(digest == plan["source_manifest_sha256"],
                    "the original predecessor manifest differs from the signed source digest")
            previous = publisher.parse_json(raw)
            require(isinstance(guard, dict) and set(guard) == {"gate_receipt", "forward_edge", "forward_edge_sha256"}
                    and sha(guard["forward_edge_sha256"]), "a bound previous-reader check and maintenance gate are required")
            edge = publisher.read_file(release_path(guard["forward_edge"]), 16384, guard["forward_edge_sha256"])
            protection = release_data_guard.verify(previous, target, note, edge, release_path(guard["gate_receipt"]),
                                                   inputs, compiled_gate)
            predecessor = "v" + previous["version"]
        else:
            require(isinstance(guard, dict) and set(guard) == {"gate_receipt", "source_readers", "setup_rehearsal"},
                    "bound per-source readers, native and real Setup rehearsals are required")
            sources, contract, reviewed_hashes, delivery = release_upgrade_sources.verify(
                publisher.ROOT, guard["source_readers"], target, note["manifest_sha256"])
            online = next((entry for _, entry in sources if entry["build_id"] == plan["source_build_ids"][0]), None)
            require(online is not None and online["manifest_sha256"] == plan["source_manifest_sha256"],
                    "the original predecessor manifest differs from the signed source digest")
            predecessor = _public_latest(plan["expected_latest_public"], online, target["version"], delivery)
            native = release_data_guard.verify_gate(target, note, release_path(guard["gate_receipt"]),
                                                    inputs, compiled_gate, rolling=True)
            rehearsal = release_rolling_upgrade.verify(
                publisher.ROOT, guard["setup_rehearsal"], sources,
                release_upgrade_sources.identity(target, note["manifest_sha256"]), exe, descriptor_sha, delivery=delivery)
            protection = {"scope": ("program_only_reviewed_forward_codec" if reviewed_hashes else "program_only_same_contract"),
                          "contract_sha256": contract, "setup_from": [entry for _, entry in sources],
                          "source_readers_sha256": guard["source_readers"]["sha256"],
                          "reviewed_codec_build_ids": reviewed_hashes, **native, **rehearsal}
        upload = {name: ("update_control" if name in publisher.MACHINE_CONTROLS | publisher.DELTA_CONTROLS else "delta_volume", row)
                  for name, row in sorted(machine.items())}
        additions = [("setup_executable", exe), *(("setup_volume", row) for row in volumes), ("notices_and_sources", notice)]
        names = [*upload, *(row["name"] for _, row in additions)]
        require(len(names) <= 128 and len(set(name.casefold() for name in names)) == len(names),
                "the public Release asset names collide or exceed the client's asset limit")
        files.update(publisher.verified_assets({exe["name"]: exe}, stack))
        files.update(checked_setup_volumes(volumes, full_sha256, stack))
        upload.update({row["name"]: (role, row) for role, row in additions})
        sample = range_sample(rows, machine, files)
        require(files.keys() == upload.keys(), "verified upload handles differ from the allowlist")
        for stream in files.values():
            stream.seek(0)
        report = _report(plan, plan_sha256, note, machine, upload, framework_parts, sample)
        if not legacy:
            report["expected_latest_public"] = predecessor
            report["machine_history"] = delivery.machine_history
        report["data_protection"] = protection
        yield report, plan, predecessor, {name: row for name, (_, row) in upload.items()}, files


def verify_local(plan_path, plan_sha256, minisign, minisign_sha256):
    with verified_release(plan_path, plan_sha256, minisign, minisign_sha256) as release:
        return release[0]


def _report(plan, plan_sha256, note, machine, upload, framework_parts, sample):
    return {
        "schema_version": 1, "status": "local_public_release_assets_verified_not_uploaded", "plan_sha256": plan_sha256,
        **{key: plan[key] for key in ("repository", "repository_id", "tag", "source_commit", "title", "notes")},
        "target": {key: note[key] for key in ("version", "build_id", "manifest_sha256", "dependency_lock_sha256")},
        "online_from": {"build_id": plan["source_build_ids"][0], "manifest_sha256": plan["source_manifest_sha256"]},
        "signed_offer_id": hashlib.sha256(bytes.fromhex(machine["update.json"]["sha256"])
                                           + bytes.fromhex(machine["update-delta.json"]["sha256"])).hexdigest(),
        "upload_assets": [{"role": role, **row, "path": row["path"].relative_to(publisher.ROOT).as_posix()}
                          for role, row in upload.values()],
        "never_upload_online_framework_zip_parts": framework_parts,
        "anonymous_range_sample": sample,
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--plan", type=Path, required=True)
    parser.add_argument("--plan-sha256", required=True)
    parser.add_argument("--minisign", type=Path, required=True, help="Reviewed local Minisign executable; verify only")
    parser.add_argument("--minisign-sha256", required=True)
    args = parser.parse_args(argv)
    try:
        require(os.name == "nt", "public release verification requires Windows pinned file handles")
        result = verify_local(args.plan, args.plan_sha256, args.minisign, args.minisign_sha256)
    except ValueError as error:
        parser.exit(2, f"Public release verification stopped: {error}\n")
    except (OSError, KeyError, TypeError, AttributeError):
        parser.exit(2, "Public release verification stopped: invalid or unreadable local evidence.\n")
    print(json.dumps(result, ensure_ascii=True, indent=2))


if __name__ == "__main__":
    main()
