"""Publish accepted internal EXEs using the shared exact-source owner-transition gate, without signing claims."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import uuid
import wave

from release_source_inputs import ROOT, digest_file, plain, read_json, write_new_json
from verify_internal_maintenance import REQUIRED
from verify_internal_release_fresh import temporary_root, read_installer_diagnostic
from installer_cpu_companion import SUFFIX, companion_binding
from release_provenance import validate_compiled_packaging


LIMITS = {
    "initial_installation": "fresh_only_no_previous_test_data",
    "validated_update_scope": "same_application_version_same_schema_exact_build_program_transaction",
    "code_payload_changed": False,
    "future_application_version_upgrade_validated": False,
    "cross_schema_migration_delivered": False,
    "publisher_signature_claimed": False,
    "downgrade_after_business_writes_promised": False,
    "data_structure_change_requires_notice_conversion_and_target_version_validation": True,
}
MANAGED_KIND = "internal_release_managed_notebook_update"
MANAGED_BASE = "c35615da9dfb2055ee94f7a24f94f3ed09345c1f2b05c1a3cad753930cdb9730"
MANAGED_SOURCE = "f402a63ede9a9832020692912bdd34073e6fcd06e00096a83f6103d254466bb8"
MANAGED_SOURCE_MANIFEST = "3d7a708d712a43f8368c753188fa55ccfdf3c7c9ed44f83ef3d939c052711fea"
COMPOSITE_KIND = "internal_release_managed_late_terminal_settlement"
COMPOSITE_TARGET = "d5a7768eb80e1409a0f67dd74fdaec5e9dc094e71ce88222a78a8e76e1eece73"
COMPOSITE_WORKER = "78c12100f1b7d4f99a55815554c593eef6e150ff71c3916380be9b477615c4c9"
KNOWN_CPU_TIMEOUT_SHA = "1fcb06015dcada16887d93c6c0f72f42420e82f04f04b85fe6445e1e560e6fe3"
KNOWN_CPU_TIMEOUT_EXIT_SHA = "1d05609c6c192f9d4a56d06ab5419bbf82542cf0a4de89ee7d5fda46dd6a135a"


def need(condition, code):
    if not condition:
        raise ValueError(code)


def exit_ok(value):
    return isinstance(value, dict) and ((type(value.get("code")) is int and value["code"] == 0 and value.get("signal") is None)
        or (value.get("status") == "exited" and type(value.get("natural_exit_code")) is int and value["natural_exit_code"] == 0))


def validate_owner_transition(source, target, journal, update, source_manifest_sha256):
    old, new = source.get("maintenance"), target.get("maintenance")
    need(isinstance(old, dict) and isinstance(new, dict)
         and {key: value for key, value in old.items() if key != "persistent_owner_catalog"}
             == {key: value for key, value in new.items() if key != "persistent_owner_catalog"},
         "release.exact_source_same_contract_required")
    bundled_node = ROOT / "var/build-tools/node-v24.22.1-win-x64/node.exe"
    node = str(bundled_node) if bundled_node.is_file() else shutil.which("node")
    need(node is not None, "release.owner_transition_node_unavailable")
    # Reuse the verifier's pinned classifier and conditional receipt gate, not a second compatibility allowlist.
    script = """const {readFileSync} = await import('node:fs');
const {classifyOwnerCatalogTransition, validateProgramOnlyValidation} = await import(process.argv[1]);
const value = JSON.parse(readFileSync(0, 'utf8'));
const transition = classifyOwnerCatalogTransition(value.previous, value.target, value.identity);
validateProgramOnlyValidation(value.journal, {...value.expected, ownerCatalogTransition: transition});
process.stdout.write(JSON.stringify(transition));"""
    completed = subprocess.run([node, "--input-type=module", "-e", script,
        (ROOT / "tools/release/verify-internal-release-update.mjs").as_uri()], cwd=ROOT,
        input=json.dumps({"previous": old.get("persistent_owner_catalog"), "target": new.get("persistent_owner_catalog"),
            "identity": {"sourceBuildId": source.get("build_id"), "sourceManifestSha256": source_manifest_sha256},
            "expected": {"baselineBuildId": source.get("build_id"), "baselineManifestSha256": source_manifest_sha256},
            "journal": journal}), capture_output=True, text=True, encoding="utf-8", check=False, timeout=30)
    need(completed.returncode == 0, "release.exact_source_owner_transition_required")
    transition = json.loads(completed.stdout)
    catalog = update.get("persistent_catalog", {})
    need(catalog.get("transition_scope") == transition
         and catalog.get("source_target_equal") is (transition == "same_contract"),
         "release.owner_transition_report_mismatch")
    return transition


def _managed_declaration_limitations(source_catalog):
    return {
        "validated_update_scope": "exact_reviewed_managed_state_declaration_program_transaction",
        "persistent_owner_catalog_transition": "managed_20261106_external_state_declaration",
        "owner_contracts_unchanged": False,
        "data_migration_performed": False,
        "source_catalog_sha256": hashlib.sha256(json.dumps(source_catalog, sort_keys=True,
            separators=(",", ":"), ensure_ascii=False).encode("utf-8")).hexdigest(),
        "reviewed_added_owner": "yichen.maintenance",
        "reviewed_external_root": "MANAGED_INSTALLATION",
        "reviewed_memory_only_source_bindings": ["s0189", "s0247"],
        "external_state_data_backup_claimed": False,
        "os_token_backup_claimed": False,
        "external_dependencies_inference_verified": False,
        "admission_scope": "exact_reviewed_a08_or_t13_source_and_fixed_declaration_delta_not_a_future_or_new_install_policy",
    }


def validate_fresh_report(fresh, build, installer_sha256=None):
    expected_steps = [("fresh-install", 0), ("existing-target-refusal", 2), ("installed-inventory", 0)]
    if fresh.get("cpu_data_companion") is not None:
        expected_steps.append(("cpu-required-files", 0))
        ready = fresh.get("cpu_dependency_readiness", {})
        need(ready.get("core_ready") is True and ready.get("cpu_sovits_required_files_ready") is True
             and ready.get("internal_user_assets_local_only_approved") is True
             and ready.get("public_redistribution_approved") is False and ready.get("model_inference_tested") is False,
             "release.cpu_required_files_evidence_required")
    need(fresh.get("kind") == "internal_release_fresh_acceptance" and fresh.get("status") == "passed"
         and fresh.get("build_id") == build
         and (installer_sha256 is None or fresh.get("installer_sha256") == installer_sha256)
         and [(row.get("name"), row.get("natural_exit_code")) for row in fresh.get("steps", [])]
            == expected_steps
         and all(type(row.get("natural_exit_code")) is int for row in fresh.get("steps", []))
         and fresh.get("application_starts") == 0 and fresh.get("old_data_inherited") is False,
         "release.actual_fresh_evidence_required")


def _committed_owner_subphases(original, supplement, *, split=False):
    need(original.get("status") == "HOLD_failed_or_unknown_no_replay"
         and original.get("stage") == "probe_login_and_readback_attempted"
         and original.get("failure") == {"code": "internal_update.owner_hook_failed", "owner_code": "owner_readback.after_failed_no_replay"}
         and original.get("commit", {}).get("outcome") == "committed"
         and original.get("commit", {}).get("phase") == "activated_without_data_migration"
         and original.get("counters", {}).get("original_update_attempts") == 1,
         "release.supplement_original_committed_hold_required")
    need(supplement.get("schema_version") == 1 and type(supplement["schema_version"]) is int
         and supplement.get("kind") == "internal_release_committed_acceptance_supplement"
         and (supplement.get("status") == "HOLD_failed_or_unknown_no_replay" and supplement.get("stage") == "installed_cpu_speech"
              if split else supplement.get("status") == "passed" and supplement.get("stage") == "completed")
         and supplement.get("original_hold_unchanged") is True
         and supplement.get("counters") == {"installer_starts": 0, "identity_creates": 0, "seed_replays": 0,
             "business_retries": 0, "new_readback_tasks": 1}
         and all(type(value) is int for value in supplement["counters"].values()), "release.committed_supplement_contract_invalid")
    claim = supplement.get("continuation_claim", {})
    need(set(claim) == {"path", "sha256"} and isinstance(claim.get("path"), str)
         and re.fullmatch("[0-9a-f]{64}", str(claim.get("sha256"))), "release.supplement_single_attempt_claim_required")
    binding = supplement.get("original_binding", {})
    need(set(binding) == {"validated", "original_receipt", "source_build_id", "candidate_build_id", "installer_sha256",
                          "session_id", "target_process", "data_root"}
         and binding["validated"] is True and binding["source_build_id"] == original["seals"]["baseline_build"]
         and binding["candidate_build_id"] == original["seals"]["candidate_build"]
         and binding["installer_sha256"] == original["seals"]["installer_sha256"]
         and binding["session_id"] == original["commit"]["session_id"]
         and binding["target_process"] == original.get("updated_process")
         and ordinary(Path(binding["data_root"])) == ordinary(Path(original["data"])), "release.supplement_binding_mismatch")
    preservation = supplement.get("readonly_preservation", {})
    missing_epoch = {"retained": False, "compared": False}
    need(preservation.get("kind") == "committed_owner_readonly_preservation" and preservation.get("status") == "passed"
         and preservation.get("business_mutations") == 0 and preservation.get("original_binding") == binding
         and preservation.get("all_original_public_configuration_compared_before_test_changes") is True
         and preservation.get("original_notebook_auth_epoch") == missing_epoch, "release.supplement_preservation_required")
    after = supplement.get("owner_readback", {}).get("after", {})
    continuation = after.get("continuation", {})
    changes = after.get("explicit_test_configuration_changes", {})
    need(after.get("status") == "passed" and after.get("state") == "readback_completed"
         and after.get("scope") == "committed_transaction_independent_post_hold_acceptance"
         and after.get("original_notebook_auth_epoch") == missing_epoch
         and after.get("saved_user_configuration", {}).get("comparison_completed_before_explicit_test_configuration_changes") is True
         and after.get("conversation", {}).get("acknowledged") is True
         and after["conversation"].get("request_id") != original["owner_readback"]["before"]["conversation"]["request_id"]
         and after.get("registered_catalog") == original["owner_readback"]["before"]["registered_catalog"]
         and after.get("candidate_files") == original["owner_readback"]["before"]["candidate_files"]
         and continuation == {"original_binding": binding, "original_hold_unchanged": True, "original_seed_replayed": False,
             "original_installer_replayed": False, "new_readback_tasks": 1, "original_provider_reused": False}
         and len(after.get("local_provider_audit", [])) == 5
         and all(row.get("phase") == "readback" and row.get("step") == index
                 for index, row in enumerate(after["local_provider_audit"])), "release.supplement_new_readback_required")
    need(changes.get("original_values_verified_before_changes") is True
         and changes.get("original_channel_changed_fields") == ["enabled"] and changes.get("original_channel_enabled") is False
         and changes.get("original_private_key_read") is False and changes.get("original_private_key_replaced") is False
         and re.fullmatch(r"internal_owner_supplement_[0-9a-f]{24}", changes.get("new_channel_id", ""))
         and changes.get("new_independent_loopback_provider") is True and changes.get("original_provider_reused") is False
         and changes.get("role_changes") == ["primary_chat"], "release.supplement_test_changes_invalid")
    identity = after.get("native_persistent_owners", {}).get("normal_identity", {})
    previous_identity = original["owner_readback"]["before"].get("native_persistent_owners", {}).get("normal_identity", {})
    need(all(isinstance(identity.get(key), str) and identity[key] and identity[key] == previous_identity.get(key)
             for key in ("person_id", "device_id", "workspace_id"))
         and identity.get("process") == binding["target_process"] and identity.get("build_id") == binding["candidate_build_id"],
         "release.supplement_original_identity_changed")
    return binding, after, identity


def committed_supplement_view(original, supplement):
    """A typed combination, not a rewritten or implicitly successful original receipt."""
    binding, after, identity = _committed_owner_subphases(original, supplement)
    cpu = supplement.get("installed_cpu_speech", {})
    worker = cpu.get("worker_process", {})
    expected_python = ordinary(Path(original["updated_process"]["executable"]).parent /
        "runtime/beichen-sidecar/_internal/runtime/gpt-sovits-minimal/python-runtime/python.exe")
    need(cpu.get("kind") == "installed_owner_cpu_speech_acceptance" and cpu.get("status") == "passed" and cpu.get("enabled") is True
         and len(cpu.get("attempts", [])) == 2 and all(row.get("status") == "passed" for row in cpu["attempts"])
         and cpu.get("automatic_retries") == 0 and cpu.get("prewarm_calls") == 0
         and cpu.get("owner") == {key: identity.get(key) for key in ("person_id", "device_id", "workspace_id")}
         and worker.get("status") == "verified_installed_interpreter" and worker.get("observation_attempts") == 1
         and ordinary(Path(worker.get("expected_executable", ""))) == expected_python
         and ordinary(Path(worker.get("observed", {}).get("executable", ""))) == expected_python
         and worker.get("public_worker_pids") == [worker.get("observed", {}).get("pid")] * 2
         and type(worker.get("observed", {}).get("pid")) is int and 0 < worker["observed"]["pid"] <= 2**53 - 1
         and re.fullmatch("[1-9][0-9]*", str(worker["observed"].get("creation_ticks_utc", "")))
         and supplement.get("verifier_resource_cleanup", {}).get("status") == "closed" and supplement.get("cdp_disconnected") is True,
         "release.supplement_cpu_or_cleanup_required")
    output = supplement.get("installer_output_completion", {})
    need(exit_ok(supplement.get("probe_natural_exit"))
         and exit_ok(supplement.get("original_installer_natural_exit"))
         and supplement.get("probe_exit_acknowledgement") == {"kind": "acknowledged", "accepted": True}
         and output.get("complete") is True and output.get("timed_out") is False and output.get("missing_facts") == []
         and exit_ok(output.get("child_exit")) and exit_ok(output.get("child_close"))
         and all(all(output.get(lane, {}).get(key) is True for key in
                     ("readable_present", "readable_end", "readable_close", "writer_present", "writer_finish", "writer_close"))
                 and output[lane].get("readable_error") is None and output[lane].get("writer_error") is None
                 for lane in ("stdout", "stderr")),
         "release.supplement_original_completion_required")
    # Keep the original HOLD/status and counters visible in this view.
    children = [row for row in original.get("processes", []) if row.get("executable") == original.get("input_installer")]
    need(len(children) == 1 and (children[0].get("exit") is None or exit_ok(children[0]["exit"])),
         "release.supplement_original_installer_exit_conflict")
    processes = [{**row, "exit": supplement["original_installer_natural_exit"]}
                 if row is children[0] else row for row in original["processes"]]
    return {**original, "owner_readback": {"before": original["owner_readback"]["before"], "after": after}, "processes": processes,
            "probe_natural_exit": supplement["probe_natural_exit"],
            "probe_exit_acknowledgement": supplement["probe_exit_acknowledgement"],
            "installer_output_completion": supplement["installer_output_completion"]}


def complete_output(output):
    return (output.get("complete") is True and output.get("timed_out") is False and output.get("missing_facts") == []
            and exit_ok(output.get("child_exit")) and exit_ok(output.get("child_close"))
            and all(all(output.get(lane, {}).get(key) is True for key in
                        ("readable_present", "readable_end", "readable_close", "writer_present", "writer_finish", "writer_close"))
                    and output[lane].get("readable_error") is None and output[lane].get("writer_error") is None
                    for lane in ("stdout", "stderr")))


def validate_cpu_runtime(cpu, kind, owner, program, data, prefix):
    worker = cpu.get("worker_process", {})
    expected_python = program / "runtime/beichen-sidecar/_internal/runtime/gpt-sovits-minimal/python-runtime/python.exe"
    need(cpu.get("kind") == kind and cpu.get("status") == "passed" and cpu.get("enabled") is True
         and "preservation" not in cpu and cpu.get("owner") == owner
         and ordinary(Path(cpu.get("data_root", ""))) == data
         and all(type(cpu.get(key)) is int and cpu[key] == 0
                 for key in ("automatic_retries", "prewarm_calls", "external_model_calls", "gpu_downloads", "paid_provider_calls"))
         and worker.get("status") == "verified_installed_interpreter" and worker.get("observation_attempts") == 1
         and ordinary(Path(worker.get("expected_executable", ""))) == expected_python
         and ordinary(Path(worker.get("observed", {}).get("executable", ""))) == expected_python
         and type(worker.get("observed", {}).get("pid")) is int and worker["observed"]["pid"] > 0
         and re.fullmatch("[1-9][0-9]*", str(worker["observed"].get("creation_ticks_utc", "")))
         and worker.get("public_worker_pids") == [worker["observed"]["pid"]] * 2,
         prefix + "_actual_installed_cpu_required")
    attempts = cpu.get("attempts", [])
    need(len(attempts) == 2 and cpu.get("worker_reuse", {}).get("status") == "verified", prefix + "_two_real_syntheses_required")
    for index, attempt in enumerate(attempts, 1):
        effective = attempt.get("health", {}).get("effective", {})
        need(attempt.get("index") == index and attempt.get("status") == "passed"
             and type(attempt.get("synthesis_elapsed_ms")) in (int, float) and 0 < attempt["synthesis_elapsed_ms"] <= 120000
             and effective.get("ok") is True and effective.get("voice") == "official-base" and effective.get("effective_mode") == "cpu_fp32"
             and effective.get("effective_options", {}).get("mode") == "cpu_fp32" and effective["effective_options"].get("num_threads") == 4
             and effective.get("worker_pid") == worker["observed"]["pid"] and effective.get("engine_loads") == 1
             and type(effective.get("worker_pid")) is int and type(effective.get("engine_loads")) is int
             and type(effective.get("request_index")) is int and effective.get("request_index") == index
             and effective.get("engine_reused") is (index == 2) and attempt.get("pcm", {}).get("nonzero_samples", 0) > 0,
             prefix + "_cpu_health_or_reuse_invalid")
        need(("torch_num_threads" not in effective or effective["torch_num_threads"] == 4)
             and ("torch_version" not in effective or isinstance(effective["torch_version"], str) and effective["torch_version"].endswith("+cpu"))
             and ("detected_precision" not in effective or effective["detected_precision"] == "float32")
             and ("sessions" not in effective or isinstance(effective["sessions"], list)
                  and all(session.get("cuda_requested") is False and isinstance(session.get("providers"), list)
                          and "CPUExecutionProvider" in session["providers"] and "CUDAExecutionProvider" not in session["providers"]
                          for session in effective["sessions"])), prefix + "_cpu_health_or_reuse_invalid")


def read_cpu_artifacts(cpu, evidence_root, prefix):
    nested_path = scoped(Path(cpu["receipt_artifact"]), ".validation")
    need(nested_path.parent == evidence_root and read_json(nested_path) == {k: v for k, v in cpu.items() if k != "receipt_artifact"},
         prefix + "_cpu_receipt_changed")
    audio_ids = set()
    for attempt in cpu["attempts"]:
        path = scoped(Path(attempt["audio_artifact"]), ".validation")
        need(path.parent == evidence_root and path.stat().st_size <= 64 * 1024 * 1024
             and digest_file(path) == attempt["audio_sha256"], prefix + "_cpu_audio_changed")
        attachment = attempt.get("attachment", {})
        need(re.fullmatch(r"att_[0-9a-f]{32}", attachment.get("attachment_id", ""))
             and attachment["attachment_id"] not in audio_ids and attachment.get("size_bytes") == path.stat().st_size,
             prefix + "_cpu_attachment_invalid")
        audio_ids.add(attachment["attachment_id"])
        with wave.open(str(path), "rb") as audio:
            need(audio.getnchannels() == 1 and audio.getsampwidth() == 2 and audio.getframerate() == 32000
                 and audio.getcomptype() == "NONE" and 0 < audio.getnframes() <= 32000 * 600, prefix + "_cpu_pcm_invalid")
            samples = audio.readframes(audio.getnframes())
            values = memoryview(samples).cast("h")
            nonzero = sum(value != 0 for value in values)
            need(nonzero > 0 and attempt["pcm"].get("frames") == len(values)
                 and attempt["pcm"].get("nonzero_samples") == nonzero
                 and attempt["pcm"].get("pcm_sha256") == hashlib.sha256(samples).hexdigest(), prefix + "_cpu_pcm_changed")
    return {"receipt_sha256": digest_file(nested_path), "audio_sha256": [attempt["audio_sha256"] for attempt in cpu["attempts"]]}


def split_stage_view(original, supplement, settlement, cpu_report, fresh):
    binding, after, identity = _committed_owner_subphases(original, supplement, split=True)
    need(original.get("transaction_proof", {}).get("data_snapshot_unchanged") is True
         and original.get("backup_readback", {}).get("old-data", {}).get("files", 0) > 0
         and original.get("backup_readback", {}).get("old-program", {}).get("files", 0) > 0,
         "release.split_nonempty_original_data_proof_required")
    failed = supplement.get("installed_cpu_speech", {})
    need(supplement.get("failure") == {"code": "internal_update.owner_hook_failed", "owner_code": "owner_readback.cpu_speech_failed_no_replay"}
         and failed.get("status") == "failed" and failed.get("automatic_retries") == 0 and failed.get("prewarm_calls") == 0
         and len(failed.get("attempts", [])) == 1 and failed.get("http_failure", {}).get("http_status") == 409
         and failed["http_failure"].get("outcome") == "rejected" and failed["http_failure"].get("path") == "/api/test/speech/synthesize"
         and supplement.get("verifier_resource_cleanup", {}).get("status") == "closed" and supplement.get("cdp_disconnected") is True,
         "release.split_known_historical_cpu_failure_required")
    need(settlement.get("schema_version") == 1 and type(settlement["schema_version"]) is int
         and settlement.get("kind") == "internal_release_original_instance_settlement" and settlement.get("status") == "passed"
         and settlement.get("history") == cpu_report.get("history") and settlement.get("original_receipts_unchanged") is True
         and settlement.get("normal_identity") == {**{key: identity[key] for key in ("person_id", "device_id", "workspace_id")}, "process": binding["target_process"]}
         and settlement.get("counters") == {"installer_starts": 0, "app_starts": 0, "identity_creates": 0,
             "seed_replays": 0, "model_chat_calls": 0, "business_retries": 0, "normal_exit_dispatches": 1}
         and all(type(value) is int for value in settlement["counters"].values())
         and exit_ok(settlement.get("natural_exit")) and settlement.get("exit_acknowledgement") == {"kind": "acknowledged", "accepted": True}
         and exit_ok(settlement.get("original_installer_natural_exit")) and complete_output(settlement.get("installer_output_completion", {}))
         and settlement.get("cdp_disconnected") is True, "release.split_original_settlement_required")
    need(cpu_report.get("schema_version") == 1 and type(cpu_report["schema_version"]) is int
         and cpu_report.get("kind") == "internal_release_short_layout_cpu_acceptance" and cpu_report.get("status") == "passed"
         and cpu_report.get("original_receipts_unchanged") is True
         and cpu_report.get("counters") == {"installer_starts": 0, "app_starts": 1, "identity_creates": 1,
             "seed_replays": 0, "model_chat_calls": 0, "business_retries": 0, "normal_exit_dispatches": 1}
         and all(type(value) is int for value in cpu_report["counters"].values())
         and exit_ok(cpu_report.get("natural_exit")) and cpu_report.get("exit_acknowledgement") == {"kind": "acknowledged", "accepted": True}
         and complete_output(cpu_report.get("application_output_completion", {})) and cpu_report.get("cdp_disconnected") is True,
         "release.split_fresh_cpu_lifecycle_required")
    registration = cpu_report.get("registration", {})
    fresh_identity = registration.get("identity", {})
    need(registration.get("initial_identity_count") == 0 and type(registration["initial_identity_count"]) is int
         and registration.get("normal_formal_device") is True and registration.get("device_created") is True
         and registration.get("password_persisted") is False and registration.get("backup_outside_data") is True
         and registration.get("backup_bytes_equal") is True
         and all(isinstance(fresh_identity.get(key), str) and fresh_identity[key] != identity[key]
                 for key in ("person_id", "device_id", "workspace_id")), "release.split_independent_fresh_identity_required")
    process = cpu_report.get("application_process", {})
    program = ordinary(Path(fresh["installed_program"]))
    need(ordinary(Path(process.get("executable", ""))) == program / "yichen.exe"
         and type(process.get("pid")) is int and process["pid"] > 0
         and re.fullmatch("[1-9][0-9]*", str(process.get("creation_ticks_utc", "")))
         and cpu_report.get("path_observation", {}).get("program_root") == str(program)
         and cpu_report["path_observation"].get("scope") == "sealed_python_native_inventory_projection_for_this_flat_root_only"
         and cpu_report["path_observation"].get("inference_or_other_installation_paths_proved") is False,
         "release.split_actual_short_program_root_required")
    cpu = cpu_report.get("installed_cpu_speech", {})
    validate_cpu_runtime(cpu, "installed_fresh_cpu_speech_acceptance", fresh_identity, program, program / "data", "release.split")
    need(cpu.get("fresh_installation_source", {}).get("path") == cpu_report.get("fresh", {}).get("path")
         and cpu["fresh_installation_source"].get("sha256") == cpu_report["fresh"].get("sha256")
         and cpu["fresh_installation_source"].get("build_id") == original["seals"]["candidate_build"]
         and cpu["fresh_installation_source"].get("manifest_sha256") == original["seals"]["candidate_manifest_sha256"]
         and cpu["fresh_installation_source"].get("installer_sha256") == original["seals"]["installer_sha256"]
         and cpu["fresh_installation_source"].get("independent_of_original_upgrade_instance") is True,
         "release.split_actual_installed_cpu_required")
    configuration = cpu.get("configuration_readback", {})
    expected_tts = {"enabled": True, "channel_id": "gpt_sovits_minimal", "model_id": "gpt_sovits_minimal_v2proplus"}
    reference, old_reference = cpu.get("reference", {}), failed.get("reference", {})
    need(configuration.get("requested_channel_and_other_channel_values_verified") is True
         and configuration.get("only_tts_role_changed") is True
         and configuration.get("roles_after") == {**configuration.get("roles_before", {}), "tts": expected_tts}
         and re.fullmatch("[0-9a-f]{64}", str(cpu.get("configuration_requested_sha256", "")))
         and reference.get("content_sha256") == old_reference.get("content_sha256")
         and re.fullmatch("[0-9a-f]{64}", str(reference.get("content_sha256", "")))
         and type(reference.get("size_bytes")) is int and 0 < reference["size_bytes"] <= 8 * 1024 * 1024
         and reference["size_bytes"] == old_reference.get("size_bytes")
         and reference.get("imported", {}).get("content_sha256") == reference["content_sha256"]
         and reference["imported"].get("size_bytes") == reference["size_bytes"]
         and reference["imported"].get("voice_id") == "official-base"
         and re.fullmatch(r"references/reference-[0-9a-f]{32}\.wav", str(reference["imported"].get("audio", "")))
         and reference["imported"].get("audio") != old_reference.get("imported", {}).get("audio"),
         "release.split_cpu_configuration_or_reference_invalid")
    posts = [row["path"] for row in cpu_report.get("owner_http_commands", []) if row.get("method") == "POST"]
    need(posts == ["/api/llm/sovits/references/import", "/api/llm/channels", "/api/settings",
                   "/api/test/speech/synthesize", "/api/test/speech/synthesize"], "release.split_cpu_extra_business_write")
    rows = [row for row in original["processes"] if row.get("executable") == original.get("input_installer")]
    need(len(rows) == 1 and (rows[0].get("exit") is None or exit_ok(rows[0]["exit"])), "release.split_original_exit_conflict")
    return {**original, "owner_readback": {"before": original["owner_readback"]["before"], "after": after},
        "processes": [{**row, "exit": settlement["original_installer_natural_exit"]} if row is rows[0] else row for row in original["processes"]],
        "probe_natural_exit": settlement["natural_exit"], "probe_exit_acknowledgement": settlement["exit_acknowledgement"],
        "installer_output_completion": settlement["installer_output_completion"]}


def validate_internal_artifacts(manifest, compiled, fresh, source, compatible_sources):
    exact_update = manifest.get("release_role") == "update"
    build, source_build = manifest.get("build_id"), source.get("build_id")
    need(manifest.get("release_channel") == "internal" and manifest.get("package_profile") == "internal"
         and manifest.get("release_role") in {"baseline", "update"} and manifest.get("distribution") == "portable-release"
         and manifest.get("temporary_auth_bypass_capable") is False
         and manifest.get("activation", {}).get("validated_from_build_ids") == compatible_sources
         and (not exact_update or source_build != build), "release.explicit_internal_release_source_required")
    need(compiled.get("status") == "compiled_not_runtime_accepted" and compiled.get("build_id") == build
         and compiled.get("package_profile") == "internal" and compiled.get("fresh_only") is (not exact_update)
         and (not exact_update or compiled.get("release_role") == "update")
         and compiled.get("publisher_signature_claimed") is False, "release.compiled_binding_invalid")
    validate_fresh_report(fresh, build, compiled.get("sha256"))
    need(fresh.get("cpu_data_companion") == compiled.get("cpu_data_companion"), "release.cpu_companion_fresh_binding_changed")
    if exact_update:
        validate_fresh_report(source, source_build)


def validate_recovery_report(recovery):
    need(recovery.get("kind") == "internal_maintenance_synthetic_gate" and recovery.get("status") == "passed"
         and recovery.get("required_tests") == REQUIRED and recovery.get("process", {}).get("natural_exit_code") == 0,
         "release.synthetic_failure_recovery_required")


def validate_managed_reports(manifest, compiled, fresh, update, recovery, source_fresh):
    need(isinstance(source_fresh, dict) and source_fresh.get("build_id") == MANAGED_BASE,
         "release.managed_a07_installation_base_required")
    validate_internal_artifacts(manifest, compiled, fresh, source_fresh, [MANAGED_BASE, MANAGED_SOURCE])
    need(compiled.get("cpu_data_companion") is not None, "release.managed_cpu_companion_required")
    validate_recovery_report(recovery)
    source, seals, proof, commit = (update.get(key, {}) for key in ("managed_source", "seals", "transaction_proof", "commit"))
    build = manifest.get("build_id")
    need(update.get("kind") == MANAGED_KIND and type(update.get("schema_version")) is int and update["schema_version"] == 1
         and update.get("status") == "passed" and not update.get("failure") and manifest.get("release_role") == "update"
         and source.get("kind") == "a08_committed_history_with_new_managed_identity"
         and source.get("installation_base_build_id") == MANAGED_BASE and source.get("historical_receipts_unchanged") is True
         and source.get("original_identity_relogin_claimed") is False
         and seals.get("baseline_build") == MANAGED_SOURCE and seals.get("baseline_manifest_sha256") == MANAGED_SOURCE_MANIFEST
         and seals.get("candidate_build") == build and seals.get("candidate_manifest_sha256") == fresh.get("manifest_sha256")
         and seals.get("installer_sha256") == compiled.get("sha256") and commit.get("outcome") == "committed"
         and commit.get("current_build_id") == MANAGED_SOURCE and commit.get("candidate_build_id") == commit.get("active_build_id") == build
         and commit.get("phase") == proof.get("phase") == "activated_without_data_migration"
         and proof.get("data_snapshot_unchanged") is True and proof.get("not_first_adoption") is True
         and proof.get("installation_base_build_id") == MANAGED_BASE and proof.get("previous_active_build_id") == MANAGED_SOURCE
         and "first_adoption_previous_build_id" not in proof and "owner_readback" not in update,
         "release.managed_active_source_not_installation_base_required")
    old_descriptor, new_descriptor = source.get("source_activation", {}), proof.get("active_descriptor", {})
    descriptor_fields = {"schema_version", "installation_root", "data_root", "base_build_id", "active_build_id", "previous_build_id", "session_id"}
    need(set(old_descriptor) == set(new_descriptor) == descriptor_fields and old_descriptor.get("schema_version") == 1
         and new_descriptor.get("schema_version") == 1 and proof.get("previous_descriptor") == old_descriptor
         and old_descriptor.get("base_build_id") == new_descriptor.get("base_build_id") == MANAGED_BASE
         and old_descriptor.get("active_build_id") == MANAGED_SOURCE and old_descriptor.get("previous_build_id") is None
         and new_descriptor.get("active_build_id") == build and new_descriptor.get("previous_build_id") == MANAGED_SOURCE
         and new_descriptor.get("session_id") == commit.get("session_id")
         and all(ordinary(Path(value[key])) == ordinary(Path(update[target]))
                 for value in (old_descriptor, new_descriptor) for key, target in (("installation_root", "installation"), ("data_root", "data"))),
         "release.managed_descriptor_chain_required")
    counters = update.get("counters", {})
    need(all(type(counters.get(key)) is int and counters[key] == expected for key, expected in
             (("original_update_attempts", 1), ("identity_creates", 1), ("notebook_commits", 1),
              ("business_retries", 0), ("model_calls_issued", 0), ("model_chat_calls", 0)))
         and all(exit_ok(update.get(key)) for key in ("baseline_natural_exit", "probe_natural_exit"))
         and all(update.get(key) == {"kind": "acknowledged", "accepted": True}
                 for key in ("baseline_exit_acknowledgement", "probe_exit_acknowledgement"))
         and complete_output(update.get("baseline_output_completion", {})) and complete_output(update.get("installer_output_completion", {}))
         and len([row for row in update.get("processes", []) if row.get("executable") == update.get("input_installer")]) == 1
         and any(row.get("executable") == update.get("input_installer") and exit_ok(row.get("exit")) for row in update.get("processes", []))
         and all(type(update.get("backup_readback", {}).get(key, {}).get("files")) is int
                 and update["backup_readback"][key]["files"] > 0 for key in ("old-data", "old-program"))
         and update.get("probe_application_version") == update.get("baseline_application_version") == manifest.get("version")
         and update.get("code_payload_changed") is True and update.get("application_version_transition_validated") is False,
         "release.managed_actual_transaction_and_lifecycle_required")
    derivation = update.get("raw_worker_derivation", {})
    need(derivation.get("kind") == "raw_worker_candidate_derivation_validation"
         and derivation.get("status") == "verified_metadata_and_inventory_projection"
         and derivation.get("base_build_id") == MANAGED_SOURCE and derivation.get("base_manifest_sha256") == MANAGED_SOURCE_MANIFEST
         and derivation.get("child_build_id") == build and derivation.get("child_manifest_sha256") == fresh.get("manifest_sha256")
         and derivation.get("validated_from_build_ids") == [MANAGED_BASE, MANAGED_SOURCE]
         and derivation.get("runtime_acceptance_inherited") is False and derivation.get("compatibility_runtime_validated") is False,
         "release.managed_exact_raw_worker_derivation_required")
    registration, selection, synthetic = (update.get(key, {}) for key in ("managed_registration", "managed_login_selection", "synthetic_identity"))
    identity = {key: registration.get(key) for key in ("person_id", "device_id", "workspace_id")}
    historical_identity = source.get("history", {}).get("summary", {}).get("original_identity", {})
    need(type(registration.get("initial_identity_count")) is int and registration["initial_identity_count"] >= 1
         and type(registration.get("identity_count_after")) is int
         and registration["identity_count_after"] == registration["initial_identity_count"] + 1
         and registration.get("normal_formal_device") is True and registration.get("password_persisted") is False
         and registration.get("original_identity_relogin_claimed") is False
         and all(isinstance(value, str) and value and value != historical_identity.get(key) for key, value in identity.items())
         and synthetic.get("person_id") == identity["person_id"] and synthetic.get("device_id") == identity["device_id"]
         and synthetic.get("password_persisted") is False and synthetic.get("backup_outside_data") is True and synthetic.get("backup_bytes_equal") is True
         and selection.get("method") == "explicit_in_memory_account_name_not_default_identity"
         and selection.get("selected_person_id") == identity["person_id"] and selection.get("expected_device_id") == identity["device_id"]
         and selection.get("registered_identity_count") == registration["identity_count_after"]
         and re.fullmatch(r"[0-9a-f]{64}", str(selection.get("account_name_sha256", "")))
         and update.get("native_readback", {}).get("new_managed_identity_reopened") is True
         and update["native_readback"].get("original_identity_relogin_claimed") is False,
         "release.managed_new_normal_identity_required")
    notebook = update.get("managed_notebook", {})
    before, after = notebook.get("before", {}), notebook.get("after", {})
    for value, phase, expected_build, process_key in ((before, "before_upgrade", MANAGED_SOURCE, None),
                                                     (after, "after_upgrade", build, "updated_process")):
        owner = value.get("normal_identity", {})
        process = owner.get("process", {})
        need(value.get("kind") == "internal_release_managed_notebook_readback" and value.get("schema_version") == 1
             and value.get("status") == "passed" and value.get("phase") == phase and value.get("auth_mode") == "normal"
             and value.get("new_identity_only") is True and value.get("source_build_id") == MANAGED_SOURCE and value.get("target_build_id") == build
             and all(owner.get(key) == expected for key, expected in identity.items()) and owner.get("build_id") == expected_build
             and (process_key is None or process == update.get(process_key))
             and type(process.get("pid")) is int and process["pid"] > 0
             and re.fullmatch(r"[1-9][0-9]*", str(process.get("creation_ticks_utc", "")))
             and ordinary(Path(process.get("executable", ""))) == ordinary(Path(update["installation"])) / "releases" / expected_build / "yichen.exe"
             and value.get("original_operation_queried_not_replayed") is True and value.get("model_chat_calls") == 0
             and value.get("notebook_commits") == 1 and re.fullmatch(r"[0-9a-f]{64}", str(value.get("auth_epoch_sha256", ""))),
             "release.managed_notebook_identity_or_phase_invalid")
    document, receipt = before.get("document", {}), before.get("receipt", {})
    need(after.get("document") == document and after.get("receipt") == receipt and document.get("revision") == 1
         and isinstance(document.get("id"), str) and receipt.get("document_id") == document["id"] and receipt.get("revision") == 1
         and isinstance(receipt.get("operation_id"), str) and receipt["operation_id"].startswith("managed-notebook-")
         and re.fullmatch(r"[0-9a-f]{64}", str(before.get("native_format_sha256", "")))
         and after.get("native_format_sha256") == before["native_format_sha256"]
         and after.get("auth_epoch_sha256") != before.get("auth_epoch_sha256") and after.get("new_auth_epoch") is True
         and after.get("same_new_identity") is True
         and (before["normal_identity"]["process"]["pid"], before["normal_identity"]["process"]["creation_ticks_utc"])
             != (after["normal_identity"]["process"]["pid"], after["normal_identity"]["process"]["creation_ticks_utc"])
         and len([row for row in update["processes"] if row.get("pid") == before["normal_identity"]["process"]["pid"]
                  and ordinary(Path(row.get("executable", ""))) == ordinary(Path(before["normal_identity"]["process"]["executable"]))
                  and exit_ok(row.get("exit"))]) == 1,
         "release.managed_notebook_content_or_operation_changed")
    cpu = update.get("installed_cpu_speech", {})
    program = ordinary(Path(update.get("updated_process", {}).get("executable", ""))).parent
    validate_cpu_runtime(cpu, "installed_managed_notebook_cpu_speech_acceptance", identity, program, ordinary(Path(update["data"])), "release.managed")
    need("fresh_installation_source" not in cpu and cpu.get("schema_version") == 1
         and cpu.get("evidence_class") == "REAL_INSTALLED_AUTHENTICATED_OWNER_CPU_SPEECH"
         and cpu.get("cpu_health_receipts_verified") is True and cpu.get("voice") == "official-base" and cpu.get("mode") == "cpu_fp32"
         and cpu.get("num_threads") == 4 and cpu.get("worker_reuse") == {"status": "verified", "worker_pid": cpu["worker_process"]["observed"]["pid"],
             "engine_loads": 1, "requests": [1, 2]}
         and cpu.get("timing_boundaries") == {"native_frontend_http_timeout_ms": 120000, "speech_service_default_timeout_ms": 45000,
             "speech_service_timeout_source": "product_source_default_not_publicly_queryable", "actual_instance_timeout_observed": False}
         and cpu.get("managed_notebook_source", {}).get("source_build_id") == MANAGED_SOURCE
         and cpu["managed_notebook_source"].get("target_build_id") == build,
         "release.managed_cpu_scope_or_budget_invalid")
    primary = update.get("managed_cpu_primary", {})
    primary_role = {"enabled": True, "channel_id": primary.get("channel_id"), "model_id": primary.get("model_id")}
    need(primary.get("status") == "passed" and primary.get("provider_closed") is True and primary.get("provider_failed") is False
         and primary.get("model_requests") == 0 and primary.get("maximum_concurrency") == 1
         and primary.get("private_key_read") is False and primary.get("provider_is_new_and_verifier_owned") is True
         and isinstance(primary.get("channel_id"), str) and primary["channel_id"].startswith("internal_managed_cpu_")
         and re.fullmatch(r"http://127\.0\.0\.1:[1-9][0-9]{0,4}/v1", str(primary.get("base_url", "")))
         and primary.get("separate_primary_save_before_tts") is True and primary.get("roles_before", {}).get("primary_chat") is None
         and primary.get("roles_after") == {**primary.get("roles_before", {}), "primary_chat": primary_role},
         "release.managed_cpu_primary_not_local_or_changed_roles")
    configuration, reference = cpu.get("configuration_readback", {}), cpu.get("reference", {})
    need(configuration.get("requested_channel_and_other_channel_values_verified") is True and configuration.get("only_tts_role_changed") is True
         and configuration.get("roles_before") == primary["roles_after"]
         and configuration.get("roles_after") == {**configuration["roles_before"], "tts": {
             "enabled": True, "channel_id": "gpt_sovits_minimal", "model_id": "gpt_sovits_minimal_v2proplus"}}
         and re.fullmatch(r"[0-9a-f]{64}", str(cpu.get("configuration_requested_sha256", "")))
         and re.fullmatch(r"[0-9a-f]{64}", str(reference.get("content_sha256", "")))
         and type(reference.get("size_bytes")) is int and 0 < reference["size_bytes"] <= 8 * 1024 * 1024
         and reference.get("imported", {}).get("content_sha256") == reference["content_sha256"]
         and reference["imported"].get("size_bytes") == reference["size_bytes"] and reference["imported"].get("voice_id") == "official-base",
         "release.managed_cpu_configuration_or_reference_invalid")
    posts = [row["path"] for row in update.get("owner_http_commands", []) if row.get("method") == "POST"]
    need(posts == ["/api/llm/channels", "/api/settings", "/api/llm/sovits/references/import", "/api/llm/channels", "/api/settings",
                   "/api/test/speech/synthesize", "/api/test/speech/synthesize"], "release.managed_extra_business_write")


def validate_reports(manifest, compiled, fresh, update, recovery, source_fresh=None, supplement=None, split=None):
    if update.get("kind") == "internal_release_managed_notebook_update":
        need(supplement is None and split is None, "release.managed_cannot_borrow_combination_evidence")
        return validate_managed_reports(manifest, compiled, fresh, update, recovery, source_fresh)
    original_passed = update.get("status") == "passed"
    if supplement is not None:
        need(manifest.get("release_role") == "update", "release.supplement_exact_update_only")
        update = committed_supplement_view(update, supplement)
    if split is not None:
        need(supplement is None and manifest.get("release_role") == "update", "release.split_exact_artifact_update_only")
        update = split_stage_view(update, split["supplement"], split["settlement"], split["cpu"], fresh)
    exact_update = manifest.get("release_role") == "update"
    source = source_fresh if exact_update else fresh
    need(isinstance(source, dict), "release.separate_source_fresh_required")
    build, source_build = manifest.get("build_id"), source.get("build_id")
    validate_internal_artifacts(manifest, compiled, fresh, source, [source_build] if exact_update else [])
    proof, seals, commit = update.get("transaction_proof", {}), update.get("seals", {}), update.get("commit", {})
    need(update.get("kind") == "internal_release_same_schema_update" and (original_passed or supplement is not None or split is not None)
         and seals.get("baseline_build") == source_build and seals.get("baseline_manifest_sha256") == source.get("manifest_sha256")
         and commit.get("current_build_id") == source_build and commit.get("candidate_build_id") == seals.get("candidate_build")
         and commit.get("active_build_id") == seals.get("candidate_build") and seals.get("candidate_build") != source_build
         and (not exact_update or seals.get("candidate_build") == build)
         and proof.get("phase") == "activated_without_data_migration" and proof.get("data_snapshot_unchanged") is True
         and update.get("counters", {}).get("original_update_attempts") == 1
         and exit_ok(update.get("baseline_natural_exit")) and exit_ok(update.get("probe_natural_exit"))
         and any(row.get("executable") == update.get("input_installer") and exit_ok(row.get("exit"))
                 for row in update.get("processes", [])), "release.actual_update_evidence_required")
    need(update.get("backup_readback", {}).get("old-data", {}).get("files", 0) > 0
         and update.get("backup_readback", {}).get("old-program", {}).get("files", 0) > 0,
         "release.nonempty_backup_readback_required")
    need(update.get("probe_application_version") == manifest.get("version")
         and (isinstance(update.get("baseline_application_version"), str) if exact_update
              else update.get("baseline_application_version") == manifest.get("version"))
         and (type(update.get("code_payload_changed")) is bool if exact_update else update.get("code_payload_changed") is False)
         and (type(update.get("application_version_transition_validated")) is bool if exact_update
              else update.get("application_version_transition_validated") is False),
         "release.limited_probe_scope_required")
    owner = update.get("owner_readback", {})
    need(all(isinstance(owner.get(stage), dict) and owner[stage].get("status") == "passed"
             and owner[stage].get("kind") == "internal_release_owner_readback"
             and type(owner[stage].get("version")) is int and owner[stage]["version"] == 1
             and owner[stage].get("phase") == f"{stage}_upgrade"
             and isinstance(owner[stage].get("owner_response_artifact"), str) for stage in ("before", "after")),
         "release.independent_owner_readback_required")
    validate_recovery_report(recovery)


def ordinary(path: Path):
    spelling = str(path.absolute())
    if spelling.startswith("\\\\?\\") and len(spelling) > 6 and spelling[4].isalpha() and spelling[5:7] == ":\\":
        spelling = spelling[4:]
    return plain(Path(spelling))


def scoped(path: Path, area: str):
    path = ordinary(path)
    need(path != ROOT / area and path.is_relative_to(ROOT / area), "release.evidence_outside_owned_root")
    return path


def _stage_bound_file(source: Path, output: Path, expected_sha256: str, expected_length: int, code: str):
    need(type(expected_length) is int and expected_length > 0, code)
    temporary = output.parent / f".{output.name}.{uuid.uuid4().hex}.pending"
    digest, written = hashlib.sha256(), 0
    with plain(source).open("rb") as incoming, temporary.open("xb") as destination:
        while block := incoming.read(1024 * 1024):
            written += len(block)
            need(written <= expected_length, code)
            digest.update(block)
            destination.write(block)
        destination.flush()
        os.fsync(destination.fileno())
    need(written == expected_length and digest.hexdigest() == expected_sha256, code)
    return temporary


def read_split_stage(cpu_path, update_path, fresh_path, original, fresh):
    cpu_path = scoped(cpu_path, ".validation")
    cpu = read_json(cpu_path)
    history = cpu.get("history", {})
    need(history.get("original") == {"path": str(update_path), "sha256": digest_file(update_path)}
         and cpu.get("fresh") == {"path": str(fresh_path), "sha256": digest_file(fresh_path)}, "release.split_input_binding_changed")
    def load(reference):
        need(set(reference) == {"path", "sha256"}, "release.split_reference_invalid")
        path = scoped(Path(reference["path"]), ".validation")
        need(digest_file(path) == reference["sha256"], "release.split_evidence_changed")
        return path, read_json(path)
    supplement_path, supplement = load(history["supplement"])
    settlement_path, settlement = load(cpu["settlement"])
    # Replay only the pure stored-evidence comparator, never native/HTTP business.
    node = ROOT / "var/build-tools/node-v24.22.1-win-x64/node.exe"
    result = subprocess.run([str(plain(node)), str(ROOT / "tools/release/finish-internal-release-stages.mjs"),
        "--mode", "history", "--original-receipt", str(update_path), "--original-sha256", history["original"]["sha256"],
        "--supplement-receipt", str(supplement_path), "--supplement-sha256", history["supplement"]["sha256"]],
        capture_output=True, timeout=45, check=False)
    need(result.returncode == 0 and len(result.stdout) <= 1024 * 1024, "release.split_historical_pure_readback_failed")
    verified = json.loads(result.stdout)
    need(verified.get("kind") == "historical_owner_subphases_validated" and verified.get("references") == history
         and verified.get("summary") == cpu.get("historical_acceptance")
         and cpu.get("historical_acceptance") == settlement.get("historical_acceptance"), "release.split_historical_projection_changed")
    split_stage_view(original, supplement, settlement, cpu, fresh)
    for report, reference_name, kind, extra in [
        (settlement, "settlement_claim", "one_original_instance_normal_exit_claim",
         {"history": history, "target": original["updated_process"]}),
        (cpu, "first_start_claim", "one_fresh_a08_cpu_attempt_claim", {"fresh": cpu["fresh"]})]:
        path, value = load(report[reference_name])
        expected_root = settlement_path.parent if report is settlement else cpu_path.parent
        need(path.parent == ROOT / ".validation" and value == {"schema_version": 1, "kind": kind, **extra,
             "evidence_root": str(expected_root), "automatic_reclaim_permitted": False}, "release.split_single_attempt_claim_changed")
    output_reference = settlement["original_installer_observations"]
    child = next(row for row in original["processes"] if row.get("executable") == original.get("input_installer"))
    for name, event, facts in [("exit", "process-exit", settlement["original_installer_natural_exit"]),
                                ("output", "output-completion", settlement["installer_output_completion"])]:
        path, observation = load(output_reference[name])
        need(path.parent == update_path.parent and observation.get("kind") == "original_installer_process_observation"
             and observation.get("event") == event and observation.get("pid") == child["pid"]
             and ordinary(Path(observation.get("executable", ""))) == ordinary(Path(original["input_installer"]))
             and observation.get("facts") == facts, "release.split_original_process_facts_changed")
    diagnostic_refs = supplement["input_evidence"]
    diagnostic = read_installer_diagnostic(Path(diagnostic_refs["original_installer_diagnostic_log"]["path"]),
        expected_pid=child["pid"], expected_exit=0, expected_mode="update")
    need(read_json(Path(diagnostic_refs["original_installer_diagnostic"]["path"])).get("facts", {}).get("diagnostic") == diagnostic,
         "release.split_original_diagnostic_changed")
    read_cpu_artifacts(cpu["installed_cpu_speech"], cpu_path.parent, "release.split")
    return {"cpu": cpu, "supplement": supplement, "settlement": settlement,
            "cpu_path": cpu_path, "supplement_path": supplement_path, "settlement_path": settlement_path}


def _managed_reference(reference, parent=None):
    need(isinstance(reference, dict) and set(reference) == {"path", "sha256"}
         and re.fullmatch(r"[0-9a-f]{64}", str(reference.get("sha256", ""))), "release.managed_reference_invalid")
    path = scoped(Path(reference["path"]), ".validation")
    need((parent is None or path.parent == parent) and path.stat().st_size <= 128 * 1024 * 1024
         and digest_file(path) == reference["sha256"], "release.managed_evidence_changed")
    return path, read_json(path)


def read_managed_source_evidence(update_path, update, candidate, manifest):
    root, source = update_path.parent, update["managed_source"]
    original_path, original = _managed_reference(source["original"])
    supplement_path, supplement = _managed_reference(source["supplement"])
    settlement_path, settlement = _managed_reference(source["settlement"])
    snapshot_path, snapshot = _managed_reference(source["frozen_active_descriptor"], root)
    need(snapshot_path.name == "source-active-release.json" and snapshot == source["source_activation"]
         and source["frozen_active_descriptor"]["sha256"] == source["source_active_descriptor"]["sha256"]
         and source["source_active_descriptor"] == supplement["input_evidence"]["original_active_descriptor"],
         "release.managed_frozen_descriptor_changed")
    node = plain(ROOT / "var/build-tools/node-v24.22.1-win-x64/node.exe")
    script = """const {readFileSync} = await import('node:fs');
const {inspectHistory} = await import(process.argv[1]);
const {validateManagedSourceHistory} = await import(process.argv[2]);
const input = JSON.parse(readFileSync(0, 'utf8'));
const stored = await inspectHistory(input.source.original, input.source.supplement, input.workspace, {
  frozenActiveDescriptor: input.source.frozen_active_descriptor, managedEvidenceRoot: input.root});
const history = {schema_version:1,kind:'historical_owner_subphases_validated',summary:stored.summary,references:stored.references};
validateManagedSourceHistory(history,stored.original,input.settlement,input.source.source_activation,
  input.paths,input.expected);
process.stdout.write(JSON.stringify(history));"""
    result = subprocess.run([str(node), "--input-type=module", "-e", script,
        (ROOT / "tools/release/finish-internal-release-stages.mjs").as_uri(),
        (ROOT / "tools/release/verify-internal-release-update.mjs").as_uri()],
        input=json.dumps({"workspace": str(ROOT), "root": str(root), "source": source, "settlement": settlement,
            "paths": {"installation": update["installation"], "data": update["data"]},
            "expected": {"baselineBuildId": MANAGED_SOURCE, "baselineManifestSha256": MANAGED_SOURCE_MANIFEST}}),
        text=True, encoding="utf-8", capture_output=True, timeout=60, check=False,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    need(result.returncode == 0 and len(result.stdout) <= 1024 * 1024, "release.managed_historical_pure_readback_failed")
    history = json.loads(result.stdout)
    need(history == source["history"] and history["references"]["descriptor"] == source["source_active_descriptor"]
         and history["references"]["original"] == source["original"] and history["references"]["supplement"] == source["supplement"]
         and settlement.get("history") == history["references"] and settlement.get("historical_acceptance") == history["summary"],
         "release.managed_historical_projection_changed")
    need(settlement.get("counters") == {"installer_starts": 0, "app_starts": 0, "identity_creates": 0,
             "seed_replays": 0, "model_chat_calls": 0, "business_retries": 0, "normal_exit_dispatches": 1}
         and settlement.get("original_receipts_unchanged") is True and settlement.get("cdp_disconnected") is True,
         "release.managed_original_settlement_changed")
    _, settlement_claim = _managed_reference(settlement["settlement_claim"])
    need(settlement_claim == {"schema_version": 1, "kind": "one_original_instance_normal_exit_claim",
             "history": history["references"], "target": original["updated_process"], "evidence_root": str(settlement_path.parent),
             "automatic_reclaim_permitted": False}, "release.managed_settlement_claim_changed")
    old_children = [row for row in original["processes"] if row.get("executable") == original.get("input_installer")]
    need(len(old_children) == 1 and set(settlement.get("original_installer_observations", {})) == {"exit", "output"},
         "release.managed_original_process_facts_changed")
    for key, event, facts in (("exit", "process-exit", settlement["original_installer_natural_exit"]),
                              ("output", "output-completion", settlement["installer_output_completion"])):
        _, observed = _managed_reference(settlement["original_installer_observations"][key], original_path.parent)
        need(observed.get("event") == event and observed.get("pid") == old_children[0]["pid"]
             and ordinary(Path(observed.get("executable", ""))) == ordinary(Path(original["input_installer"]))
             and observed.get("facts") == facts and observed.get("business_verdict_changed") is False,
             "release.managed_original_process_facts_changed")
    claim_path, claim = _managed_reference(source["attempt_claim"])
    need(claim_path == ROOT / ".validation" / f"managed-notebook-{source['source_active_descriptor']['sha256']}-{manifest['build_id']}.claim.json"
         and claim == {"schema_version": 1, "kind": "one_managed_notebook_update_attempt_not_result",
             "source_descriptor": source["frozen_active_descriptor"], "target_build_id": manifest["build_id"],
             "evidence_root": str(root), "automatic_reclaim_permitted": False}, "release.managed_single_attempt_claim_changed")
    from derive_raw_worker_candidate import validate_derivation
    derivation = validate_derivation(scoped(Path(original["candidate"]), "build"), candidate,
        base_build_id=MANAGED_SOURCE, base_manifest_sha256=MANAGED_SOURCE_MANIFEST,
        child_build_id=manifest["build_id"], child_manifest_sha256=update["seals"]["candidate_manifest_sha256"], root=ROOT)
    need(derivation == update["raw_worker_derivation"], "release.managed_derivation_projection_changed")
    return {"historical": {key: source[key] for key in ("original", "supplement", "settlement", "frozen_active_descriptor")},
        "history": history, "derivation": derivation, "approved_reference": supplement["installed_cpu_speech"]["reference"]}


def read_managed_evidence(update_path, update, candidate, manifest):
    shared = read_managed_source_evidence(update_path, update, candidate, manifest)
    root = update_path.parent
    notebook = update["managed_notebook"]
    before_path, after_path = root / "managed-notebook-before.json", root / "managed-notebook-after.json"
    need(read_json(before_path) == notebook["before"] and read_json(after_path) == notebook["after"], "release.managed_notebook_receipt_changed")
    before_ref = {"path": str(before_path), "sha256": digest_file(before_path)}
    after_ref = {"path": str(after_path), "sha256": digest_file(after_path)}
    need(notebook["after"].get("before_receipt") == before_ref, "release.managed_notebook_before_pin_changed")
    _, observed = _managed_reference(notebook["after"]["observed_artifact"], root)
    need(observed == {"normal_identity": notebook["after"]["normal_identity"], "document": notebook["before"]["document"],
             "operation": {"document": notebook["before"]["document"], "receipt": notebook["before"]["receipt"]},
             "auth_epoch_sha256": notebook["after"]["auth_epoch_sha256"]}, "release.managed_notebook_operation_changed")
    cpu = update["installed_cpu_speech"]
    need(cpu["managed_notebook_source"] == {**after_ref, "source_build_id": MANAGED_SOURCE, "target_build_id": manifest["build_id"]}
         and read_json(root / "managed-cpu-primary.json") == update["managed_cpu_primary"], "release.managed_cpu_source_pin_changed")
    old_reference = shared["approved_reference"]
    need(all(cpu["reference"].get(key) == old_reference.get(key) for key in ("source_path", "content_sha256", "size_bytes", "text", "language")),
         "release.managed_approved_reference_changed")
    cpu_hashes = read_cpu_artifacts(cpu, root, "release.managed")
    child = next(row for row in update["processes"] if row.get("executable") == update.get("input_installer"))
    diagnostics = update.get("installer_diagnostics", {})
    need(diagnostics.get("supported") is True and diagnostics.get("status") == "observed", "release.managed_installer_diagnostic_required")
    diagnostic_path = scoped(Path(diagnostics["path"]), ".validation")
    observation_path = scoped(Path(diagnostics["observation_artifact"]), ".validation")
    need(diagnostic_path.parent == observation_path.parent == root, "release.managed_installer_diagnostic_scope_invalid")
    diagnostic = read_installer_diagnostic(diagnostic_path, expected_pid=child["pid"], expected_exit=0, expected_mode="update")
    observation = read_json(observation_path)
    need(observation.get("facts") == diagnostics.get("observation")
         and observation["facts"].get("diagnostic") == diagnostic and observation["facts"].get("status") == "observed",
         "release.managed_installer_diagnostic_changed")
    return {**{key: shared[key] for key in ("historical", "history", "derivation")},
        "before": before_ref, "after": after_ref, "observed": notebook["after"]["observed_artifact"], "cpu": cpu_hashes,
        "primary_sha256": digest_file(root / "managed-cpu-primary.json")}


def validate_known_cpu_timeout_report(report):
    """Only the explicitly approved first installed a09 request; never a runtime pass."""
    cpu, attempts = report.get("installed_cpu_speech", {}), report.get("installed_cpu_speech", {}).get("attempts", [])
    failure = {"method": "POST", "path": "/api/test/speech/synthesize", "outcome": "rejected",
        "http_status": 409, "code": "speech.inference_timed_out"}
    need(report.get("status") == "HOLD_failed_or_unknown_no_replay"
         and report.get("failure") == {"code": "owner_readback.cpu_speech_failed_no_replay"}
         and cpu.get("kind") == "installed_fresh_cpu_speech_acceptance" and cpu.get("schema_version") == 1
         and cpu.get("enabled") is True and cpu.get("status") == "failed"
         and cpu.get("error_code") == "owner_readback.request_rejected" and cpu.get("http_failure") == failure
         and len(attempts) == 1 and attempts[0].get("index") == 1 and attempts[0].get("status") == "dispatch_attempted"
         and type(attempts[0].get("synthesis_elapsed_ms")) in (int, float) and 45088 <= attempts[0]["synthesis_elapsed_ms"] < 45089
         and not any(key in attempts[0] for key in ("audio_artifact", "audio_sha256", "pcm", "health", "attachment"))
         and not any(key in cpu for key in ("worker_process", "worker_reuse", "cpu_health_receipts_verified"))
         and all(type(cpu.get(key)) is int and cpu[key] == 0 for key in
                 ("automatic_retries", "prewarm_calls", "external_model_calls", "gpu_downloads", "paid_provider_calls")),
         "release.known_cpu_timeout_not_exact_observed_failure")
    posts = [row for row in report.get("owner_http_commands", []) if row.get("method") == "POST"]
    need(len(posts) == 6 and all(row.get("outcome") == "succeeded" and row.get("http_status") == 200 for row in posts[:-1])
         and posts[-1] == failure, "release.known_cpu_timeout_preconfiguration_or_dispatch_changed")


def validate_composite_reports(manifest, compiled, fresh, original, terminal, cpu_report, recovery, source_fresh,
                               *, accept_known_cpu_timeout_a09=False):
    """Independent facts, not a passed view of the timed-out managed owner run."""
    need(isinstance(source_fresh, dict) and source_fresh.get("build_id") == MANAGED_BASE,
         "release.composite_installation_base_required")
    validate_internal_artifacts(manifest, compiled, fresh, source_fresh, [MANAGED_BASE, MANAGED_SOURCE])
    validate_recovery_report(recovery)
    need(manifest.get("build_id") == COMPOSITE_TARGET and manifest.get("release_role") == "update"
         and compiled.get("cpu_data_companion") is not None, "release.composite_exact_target_required")
    seals, source = original.get("seals", {}), original.get("managed_source", {})
    # This HOLD precedes the producer's completed-owner marker. Historical pins are rechecked by the independent reader.
    need(original.get("schema_version") == 1 and original.get("kind") == MANAGED_KIND
         and original.get("status") == "HOLD_failed_or_unknown_no_replay"
         and original.get("stage") == "original_commit_observation_started"
         and original.get("failure") == {"code": "internal_update.observation_unknown"} and original.get("commit") is None
         and source.get("kind") == "a08_committed_history_with_new_managed_identity"
         and source.get("installation_base_build_id") == MANAGED_BASE and "historical_receipts_unchanged" not in source
         and source.get("original_identity_relogin_claimed") is False
         and seals.get("baseline_build") == MANAGED_SOURCE and seals.get("baseline_manifest_sha256") == MANAGED_SOURCE_MANIFEST
         and seals.get("candidate_build") == COMPOSITE_TARGET and seals.get("candidate_manifest_sha256") == fresh.get("manifest_sha256")
         and seals.get("installer_sha256") == compiled.get("sha256") and "owner_readback" not in original
         and original.get("managed_notebook", {}).get("after") is None and original.get("installed_cpu_speech") is None,
         "release.composite_original_hold_scope_changed")
    need(terminal.get("schema_version") == 1 and terminal.get("kind") == COMPOSITE_KIND and terminal.get("status") == "passed"
         and terminal.get("stage") == "read_only_terminal_settlement_complete" and not terminal.get("failure")
         and terminal.get("original_hold_changed") is False and terminal.get("seals") == seals
         and terminal.get("original_identity_relogin_claimed") is False and terminal.get("notebook_after_readback_performed") is False
         and terminal.get("authenticated_owner_readback_performed") is False
         and terminal.get("current_data_after_app_start_preservation_claimed") is False
         and terminal.get("counters") == {"installer_starts": 0, "app_starts": 0, "identity_creates": 0, "seed_replays": 0,
             "native_calls": 0, "model_calls_issued": 0, "business_retries": 0, "normal_exit_dispatches": 0}
         and all(type(value) is int for value in terminal["counters"].values()), "release.composite_read_only_terminal_required")
    commit, proof = terminal.get("commit", {}), terminal.get("transaction_proof", {})
    need(commit.get("outcome") == "committed" and commit.get("current_build_id") == MANAGED_SOURCE
         and commit.get("candidate_build_id") == commit.get("active_build_id") == COMPOSITE_TARGET
         and commit.get("phase") == proof.get("phase") == "activated_without_data_migration"
         and commit.get("error") is None and commit.get("error_code") is None and commit.get("application_started") is True
         and commit.get("authenticated_owner_readback_performed") is False
         and commit.get("session_id") == terminal.get("session_id") == original.get("attempt", {}).get("session_id")
         and proof.get("data_snapshot_unchanged") is True and proof.get("not_first_adoption") is True
         and proof.get("installation_base_build_id") == MANAGED_BASE and proof.get("previous_active_build_id") == MANAGED_SOURCE
         and proof.get("previous_descriptor") == source.get("source_activation")
         and proof.get("active_descriptor", {}).get("base_build_id") == MANAGED_BASE
         and proof["active_descriptor"].get("previous_build_id") == MANAGED_SOURCE
         and proof["active_descriptor"].get("active_build_id") == COMPOSITE_TARGET
         and exit_ok(terminal.get("original_installer_natural_exit")) and complete_output(terminal.get("installer_output_completion", {}))
         and all(type(terminal.get("backup_readback", {}).get(name, {}).get("files")) is int
                 and terminal["backup_readback"][name]["files"] > 0
                 and terminal["backup_readback"][name].get("hash_passes_per_file") == 1 for name in ("old-data", "old-program")),
         "release.composite_actual_late_commit_and_backup_required")
    need(all(type(original.get("counters", {}).get(key)) is int and original["counters"][key] == value for key, value in
             (("original_update_attempts", 1), ("identity_creates", 1), ("notebook_commits", 1), ("business_retries", 0), ("model_calls_issued", 0)))
         and exit_ok(original.get("baseline_natural_exit"))
         and original.get("baseline_exit_acknowledgement") == {"kind": "acknowledged", "accepted": True}
         and complete_output(original.get("baseline_output_completion", {}))
         and original.get("baseline_application_version") == manifest.get("version") == "0.1.1"
         and original.get("code_payload_changed") is True and original.get("application_version_transition_validated") is False,
         "release.composite_original_source_lifecycle_required")
    derivation = original.get("raw_worker_derivation", {})
    need(derivation.get("kind") == "raw_worker_candidate_derivation_validation"
         and derivation.get("status") == "verified_metadata_and_inventory_projection"
         and derivation.get("base_build_id") == MANAGED_SOURCE and derivation.get("base_manifest_sha256") == MANAGED_SOURCE_MANIFEST
         and derivation.get("child_build_id") == COMPOSITE_TARGET and derivation.get("child_manifest_sha256") == fresh.get("manifest_sha256")
         and derivation.get("validated_from_build_ids") == [MANAGED_BASE, MANAGED_SOURCE]
         and derivation.get("runtime_acceptance_inherited") is False and derivation.get("compatibility_runtime_validated") is False,
         "release.composite_exact_raw_worker_derivation_required")
    workers = [row for row in manifest.get("program_files", []) if row.get("path") ==
        "runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/sovits_worker.py"]
    need(len(workers) == 1 and workers[0].get("sha256") == COMPOSITE_WORKER
         and cpu_report.get("schema_version") == 1 and cpu_report.get("kind") == "internal_release_independent_fresh_cpu_acceptance"
         and (accept_known_cpu_timeout_a09 or cpu_report.get("status") == "passed" and not cpu_report.get("failure"))
         and cpu_report.get("target") == {"build_id": COMPOSITE_TARGET, "manifest_sha256": fresh["manifest_sha256"],
             "installer_sha256": compiled["sha256"], "worker_sha256": COMPOSITE_WORKER}
         and cpu_report.get("installed_worker") == workers[0] and cpu_report.get("original_upgrade_identity_readback_claimed") is False
         and cpu_report.get("counters") == {"installer_starts": 0, "app_starts": 1, "identity_creates": 1, "seed_replays": 0,
             "model_chat_calls": 0, "business_retries": 0, "normal_exit_dispatches": 0 if accept_known_cpu_timeout_a09 else 1}
         and all(type(value) is int for value in cpu_report["counters"].values())
         and (cpu_report.get("natural_exit") is None and cpu_report.get("exit_acknowledgement") is None
              and cpu_report.get("application_output_completion") is None if accept_known_cpu_timeout_a09 else
              exit_ok(cpu_report.get("natural_exit")) and cpu_report.get("exit_acknowledgement") == {"kind": "acknowledged", "accepted": True}
              and complete_output(cpu_report.get("application_output_completion", {}))) and cpu_report.get("cdp_disconnected") is True,
         "release.composite_independent_actual_target_cpu_required")
    registration = cpu_report.get("registration", {})
    identity = registration.get("identity", {})
    program = ordinary(Path(fresh["installed_program"]))
    need(registration.get("initial_identity_count") == 0 and type(registration["initial_identity_count"]) is int
         and registration.get("normal_formal_device") is True and registration.get("device_created") is True
         and registration.get("password_persisted") is False and registration.get("backup_outside_data") is True
         and registration.get("backup_bytes_equal") is True and set(identity) == {"person_id", "device_id", "workspace_id"}
         and all(isinstance(value, str) and value for value in identity.values())
         and cpu_report.get("path_observation", {}).get("program_root") == str(program)
         and ordinary(Path(cpu_report.get("application_process", {}).get("executable", ""))) == program / "yichen.exe"
         and len([row for row in cpu_report.get("processes", []) if row.get("pid") == cpu_report["application_process"].get("pid")
                  and ordinary(Path(row.get("executable", ""))) == program / "yichen.exe"
                  and (row.get("exit") is None if accept_known_cpu_timeout_a09 else exit_ok(row.get("exit")))]) == 1,
         "release.composite_fresh_identity_and_process_required")
    cpu = cpu_report.get("installed_cpu_speech", {})
    if accept_known_cpu_timeout_a09:
        validate_known_cpu_timeout_report(cpu_report)
        need(cpu.get("owner") == identity and ordinary(Path(cpu.get("data_root", ""))) == ordinary(program / "data")
             and "preservation" not in cpu, "release.known_cpu_timeout_fresh_owner_scope_changed")
    else:
        validate_cpu_runtime(cpu, "installed_fresh_cpu_speech_acceptance", identity, program, ordinary(program / "data"), "release.composite")
    need("managed_notebook_source" not in cpu
         and (accept_known_cpu_timeout_a09 or cpu.get("cpu_health_receipts_verified") is True)
         and cpu.get("voice") == "official-base" and cpu.get("mode") == "cpu_fp32" and cpu.get("num_threads") == 4
         and (accept_known_cpu_timeout_a09 or cpu.get("worker_reuse") == {"status": "verified",
             "worker_pid": cpu["worker_process"]["observed"]["pid"], "engine_loads": 1, "requests": [1, 2]})
         and cpu.get("timing_boundaries") == {"native_frontend_http_timeout_ms": 120000, "speech_service_default_timeout_ms": 45000,
             "speech_service_timeout_source": "product_source_default_not_publicly_queryable", "actual_instance_timeout_observed": False},
         "release.composite_cpu_scope_or_budget_invalid")
    primary = cpu_report.get("fresh_cpu_primary", {})
    need(primary.get("status") == "passed" and primary.get("provider_closed") is True and primary.get("provider_failed") is False
         and primary.get("model_requests") == 0 and primary.get("maximum_concurrency") == 1 and primary.get("private_key_read") is False
         and primary.get("provider_is_new_and_verifier_owned") is True and primary.get("separate_primary_save_before_tts") is True
         and isinstance(primary.get("channel_id"), str) and primary["channel_id"].startswith("internal_fresh_cpu_")
         and re.fullmatch(r"http://127\.0\.0\.1:[1-9][0-9]{0,4}/v1", str(primary.get("base_url", "")))
         and primary.get("roles_before", {}).get("primary_chat") is None
         and primary.get("roles_after") == {**primary.get("roles_before", {}), "primary_chat": {
             "enabled": True, "channel_id": primary.get("channel_id"), "model_id": primary.get("model_id")}},
         "release.composite_fresh_primary_not_local")
    configuration, reference = cpu.get("configuration_readback", {}), cpu.get("reference", {})
    need(configuration.get("requested_channel_and_other_channel_values_verified") is True and configuration.get("only_tts_role_changed") is True
         and configuration.get("roles_before") == primary["roles_after"]
         and configuration.get("roles_after") == {**configuration["roles_before"], "tts": {
             "enabled": True, "channel_id": "gpt_sovits_minimal", "model_id": "gpt_sovits_minimal_v2proplus"}}
         and re.fullmatch(r"[0-9a-f]{64}", str(cpu.get("configuration_requested_sha256", "")))
         and re.fullmatch(r"[0-9a-f]{64}", str(reference.get("content_sha256", "")))
         and type(reference.get("size_bytes")) is int and 0 < reference["size_bytes"] <= 8 * 1024 * 1024
         and reference.get("imported", {}).get("content_sha256") == reference["content_sha256"]
         and reference["imported"].get("size_bytes") == reference["size_bytes"] and reference["imported"].get("voice_id") == "official-base",
         "release.composite_fresh_configuration_or_reference_invalid")
    need([row["path"] for row in cpu_report.get("owner_http_commands", []) if row.get("method") == "POST"] ==
         ["/api/llm/channels", "/api/settings", "/api/llm/sovits/references/import", "/api/llm/channels", "/api/settings",
          "/api/test/speech/synthesize"] + ([] if accept_known_cpu_timeout_a09 else ["/api/test/speech/synthesize"]),
         "release.composite_extra_business_write")


def validate_known_cpu_exit(value, report, cpu_reference):
    target = report["application_process"]
    program = ordinary(Path(target["executable"])).parent
    need(value.get("schema_version") == 1 and value.get("kind") == "internal_release_failed_fresh_cpu_app_normal_exit"
         and value.get("status") == "passed" and value.get("original_hold") == cpu_reference
         and value.get("target") == report["target"] and value.get("target_process") == target
         and value.get("identity_binding") == report["registration"]["identity"]
         and value.get("native_binding", {}).get("build_id") == COMPOSITE_TARGET
         and ordinary(Path(value["native_binding"].get("program_root", ""))) == program
         and ordinary(Path(value["native_binding"].get("data_root", ""))) == program / "data"
         and value.get("normal_exit_dispatches") == 1
         and all(type(value.get(key)) is int and value[key] == 0 for key in ("identity_login_calls", "synthesis_calls", "configuration_writes"))
         and value.get("original_hold_unchanged") is True and value.get("original_controller_stdout_eof_observed") is False
         and value.get("exit_acknowledgement") == {"kind": "acknowledged", "accepted": True}
         and exit_ok(value.get("natural_exit")) and value["natural_exit"].get("status") == "exited"
         and value["natural_exit"].get("pid") == target["pid"] and value["natural_exit"].get("timed_out") is False
         and [row.get("command") for row in value.get("commands", [])] ==
             ["identity.auth_status", "desktop.version_maintenance", "desktop.exit_plan", "desktop.exit_confirm"]
         and all(row.get("outcome") == "succeeded" for row in value["commands"]), "release.known_cpu_timeout_independent_exit_unproven")


def read_composite_evidence(terminal_path, cpu_path, update_path, fresh_path, original, terminal, cpu_report, candidate, manifest,
                            *, accept_known_cpu_timeout_a09=False, cpu_exit_path=None):
    if accept_known_cpu_timeout_a09:
        need(digest_file(cpu_path) == KNOWN_CPU_TIMEOUT_SHA and cpu_exit_path is not None
             and digest_file(cpu_exit_path) == KNOWN_CPU_TIMEOUT_EXIT_SHA, "release.known_cpu_timeout_exact_receipts_required")
    original_ref = {"path": str(update_path), "sha256": digest_file(update_path)}
    need(terminal.get("original_hold") == original_ref
         and terminal_path.parent != update_path.parent and cpu_path.parent not in {terminal_path.parent, update_path.parent, fresh_path.parent},
         "release.composite_independent_roots_and_original_pin_required")
    source = read_managed_source_evidence(update_path, original, candidate, manifest)
    # Recheck the same transaction metadata and original late observations, not the backup bytes a second time.
    script = """const {readFileSync} = await import('node:fs');
const {collectLateTerminal} = await import(process.argv[1]);
const input = JSON.parse(readFileSync(0,'utf8'));
const proof = await collectLateTerminal(input.original,input.app,{workspace:input.workspace});
process.stdout.write(JSON.stringify({references:proof.references,commit:proof.commit,
 previous:proof.journal.activation.previous,active:proof.descriptor,inventory_sha256:proof.journal.inventory_sha256,
 counts:{'old-program':{files:proof.inventory.program.length,directories:proof.inventory.program_directories.length,hash_passes_per_file:1},
 'old-data':{files:proof.inventory.data.length,directories:proof.inventory.data_directories.length,hash_passes_per_file:1}},
 exit:proof.original_installer_natural_exit,output:proof.installer_output_completion}));"""
    checked = subprocess.run([str(plain(ROOT / "var/build-tools/node-v24.22.1-win-x64/node.exe")), "--input-type=module", "-e", script,
        (ROOT / "tools/release/settle-managed-internal-release.mjs").as_uri()], input=json.dumps({"workspace": str(ROOT),
            "original": original_ref, "app": terminal["independent_app_exit"]}),
        text=True, encoding="utf-8", capture_output=True, timeout=60, check=False,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    need(checked.returncode == 0 and len(checked.stdout) <= 1024 * 1024, "release.composite_late_control_readback_failed")
    control = json.loads(checked.stdout)
    need(control["references"] == terminal.get("input_evidence") and control["commit"] == terminal.get("commit")
         and control["previous"] == terminal["transaction_proof"]["previous_descriptor"]
         and control["active"] == terminal["transaction_proof"]["active_descriptor"]
         and control["inventory_sha256"] == terminal["transaction_proof"]["inventory_sha256"]
         and control["counts"] == terminal.get("backup_readback") and control["exit"] == terminal.get("original_installer_natural_exit")
         and control["output"] == terminal.get("installer_output_completion")
         and terminal.get("backup_verification_counters", {}).get("file_sha256_calls")
             == sum(row["files"] for row in control["counts"].values()), "release.composite_terminal_projection_changed")
    child = next(row for row in original["processes"] if row.get("executable") == original.get("input_installer"))
    diagnostic_file = update_path.parent / "actual-a02-exe-update.installer-diagnostic.ini"
    diagnostic_observation = update_path.parent / "actual-a02-exe-update.installer-diagnostic-observation.json"
    diagnostic = read_installer_diagnostic(diagnostic_file, expected_pid=child["pid"], expected_exit=0, expected_mode="update")
    observed = read_json(diagnostic_observation)
    need(observed.get("pid") == child["pid"] and observed.get("business_verdict_changed") is False
         and observed.get("facts", {}).get("status") == "observed" and observed["facts"].get("diagnostic") == diagnostic,
         "release.composite_original_diagnostic_changed")
    fresh_ref = {"path": str(fresh_path), "sha256": digest_file(fresh_path)}
    nested = cpu_report["installed_cpu_speech"]
    need(cpu_report.get("fresh") == fresh_ref and nested.get("fresh_installation_source") == {**fresh_ref,
             "build_id": manifest["build_id"], "manifest_sha256": cpu_report["target"]["manifest_sha256"],
             "installer_sha256": cpu_report["target"]["installer_sha256"], "independent_of_original_upgrade_instance": True},
         "release.composite_independent_cpu_fresh_binding_changed")
    claim_path, claim = _managed_reference(cpu_report["first_start_claim"])
    need(claim_path == ROOT / ".validation" / f"fresh-cpu-{fresh_ref['sha256']}.claim.json"
         and claim == {"schema_version": 1, "kind": "one_independent_fresh_cpu_attempt_claim", "fresh": fresh_ref,
             "evidence_root": str(cpu_path.parent), "automatic_reclaim_permitted": False}, "release.composite_fresh_cpu_claim_changed")
    need(read_json(cpu_path.parent / "fresh-cpu-primary.json") == cpu_report["fresh_cpu_primary"]
         and all(nested["reference"].get(key) == source["approved_reference"].get(key)
                 for key in ("source_path", "content_sha256", "size_bytes", "text", "language")),
         "release.composite_fresh_reference_or_primary_changed")
    if accept_known_cpu_timeout_a09:
        nested_path = scoped(Path(nested["receipt_artifact"]), ".validation")
        need(nested_path.parent == cpu_path.parent
             and read_json(nested_path) == {key: value for key, value in nested.items() if key != "receipt_artifact"},
             "release.known_cpu_timeout_nested_receipt_changed")
        independent_exit = read_json(cpu_exit_path)
        validate_known_cpu_exit(independent_exit, cpu_report, {"path": str(cpu_path), "sha256": KNOWN_CPU_TIMEOUT_SHA})
        ready_path, ready = _managed_reference(independent_exit["exit_watch_ready"], cpu_exit_path.parent)
        result_path, result = _managed_reference(independent_exit["exit_watch_result"], cpu_exit_path.parent)
        need(ready_path.name == "failed-fresh-a09.watch-ready.json" and result_path.name == "failed-fresh-a09.watch-result.json"
             and ready == {"status": "pinned", **cpu_report["application_process"]} and result == independent_exit["natural_exit"],
             "release.known_cpu_timeout_exit_watch_changed")
        audio = {"status": "failed_first_request_no_audio_or_runtime_health_pass", "receipt_sha256": digest_file(nested_path),
            "independent_normal_exit": {"path": str(cpu_exit_path), "sha256": KNOWN_CPU_TIMEOUT_EXIT_SHA}}
    else:
        audio = read_cpu_artifacts(nested, cpu_path.parent, "release.composite")
    return {**{key: source[key] for key in ("historical", "history", "derivation")},
        "original_hold": original_ref, "late_terminal": {"path": str(terminal_path), "sha256": digest_file(terminal_path)},
        "independent_app_exit": terminal["independent_app_exit"],
        "independent_fresh_cpu": {"path": str(cpu_path), "sha256": digest_file(cpu_path)}, "cpu": audio,
        "original_diagnostic_sha256": digest_file(diagnostic_file), "original_diagnostic_observation_sha256": digest_file(diagnostic_observation),
        "primary_sha256": digest_file(cpu_path.parent / "fresh-cpu-primary.json")}


def publish(candidate: Path, installer: Path, fresh_path: Path, update_path: Path, recovery_path: Path, output: Path,
            source_fresh_path: Path | None = None, external_temporary_root: Path | None = None,
            supplement_path: Path | None = None, split_cpu_path: Path | None = None,
            late_terminal_path: Path | None = None, independent_cpu_path: Path | None = None,
            accept_known_cpu_timeout_a09: bool = False, cpu_exit_path: Path | None = None):
    candidate, installer = scoped(candidate, "build"), scoped(installer, "build")
    fresh_path, update_path, recovery_path = (scoped(path, ".validation") for path in (fresh_path, update_path, recovery_path))
    output = scoped(output, "dist")
    need(output.parent == ROOT / "dist" and output.suffix.lower() == ".exe" and not output.exists()
         and not Path(str(output) + ".json").exists() and not Path(str(output) + SUFFIX).exists(), "release.create_only_dist_exe_required")
    manifest_path = candidate / "yichen-release-manifest.json"
    manifest, compiled = read_json(manifest_path), read_json(Path(str(installer) + ".json"))
    need((manifest.get("activation") or {}).get("startup_protocol", 1) == 1 and compiled.get("program_archive") is None,
         "release.v2_program_archive_requires_complete_delivery_set")
    packaging = validate_compiled_packaging(candidate, installer, compiled, root=ROOT)
    companion = companion_binding(compiled, installer, manifest)
    fresh, update, recovery = (read_json(path) for path in (fresh_path, update_path, recovery_path))
    original_update = update
    managed = update.get("kind") == MANAGED_KIND
    composite = late_terminal_path is not None or independent_cpu_path is not None
    need((not accept_known_cpu_timeout_a09 and cpu_exit_path is None)
         or accept_known_cpu_timeout_a09 and composite and cpu_exit_path is not None,
         "release.known_cpu_timeout_explicit_composite_scope_required")
    cpu_exit_path = scoped(cpu_exit_path, ".validation") if cpu_exit_path is not None else None
    need(not composite or managed and late_terminal_path is not None and independent_cpu_path is not None
         and supplement_path is None and split_cpu_path is None, "release.combination_modes_are_exclusive")
    late_terminal_path = scoped(late_terminal_path, ".validation") if late_terminal_path is not None else None
    independent_cpu_path = scoped(independent_cpu_path, ".validation") if independent_cpu_path is not None else None
    terminal = read_json(late_terminal_path) if composite else None
    independent_cpu = read_json(independent_cpu_path) if composite else None
    supplement_path = scoped(supplement_path, ".validation") if supplement_path is not None else None
    supplement = read_json(supplement_path) if supplement_path is not None else None
    need(supplement_path is None or split_cpu_path is None, "release.combination_modes_are_exclusive")
    split = read_split_stage(split_cpu_path, update_path, fresh_path, original_update, fresh) if split_cpu_path is not None else None
    exact_update = manifest.get("release_role") == "update"
    need(exact_update == (source_fresh_path is not None), "release.source_fresh_argument_mismatch")
    source_fresh_path = scoped(source_fresh_path, ".validation") if source_fresh_path is not None else fresh_path
    source_fresh = read_json(source_fresh_path) if exact_update else fresh
    if composite:
        validate_composite_reports(manifest, compiled, fresh, original_update, terminal, independent_cpu, recovery, source_fresh,
            accept_known_cpu_timeout_a09=accept_known_cpu_timeout_a09)
        managed_evidence = read_composite_evidence(late_terminal_path, independent_cpu_path, update_path, fresh_path,
            original_update, terminal, independent_cpu, candidate, manifest,
            **({"accept_known_cpu_timeout_a09": True, "cpu_exit_path": cpu_exit_path} if accept_known_cpu_timeout_a09 else {}))
    else:
        validate_reports(manifest, compiled, fresh, update, recovery, source_fresh if exact_update else None, supplement, split)
        managed_evidence = read_managed_evidence(update_path, update, candidate, manifest) if managed else None
    active_source_build = update["seals"]["baseline_build"] if managed else source_fresh["build_id"]
    active_source_manifest_sha = update["seals"]["baseline_manifest_sha256"] if managed else source_fresh["manifest_sha256"]
    if split is not None:
        update = split_stage_view(original_update, split["supplement"], split["settlement"], split["cpu"], fresh)
    if supplement is not None:
        update = committed_supplement_view(original_update, supplement)
        need(supplement_path.parent != update_path.parent, "release.independent_supplement_directory_required")
        reference = supplement["original_binding"]["original_receipt"]
        original_sha256 = digest_file(update_path)
        need(ordinary(Path(reference["path"])) == update_path and reference["sha256"] == original_sha256,
             "release.supplement_original_receipt_changed")
        claim = supplement["continuation_claim"]
        claim_path = scoped(Path(claim["path"]), ".validation")
        need(claim_path == ROOT / ".validation" / f"committed-acceptance-{original_update['commit']['session_id']}.claim.json"
             and digest_file(claim_path) == claim["sha256"]
             and read_json(claim_path) == {"schema_version": 1, "kind": "one_committed_acceptance_attempt_claim_not_result",
                 "original_binding": supplement["original_binding"], "supplement_root": str(supplement_path.parent),
                 "automatic_reclaim_permitted": False}, "release.supplement_single_attempt_claim_changed")
        references = supplement.get("input_evidence", {})
        need(set(references) == {"original_receipt", "before_receipt", "before_owner_responses", "before_native_responses",
            "after_failure", "original_conversation_intents", "original_native_intents", "original_preview", "original_locator",
            "original_commit", "original_journal", "original_active_descriptor", "selected_manifest", "original_installer_exit",
            "original_installer_diagnostic", "original_installer_diagnostic_log", "original_installer_output"},
            "release.supplement_input_evidence_incomplete")
        need(references["original_receipt"] == reference, "release.supplement_original_binding_mismatch")
        for name, item in references.items():
            path = scoped(Path(item["path"]), ".validation")
            need(set(item) == {"path", "sha256"} and re.fullmatch("[0-9a-f]{64}", item["sha256"])
                 and (original_sha256 if path == update_path else digest_file(path)) == item["sha256"],
                 "release.supplement_input_evidence_changed")
        need(read_json(supplement_path.parent / "owner-preservation-readonly.json") == supplement["readonly_preservation"]
             and read_json(supplement_path.parent / "supplement-test-configuration.json")
                 == update["owner_readback"]["after"]["explicit_test_configuration_changes"],
             "release.supplement_preservation_artifacts_changed")
        cpu = supplement["installed_cpu_speech"]
        cpu_path = scoped(Path(cpu["receipt_artifact"]), ".validation")
        need(cpu_path.parent == supplement_path.parent and read_json(cpu_path) == {k: v for k, v in cpu.items() if k != "receipt_artifact"},
             "release.supplement_cpu_receipt_changed")
        for attempt in cpu["attempts"]:
            audio = scoped(Path(attempt["audio_artifact"]), ".validation")
            need(audio.parent == supplement_path.parent and digest_file(audio) == attempt["audio_sha256"],
                 "release.supplement_cpu_audio_changed")
        output_observation = read_json(Path(references["original_installer_output"]["path"]))
        child = next(row for row in original_update["processes"] if row["executable"] == original_update["input_installer"])
        exit_observation = read_json(Path(references["original_installer_exit"]["path"]))
        need(exit_observation.get("kind") == "original_installer_process_observation"
             and exit_observation.get("event") == "process-exit" and exit_observation.get("pid") == child["pid"]
             and ordinary(Path(exit_observation.get("executable", ""))) == installer
             and exit_observation.get("facts") == supplement["original_installer_natural_exit"],
             "release.supplement_original_exit_changed")
        need(output_observation.get("kind") == "original_installer_process_observation"
             and output_observation.get("event") == "output-completion" and output_observation.get("pid") == child["pid"]
             and output_observation.get("facts") == supplement["installer_output_completion"],
             "release.supplement_original_output_changed")
        diagnostic = read_installer_diagnostic(Path(references["original_installer_diagnostic_log"]["path"]),
            expected_pid=child["pid"], expected_exit=0, expected_mode="update")
        observed = read_json(Path(references["original_installer_diagnostic"]["path"]))
        need(observed.get("facts", {}).get("diagnostic") == diagnostic,
             "release.supplement_original_diagnostic_changed")
    runtime = temporary_root(external_temporary_root) if external_temporary_root is not None else None
    if runtime is not None:
        need(runtime.is_dir(), "release.temporary_root_unavailable")
    if exact_update:
        need(ordinary(Path(compiled["source_root"])) == candidate and ordinary(Path(compiled["output"])) == installer
             and ordinary(Path(fresh["candidate"])) == candidate and ordinary(Path(fresh["installer"])) == installer
             and ordinary(Path(update["candidate"])) == candidate and ordinary(Path(update["input_installer"])) == installer,
             "release.published_target_binding_invalid")
    if fresh.get("temporary_root") is not None:
        need(runtime is not None and ordinary(Path(fresh["temporary_root"])) == runtime
             and ordinary(Path(fresh["installed_program"])) == runtime / "installed-release",
             "release.target_fresh_temporary_root_mismatch")
    else:
        need(ordinary(Path(fresh["installed_program"])) == fresh_path.parent / "installed-baseline",
             "release.target_fresh_root_mismatch")
    need(digest_file(manifest_path) == fresh["manifest_sha256"], "release.baseline_manifest_changed")
    need(update["input_receipts"]["fresh"]["sha256"] == digest_file(source_fresh_path), "release.source_fresh_receipt_changed")
    if exact_update:
        need(ordinary(Path(update["input_receipts"]["fresh"]["path"])) == source_fresh_path,
             "release.source_fresh_path_changed")
        source_compiled = read_json(Path(str(scoped(Path(source_fresh["installer"]), "build")) + ".json"))
        need(source_compiled.get("status") == "compiled_not_runtime_accepted"
             and source_compiled.get("build_id") == source_fresh["build_id"]
             and source_compiled.get("sha256") == source_fresh["installer_sha256"]
             and source_compiled.get("cpu_data_companion") == source_fresh.get("cpu_data_companion"), "release.source_installer_binding_changed")
    for path, report in [(fresh_path, fresh)] + ([(source_fresh_path, source_fresh)] if exact_update else []):
        for row in report["steps"]:
            need(read_json(path.parent / f"{row['name']}.exit.json") == row, "release.fresh_process_receipt_changed")
        if report.get("cpu_data_companion") is not None:
            from installer_cpu_companion import cpu_readiness
            need(cpu_readiness(read_json(path.parent / "cpu-required-files.stdout.log"), report["cpu_data_companion"])
                 == report.get("cpu_dependency_readiness"), "release.cpu_required_files_report_changed")
    commit = terminal["commit"] if composite else update["commit"]
    backup = runtime / "backup" if exact_update and runtime is not None else update_path.parent / "backup"
    plain(backup)
    if exact_update:
        need(ordinary(Path(update["backup_root"])) == backup, "release.backup_root_mismatch")
    journal_path = ordinary(Path(commit["journal_path"]))
    session_id = commit.get("session_id")
    need(isinstance(session_id, str) and len(session_id) == 64 and all(char in "0123456789abcdef" for char in session_id)
         and journal_path.is_relative_to(backup)
         and journal_path == backup / f"yichen-upgrade-{session_id}" / "maintenance-journal.json",
         "release.journal_outside_attempt")
    journal = read_json(journal_path)
    raw_result = read_json(backup / "installer-result.json")
    started = read_json(backup / "installer-result.started.json")
    descriptor = read_json(scoped(Path(update["installation"]) / "active-release.json", ".validation"))
    need(raw_result == commit and started["session_id"] == journal["request"]["session_id"] == commit["session_id"]
         and journal["phase"] == commit["phase"] == "activated_without_data_migration"
         and journal["activation"]["candidate"] == descriptor
         and descriptor["active_build_id"] == commit["active_build_id"]
         and descriptor["base_build_id"] == journal["activation"]["previous"]["base_build_id"]
         and (not exact_update or (journal["activation"]["previous"]["active_build_id"]
                                  or journal["activation"]["previous"]["base_build_id"]) == active_source_build)
         and (exact_update or descriptor["base_build_id"] == manifest["build_id"])
         and journal["program_only_validation"]["data_snapshot_unchanged"] is True
         and journal["owner_validation"] is None, "release.durable_transaction_changed")
    inventory = journal_path.parent / "backup-inventory.json"
    need(digest_file(inventory) == journal["inventory_sha256"], "release.backup_inventory_changed")
    probe_path = scoped(Path(update["candidate"]), "build") / "yichen-release-manifest.json"
    probe = read_json(probe_path)
    need(digest_file(probe_path) == update["seals"]["candidate_manifest_sha256"]
         and probe["release_role"] == ("update" if exact_update else "upgrade_probe") and probe["version"] == manifest["version"]
         and (probe == manifest if exact_update else probe["program_files"] == manifest["program_files"]),
         "release.target_scope_changed")
    if exact_update:
        # The durable request pins the pre-update active slot, or the base before first adoption.
        source_path = scoped(Path(journal["request"]["program_root"]), ".validation") / "yichen-release-manifest.json"
        source_manifest = read_json(source_path)
        need(digest_file(source_path) == active_source_manifest_sha
             and source_manifest["build_id"] == active_source_build
             and source_manifest["release_channel"] == "internal" and source_manifest["release_role"] in {"baseline", "update"}
             and source_manifest["package_profile"] == "internal" and source_manifest["distribution"] == "portable-release"
             and source_manifest["temporary_auth_bypass_capable"] is False
             and source_manifest["version"] == update["baseline_application_version"]
             and update["application_version_transition_validated"] is (source_manifest["version"] != manifest["version"])
             and update["code_payload_changed"] is (source_manifest["program_files"] != manifest["program_files"]),
             "release.exact_source_same_contract_required")
        owner_transition = validate_owner_transition(source_manifest, manifest, journal, update, active_source_manifest_sha)
        if managed:
            need(owner_transition == "same_contract" and journal["activation"]["previous"] == update["managed_source"]["source_activation"]
                 and descriptor == (terminal if composite else update)["transaction_proof"]["active_descriptor"]
                 and source_manifest["maintenance"] == manifest["maintenance"], "release.managed_persistent_contract_changed")
    recovery_log = recovery_path.parent / "maintenance-contracts.stdout.log"
    recovery_text = recovery_log.read_text(encoding="utf-8")
    need(digest_file(recovery_log) == recovery["stdout_sha256"]
         and all(f"::{name} ... ok" in recovery_text for name in REQUIRED),
         "release.recovery_log_changed")
    owner_hashes = {}
    for stage in (() if managed else ("before", "after")):
        owner = update["owner_readback"][stage]
        inherited = update.get("owner_readback_evidence", {}).get(stage, {}).get("receipt_path") if exact_update else None
        after_root = split["supplement_path"].parent if split is not None else supplement_path.parent if supplement_path is not None else update_path.parent
        owner_receipt = (after_root / "owner-readback-after.json" if stage == "after" else
                         scoped(Path(inherited), ".validation") if inherited else update_path.parent / "owner-readback-before.json")
        need(stage == "before" or owner_receipt.parent == after_root, "release.after_owner_receipt_outside_attempt")
        artifact = scoped(Path(owner["owner_response_artifact"]), ".validation")
        need(artifact.parent == owner_receipt.parent and read_json(owner_receipt) == owner,
             "release.owner_receipt_binding_changed")
        original = read_json(artifact)
        need(original.get("kind") == "original_synthetic_owner_responses" and original.get("version") == 1
             and original.get("phase") == stage and isinstance(original.get("responses"), (dict, list))
             and len(original["responses"]) > 0, "release.original_owner_responses_required")
        owner_hashes[stage] = {"receipt_sha256": digest_file(owner_receipt), "responses_sha256": digest_file(artifact)}
        if exact_update:
            native_artifact = scoped(Path(owner["native_owner_response_artifact"]), ".validation")
            native = read_json(native_artifact)
            identity = owner["native_persistent_owners"]["normal_identity"]
            need(native_artifact.parent == owner_receipt.parent and native.get("kind") == "native_persistent_owner_readback"
                 and native.get("version") == 1 and native.get("status") == "passed" and native.get("identity") == identity
                 and identity.get("build_id") == (source_fresh["build_id"] if stage == "before" else manifest["build_id"]),
                 "release.native_owner_source_target_binding_changed")
            owner_hashes[stage]["native_responses_sha256"] = digest_file(native_artifact)
    limitations = dict(LIMITS)
    if exact_update and not managed:
        before = update["owner_readback"]["before"]["native_persistent_owners"]["normal_identity"]
        after = update["owner_readback"]["after"]["native_persistent_owners"]["normal_identity"]
        need(all(isinstance(before.get(key), str) and before[key] and before[key] == after.get(key)
                 for key in ("person_id", "device_id", "workspace_id"))
             and (before["process"]["pid"], before["process"]["creation_ticks_utc"])
                != (after["process"]["pid"], after["process"]["creation_ticks_utc"]),
             "release.same_original_owner_new_process_required")
        limitations.update(initial_installation="actual_target_fresh_without_previous_test_data",
                            validated_update_scope="same_owner_contract_exact_build_program_transaction",
                            code_payload_changed=update["code_payload_changed"],
                            application_version_transition_validated=update["application_version_transition_validated"],
                            validated_from_build_ids=[source_fresh["build_id"]])
        if owner_transition == "a07_empty_meme_catalog_schema_0_to_1":
            limitations.update(validated_update_scope="exact_a07_program_transaction_deferred_empty_meme_initialization",
                               persistent_owner_catalog_transition=owner_transition,
                               owner_contracts_unchanged=False, deferred_empty_meme_initialization_completed=False,
                               meme_library_nonempty_upgrade_validated=False,
                               webview_catalog_projection="top_level_release_version_only",
                               reviewed_approval_source_bindings=["s0247", "s0252", "s0253"])
        elif owner_transition == "a08_20261104_multimedia_chart_declaration":
            limitations.update(validated_update_scope="exact_a08_reviewed_multimedia_chart_declaration_program_transaction",
                               persistent_owner_catalog_transition=owner_transition,
                               owner_contracts_unchanged=False, data_migration_performed=False,
                               source_catalog_sha256="be140773b031d83eb1108979fff898ca9e6e0192940c33fe62273d0713b46ac9",
                               reviewed_added_owner="beichen.multimedia", reviewed_chart_source_path="artifacts/data-chart/{hash}/sources/{hash}.json",
                               admission_scope="this_exact_old_source_and_trusted_declaration_delta_not_a_future_or_new_install_policy")
        elif owner_transition == "managed_20261106_external_state_declaration":
            limitations.update(_managed_declaration_limitations(source_manifest["maintenance"]["persistent_owner_catalog"]))
        else:
            need(owner_transition == "same_contract", "release.owner_transition_not_admitted")
    if managed and not composite:
        limitations.update(validated_update_scope="exact_a08_to_raw_worker_a09_new_identity_notebook_and_cpu",
            code_payload_changed=True, application_version_transition_validated=False,
            validated_from_build_ids=manifest["activation"]["validated_from_build_ids"],
            actual_update_source_build_id=MANAGED_SOURCE, installation_base_build_id=MANAGED_BASE,
            persistent_contract_reuse="exact_raw_worker_derivation_inventory_and_unchanged_maintenance_contract",
            original_a07_to_a08_preservation="immutable_historical_owner_subphases_only",
            a07_to_a09_direct_update_executed=False, new_run_original_identity_relogin_claimed=False,
            new_run_full_owner_readback_performed=False, original_hold_receipts_preserved=True)
    if composite:
        limitations.update(validated_update_scope="exact_a08_to_a09_late_program_transaction_plus_historical_owner_and_independent_fresh_cpu",
            code_payload_changed=True, application_version_transition_validated=False,
            validated_from_build_ids=manifest["activation"]["validated_from_build_ids"],
            actual_update_source_build_id=MANAGED_SOURCE, installation_base_build_id=MANAGED_BASE,
            persistent_contract_reuse="exact_raw_worker_derivation_inventory_and_unchanged_maintenance_contract",
            original_a07_to_a08_preservation="immutable_historical_owner_subphases_only",
            a07_to_a09_direct_update_executed=False, original_hold_receipts_preserved=True,
            new_run_original_identity_relogin_claimed=False, managed_notebook_after_readback_performed=False,
            new_run_full_owner_readback_performed=False, original_upgraded_instance_cpu_verified=False,
            independent_target_fresh_cpu_verified=True, other_installation_layouts_cpu_validated=False,
            original_transaction_data_preservation_scope="cold_stop_to_activation_snapshot_only_not_later_authenticated_owner_readback")
    receipt = {"schema_version": 1, "kind": "accepted_internal_raw_worker_composite_release" if composite else
               "accepted_internal_managed_notebook_release" if managed else
               "accepted_internal_exact_source_release" if exact_update else "accepted_internal_fresh_baseline_release", "version": manifest["version"],
               "channel": "internal", "build_id": manifest["build_id"], "manifest_sha256": fresh["manifest_sha256"],
               "installer_sha256": compiled["sha256"], "limitations": limitations,
               "packaging_recipe": packaging["binding"], "packaging_provenance": packaging["record"],
               "owner_readback": ("immutable_a07_to_a08_history_plus_original_a08_to_a09_late_transaction_and_independent_fresh_cpu_no_new_owner_after" if composite else
                                  "new_managed_identity_notebook_and_cpu_with_immutable_historical_owner_evidence" if managed else
                                  "original_before_and_passed_a03_owner_subphases_with_separate_fresh_cpu" if split is not None else
                                  "original_before_and_independent_committed_supplement_after" if supplement is not None
                                  else "separate_normal_owner_hooks_bound_in_actual_update_receipt"),
               "owner_evidence_sha256": owner_hashes,
               "evidence_sha256": {"fresh": digest_file(fresh_path), "update": digest_file(update_path), "recovery": digest_file(recovery_path)}}
    if supplement is not None:
        limitations.update(post_commit_verification="independent_supplement_original_hold_retained",
                           original_notebook_auth_epoch_comparison="not_recorded_not_compared",
                           test_configuration_changed_after_preservation=True)
        receipt["evidence_sha256"]["committed_acceptance_supplement"] = digest_file(supplement_path)
        receipt["update_acceptance"] = {"mode": "original_committed_hold_plus_independent_supplement",
            "original_status": original_update["status"], "original_stage": original_update["stage"],
            "original_receipt_changed": False, "supplement_receipt": str(supplement_path),
            "original_notebook_auth_epoch": {"retained": False, "compared": False},
            "explicit_test_configuration_changes": update["owner_readback"]["after"]["explicit_test_configuration_changes"]}
    if split is not None:
        worker = next(row for row in manifest["program_files"] if row["path"] ==
            "runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/sovits_worker.py")
        need(split["cpu"].get("original_worker") == worker
             and worker["sha256"] == "9504861b8390116ce5e35f6ec5e0e87ced08f1b4196ab84a19f512f56564dd19",
             "release.split_original_a08_worker_changed")
        limitations.update(post_commit_verification="passed_historical_owner_subphases_plus_independent_short_fresh_cpu",
                           original_upgraded_instance_cpu_verified=False, independent_short_flat_cpu_verified=True,
                           other_installation_layouts_cpu_validated=False, original_notebook_auth_epoch_comparison="not_recorded_not_compared",
                           known_deferred_issue="deep_installation_native_extension_import_failure",
                           test_configuration_changed_after_preservation=True)
        receipt["update_acceptance"] = {"mode": "same_artifact_split_stage_acceptance", "original_status": original_update["status"],
            "supplement_status": split["supplement"]["status"], "original_receipts_changed": False,
            "historical_upgrade_source_build_id": original_update["seals"]["baseline_build"],
            "historical_upgrade_target_build_id": original_update["seals"]["candidate_build"],
            "cpu_program_root": split["cpu"]["path_observation"]["program_root"],
            "cpu_identity_is_original_upgraded_identity": False,
            "explicit_test_configuration_changes": split["supplement"]["owner_readback"]["after"]["explicit_test_configuration_changes"]}
        receipt["evidence_sha256"].update(split_stage_cpu=digest_file(split["cpu_path"]),
            original_instance_settlement=digest_file(split["settlement_path"]), historical_owner_supplement=digest_file(split["supplement_path"]))
    if exact_update:
        receipt["evidence_sha256"]["source_fresh"] = digest_file(source_fresh_path)
        receipt["source_build_id"] = active_source_build
    if managed:
        receipt["installation_base_build_id"] = MANAGED_BASE
        receipt["source_fresh_role"] = "installation_base_artifact_not_active_source_identity"
        receipt["managed_acceptance"] = managed_evidence
    if composite:
        receipt["evidence_sha256"].update(late_terminal=digest_file(late_terminal_path), independent_fresh_cpu=digest_file(independent_cpu_path))
        receipt["update_acceptance"] = {"mode": "strict_raw_worker_historical_late_terminal_independent_fresh_cpu_composition",
            "original_status": original_update["status"], "original_stage": original_update["stage"], "original_receipt_changed": False,
            "late_terminal_status": terminal["status"], "independent_fresh_cpu_status": independent_cpu["status"],
            "original_managed_identity_relogin_claimed": False, "notebook_after_readback_performed": False}
    if accept_known_cpu_timeout_a09:
        receipt.update(kind="accepted_internal_release_with_known_cpu_timeout", status="accepted_with_known_cpu_timeout", runtimeCPU_passed=False)
        limitations.update(independent_target_fresh_cpu_verified=False, installed_runtime_cpu_verified=False,
            known_cpu_timeout_user_approved_for_this_release_only=True, cpu_investigation_fix_deferred_to_next_package=True)
        receipt["known_cpu_timeout_approval"] = {"scope": "exact_a09_a02_first_installed_cpu_request_45088ms_409_speech_inference_timed_out_only",
            "approval_source": "explicit_user_instruction_in_current_release_conversation_20261103",
            "approved_for_this_release": True, "fix_merge_target": "next_package_not_this_frozen_artifact",
            "failure_receipt": {"path": str(independent_cpu_path), "sha256": KNOWN_CPU_TIMEOUT_SHA},
            "independent_app_exit": {"path": str(cpu_exit_path), "sha256": KNOWN_CPU_TIMEOUT_EXIT_SHA},
            "target": independent_cpu["target"], "observed_failure": independent_cpu["installed_cpu_speech"]["http_failure"],
            "first_synthesis_elapsed_ms": independent_cpu["installed_cpu_speech"]["attempts"][0]["synthesis_elapsed_ms"],
            "runtimeCPU_passed": False, "second_request_performed_in_original_attempt": False,
            "automatic_retry_performed": False, "preseal_or_later_diagnostic_used_as_runtime_pass": False}
        receipt["evidence_sha256"]["failed_cpu_independent_normal_exit"] = KNOWN_CPU_TIMEOUT_EXIT_SHA
    if companion is not None:
        receipt["cpu_data_companion"] = companion
        receipt["cpu_dependency_readiness"] = fresh["cpu_dependency_readiness"]
        receipt["distribution_files_must_stay_together"] = [output.name, output.name + SUFFIX]
        # Stage both halves before publishing either. Publish data first; an EXE never intentionally precedes its data.
        data_output = Path(str(output) + SUFFIX)
        data_temporary = _stage_bound_file(Path(str(installer) + SUFFIX), data_output, companion["sha256"], companion["length"],
                                           "release.cpu_companion_changed_during_publication")
    temporary = _stage_bound_file(installer, output, compiled["sha256"], compiled["length"], "release.installer_changed_during_publication")
    if companion is not None:
        os.link(data_temporary, data_output)
        data_temporary.unlink()
    # link() is create-only on Windows and POSIX; an unrelated release cannot be overwritten.
    os.link(temporary, output)
    temporary.unlink()
    write_new_json(Path(str(output) + ".json"), receipt)
    print(f"release.internal_published:{output.name}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("candidate-root", "installer", "fresh-receipt", "update-receipt", "recovery-receipt", "output"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    parser.add_argument("--source-fresh-receipt", type=Path,
                        help="required for role=update; old source fresh evidence, separate from the published target fresh")
    parser.add_argument("--temporary-root", type=Path,
                        help="explicit normal user Temp child containing installed-release and the independent backup")
    parser.add_argument("--committed-acceptance-supplement", type=Path,
                        help="independent post-commit acceptance; never changes the original HOLD receipt")
    parser.add_argument("--split-stage-cpu-receipt", type=Path,
                        help="same a08 historical owner subphases plus independent first-start short-layout CPU; old HOLD remains")
    parser.add_argument("--managed-late-terminal-receipt", type=Path,
                        help="independent read-only closure of the original a08-to-a09 timed-out transaction, not a managed owner pass")
    parser.add_argument("--independent-fresh-cpu-receipt", type=Path,
                        help="requires the paired late terminal receipt and actual successful CPU on the exact target fresh artifact")
    parser.add_argument("--accept-known-cpu-timeout-a09", action="store_true",
                        help="explicit current-user approval of the one pinned first CPU timeout, never a runtime CPU pass")
    parser.add_argument("--independent-cpu-exit-receipt", type=Path,
                        help="required only with the exact a09 timeout approval; independent normal exit of that original failed CPU App")
    parser.add_argument("--execute", action="store_true", required=True)
    args = parser.parse_args()
    publish(args.candidate_root, args.installer, args.fresh_receipt, args.update_receipt, args.recovery_receipt, args.output,
            args.source_fresh_receipt, args.temporary_root, args.committed_acceptance_supplement, args.split_stage_cpu_receipt,
            args.managed_late_terminal_receipt, args.independent_fresh_cpu_receipt,
            args.accept_known_cpu_timeout_a09, args.independent_cpu_exit_receipt)
