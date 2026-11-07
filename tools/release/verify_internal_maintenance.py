"""Run the bounded real-filesystem maintenance acceptance without an App or user Data."""
from __future__ import annotations

import argparse
from pathlib import Path

from release_source_inputs import digest_file, write_new_json
from verify_internal_release_fresh import owned, run_step


REQUIRED = ["internal_baseline_is_fresh_only_and_exact_probe_preserves_nonempty_owner_material",
            "internal_release_rejects_test_sources_probe_sources_and_schema_changes_even_if_allowlisted",
            "internal_interrupted_activation_recovers_the_previous_pointer_without_restoring_or_erasing_data"]


def execute(evidence: Path):
    evidence = owned(evidence, ".validation")
    evidence.mkdir()
    report = {"schema_version": 1, "kind": "internal_maintenance_synthetic_gate", "status": "running",
              "required_tests": REQUIRED, "real_user_data_opened": False, "application_starts": 0,
              "boundary": "Real isolated Windows files/security/backup/pointer/recovery; inert owner payload, not authenticated owner readback."}
    try:
        report["process"] = run_step(evidence, "maintenance-contracts",
            ["cargo", "test", "-p", "yichen-maintenance", "--lib", "--locked", "--offline", "internal_", "--", "--nocapture"], {0})
        output = evidence / "maintenance-contracts.stdout.log"
        text = output.read_text(encoding="utf-8")
        if not all(f"::{name} ... ok" in text for name in REQUIRED) or "0 passed" in text:
            raise ValueError("release.required_native_tests_not_executed")
        report["stdout_sha256"] = digest_file(output)
        report["status"] = "passed"
    finally:
        if report["status"] != "passed":
            report["status"] = "HOLD_failed_or_unknown_no_replay"
        write_new_json(evidence / "receipt.json", report)
    print(report["status"])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--evidence-root", type=Path, required=True)
    parser.add_argument("--execute", action="store_true", required=True)
    args = parser.parse_args()
    execute(args.evidence_root)
