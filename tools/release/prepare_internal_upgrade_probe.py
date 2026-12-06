"""Make one non-distributable same-code successor from a sealed internal baseline."""
from __future__ import annotations

import argparse
import os
from pathlib import Path
import subprocess
from datetime import datetime, timezone

from release_source_inputs import digest_file, read_json, write_new_json
from verify_internal_release_fresh import owned, run_step


def execute(baseline: Path, target: Path, evidence: Path):
    baseline, target, evidence = owned(baseline, "build"), owned(target, "build"), owned(evidence, ".validation")
    original = read_json(baseline / "yichen-release-manifest.json")
    if (original.get("package_profile"), original.get("release_channel"), original.get("release_role")) != ("internal", "internal", "baseline"):
        raise ValueError("release.internal_baseline_required")
    if original["activation"]["validated_from_build_ids"] or target.exists() or evidence.exists():
        raise ValueError("release.probe_requires_create_only_baseline")
    evidence.mkdir()
    run_step(evidence, "copy-pure-baseline", [str(baseline / "runtime/maintenance/yichen-updater.exe"),
        "install-fresh", "--source-root", str(baseline), "--target-root", str(target)], {0})
    path = target / "yichen-release-manifest.json"
    manifest = read_json(path)
    manifest["release_role"] = "upgrade_probe"
    # This is a new private copy. The original baseline and its seal are never edited.
    with path.open("w", encoding="utf-8", newline="\n") as stream:
        import json
        json.dump(manifest, stream, ensure_ascii=True, indent=2)
        stream.write("\n")
    environment = os.environ.copy()
    startup_protocol = original.get("activation", {}).get("startup_protocol", 1)
    if type(startup_protocol) is not int or startup_protocol not in (1, 2):
        raise ValueError("unsupported startup protocol")
    environment["YICHEN_RELEASE_STARTUP_PROTOCOL"] = str(startup_protocol)
    environment["YICHEN_RELEASE_VALIDATED_FROM_BUILD_IDS"] = original["build_id"]
    environment["YICHEN_RELEASE_BUILT_AT_UTC"] = datetime.now(timezone.utc).isoformat()
    environment["YICHEN_RELEASE_SOURCE_REVISION"] = original.get("source_revision", "")
    subprocess.run([str(target / "runtime/maintenance/yichen-updater.exe"), "seal", str(target)],
        env=environment, check=True, stdin=subprocess.DEVNULL)
    probe = read_json(path)
    if probe["activation"]["validated_from_build_ids"] != [original["build_id"]] or probe["build_id"] == original["build_id"]:
        raise ValueError("release.probe_binding_invalid")
    write_new_json(evidence / "receipt.json", {"schema_version": 1, "kind": "internal_same_code_upgrade_probe",
        "baseline_build_id": original["build_id"], "probe_build_id": probe["build_id"],
        "manifest_sha256": digest_file(path), "candidate": str(target), "user_release": False,
        "baseline_application_version": original["version"], "probe_application_version": probe["version"],
        "code_payload_changed": original["program_files"] != probe["program_files"],
        "application_version_transition_validated": False,
        "new_source_compilation_claimed": False, "purpose": "actual same-schema program transaction acceptance only"})
    print(probe["build_id"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--target", type=Path, required=True)
    parser.add_argument("--evidence-root", type=Path, required=True)
    parser.add_argument("--execute", action="store_true", required=True)
    args = parser.parse_args()
    execute(args.baseline, args.target, args.evidence_root)


if __name__ == "__main__":
    main()
