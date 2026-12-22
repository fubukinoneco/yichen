"""Run the bounded real-filesystem maintenance acceptance without an App or user Data."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat

from release_provenance import rows, scoped
from release_source_inputs import HEX, ROOT, _decode_json, plain, snapshot, write_new_json
from verify_internal_release_fresh import StepObservationFailure, owned, run_step


REQUIRED = ["internal_baseline_is_fresh_only_and_exact_probe_preserves_nonempty_owner_material",
            "internal_release_rejects_test_sources_probe_sources_and_schema_changes_even_if_allowlisted",
            "internal_interrupted_activation_recovers_the_previous_pointer_without_restoring_or_erasing_data"]
V1_REQUIRED = tuple(f"transaction::activation_tests::{name}" for name in REQUIRED)
V2_REQUIRED = (
    *V1_REQUIRED,
    "cold::tests::internal_modern_v2_cold_stop_only_probes_bound_startup_files",
    "cold::tests::internal_modern_cold_stop_refuses_shared_launcher_and_sidecar_handles_with_diagnostics",
    "cold::tests::internal_modern_v2_backup_only_excludes_bound_webview_members_and_checks_opaque_data",
    "cold::tests::internal_browser_module_v2_cold_stop_requires_old_fixed_runtime_release_without_profile_access",
    "cold::tests::internal_browser_module_v2_cold_and_copy_skip_only_exact_retired_entries_and_new_udf",
    "transaction::legacy_browser_cleanup::tests::internal_browser_module_v2_retirement_preserves_legacy_data_without_opening_it",
    "transaction::legacy_browser_cleanup::tests::internal_browser_module_v2_retirement_never_mutates_substituted_roots",
    "transaction::legacy_browser_cleanup::tests::internal_browser_module_v2_retirement_receipts_keep_historical_cleanup_readable",
    "transaction::activation_tests::internal_browser_module_v2_first_switch_commits_without_mutating_retained_sources",
    "transaction::activation_tests::internal_browser_module_v2_same_contract_updates_keep_new_udf_opaque_for_both_backup_formats",
    "data_scope::tests::internal_identity_webview_cache_scope_only_omits_reviewed_live_members",
    "data_scope::tests::internal_identity_webview_v2_adds_only_the_exact_no_vary_search_directory",
    "data_scope::tests::internal_identity_webview_v3_adds_only_exact_shared_dictionary_database_files",
    "manifest::p17_bootstrap::tests::internal_reviewed_release_lineage_preserves_prior_rows_and_pins_current_catalog",
    "manifest::p17_bootstrap::tests::internal_support_log_projection_preserves_all_other_owner_contracts",
    "transaction::activation_tests::internal_p17_recovery_preserves_live_identity_webview_disk_cache",
    "transaction::activation_tests::internal_p17_direct_upgrade_and_recovery_preserve_unreadable_webview_cache",
    "transaction::activation_tests::internal_p17_direct_upgrade_rejects_unreadable_unknown_webview_members",
    "transaction::tests::internal_modern_v2_inventory_scope_is_explicit_and_fail_closed",
    "transaction::tests::internal_modern_v2_inventory_preserves_historical_no_vary_search_members",
    "transaction::tests::internal_modern_v2_inventory_preserves_historical_shared_dictionary_members",
    "transaction::activation_tests::internal_upgrade_preserves_half_cleaned_v1_history_with_free_short_slot",
    "transaction::activation_tests::internal_upgrade_rotates_two_full_slots_after_committed_retention_warning",
    "transaction::retention::internal_retirement_diagnostic_output_failure_does_not_propagate",
)
KIND = "internal_maintenance_synthetic_gate"
V2_SCOPE = "modern_v2_cold_stop_and_reviewed_identity_webview_cache_preservation"
LABEL = "maintenance-contracts"
V2_COMMAND = ("cargo", "test", "-p", "yichen-maintenance", "--lib", "--locked", "--offline", "internal_", "--", "--format", "pretty")
MODEL_LOCK = "architecture/windows_builtin_model_assets.json"
DATA_GUARD = "tools/release/release_data_guard.py"
ROLLING_GATE = "tools/release/release_upgrade_sources.py"
MANUAL_BACKUP = "apps/yichen-maintenance/src/upgrade_backups.rs"
MANUAL_REQUIRED = tuple(
    f"transaction::activation_tests::manual_upgrade_backups::manual_backup_{name}" for name in (
        "explicit_consent_preserves_control_live_data_and_next_rotation",
        "proves_expiry_through_a_compact_retired_intermediate",
        "fails_closed_on_pending_unknown_and_damaged_survivor",
        "preserves_an_incomplete_removal_and_never_replays",
    )
) + (
    "transaction::activation_tests::local_023_to_024::rolling_setup_fixture::direct::manual_backup_archive_receipts_distinguish_expired_from_current_after_026",
    "transaction::activation_tests::local_023_to_024::rolling_setup_fixture::direct::manual_backup_rejects_survivor_damage_before_the_program_certificate",
)
DATA_REQUIRED = (
    "updates::github::public_023_rehearsal::public_same_contract_signed_delta_keeps_both_identities_and_their_cold_backup",
    "updates::delta_acquire::tests::merged_range_authenticates_every_member_and_never_retries_a_digest_mismatch",
    "updates::delta_acquire::tests::retry_budget_is_shared_and_exhaustion_does_not_skip_a_signed_member",
    "transaction::activation_tests::resource_data_injected_candidate_and_fresh_target_are_rejected_without_writes",
    "transaction::activation_tests::resource_data_update_payload_is_rejected_before_backup_or_activation",
    "transaction::activation_tests::resource_data_is_not_snapshotted_or_touched_by_program_only_update",
    "transaction::tests::security_stage_failure_preserves_active_program_and_data_before_any_clear",
    "transaction::tests::interrupted_replacement_restores_entire_program_and_data_and_preserves_failure",
    "copy_security::tests::copy_security_preserves_excluded_data_writer_and_container_dacls",
)
ROLLING_REQUIRED = tuple(
    f"transaction::activation_tests::local_023_to_024::internal_rolling_upgrade_{name}"
    for name in ("preserves_local_024_recovery_and_continues", "restores_protected_slots_after_failure",
                 "keeps_committed_ordinary_slots_after_cleanup_interruption", "never_retires_against_a_substituted_result",
                 "reserves_candidate_before_parking_the_previous_slot",
                 "recovers_after_publishing_pending_before_slot_or_selector",
                 "rejects_unproved_protected_material", "accepts_fresh_and_a25_predecessors",
                 "rotates_full_a25_without_touching_flat_local_recovery")
) + tuple(
    f"transaction::activation_tests::local_023_to_024::rolling_scope::internal_rolling_upgrade_{name}"
    for name in ("recovers_repeated_interruption_of_the_same_selector_restore",
                 "keeps_torn_restore_retries_inside_the_bound_session",
                 "retries_a_torn_data_volume_stage_without_adopting_prior_bytes",
                 "refuses_substituted_data_staging_or_mismatched_security_before_writing",
                 "rejects_orphan_pending_stage_before_backup", "isolates_unfinished_selector_bytes_from_live_installation",
                 "uses_new_slot_inheritance_not_parent_acl_equality", "rereads_bound_data_before_resolving_a_changed_locator")
) + tuple(
    f"transaction::setup_recovery::tests::installer_setup_recovery_{name}"
    for name in ("rolls_back_only_the_uncommitted_attempt_before_or_after_slot_install",
                 "finishes_commit_without_rollback_or_reinstall",
                 "finishes_interrupted_rollback_without_replaying_terminal_moves",
                 "rejects_foreign_or_torn_control_and_refuses_replayed_review",
                 "refuses_wrong_helper_missing_or_corrupt_split_media")
) + (
    "manifest::local_026::tests::local_setup_026_requires_both_separate_reviews_and_the_exact_pair",
    "transaction::activation_tests::local_023_to_024::rolling_setup_fixture::direct::internal_rolling_setup_q1_direct_to_026_without_a25",
    "transaction::activation_tests::local_023_to_024::rolling_setup_fixture::direct::internal_rolling_setup_a07_root_retires_022_then_q1_direct_to_026",
    "transaction::activation_tests::local_023_to_024::rolling_setup_fixture::direct::internal_rolling_setup_q1_retains_022_warning_and_023_recovery_together",
    "transaction::activation_tests::local_023_to_024::rolling_setup_fixture::direct::internal_rolling_setup_q1_warning_never_waives_recovery_helper_verification",
    "transaction::activation_tests::local_023_to_024::rolling_setup_fixture::direct::internal_rolling_setup_a25_direct_to_026",
    "updates::github::tests::setup_026_retained_public_listing_is_neither_a_signed_offer_nor_current",
    "updates::github::tests::signed_older_latest_is_no_signed_successor_not_current",
    "updates::github::tests::setup_026_repair_has_no_remote_lookup_or_offer",
    "updates::github::public_023_rehearsal::delta_rolling::internal_rolling_delta_setup_026_to_027_to_028_recovers_on_protected_full_slots",
    "updates::github::public_023_rehearsal::delta_rolling::internal_rolling_delta_after_protected_q1_warning_rotates_only_new_ordinary_backups",
    "copy_security::tests::private_data::cold_privacy_first_copy_and_final_member_dacls_are_distinct",
    "copy_security::tests::private_data::cold_privacy_rejects_changed_ancestors_and_existing_targets",
    "transaction::activation_tests::cold_copy_privacy::cold_privacy_regular_backup_stops_private_before_activation",
    "transaction::activation_tests::cold_copy_privacy::cold_privacy_special_recovery_leaves_interrupted_stage_private",
    "transaction::activation_tests::local_023_to_024::setup_resume::installer_setup_recovery_preserves_original_q1_protected_objects_before_and_after_commit",
    "installer_upgrade::cli::tests::protected_retention_ini_keeps_ordinary_backup_transport_compatible",
    "installer_upgrade::tests::internal_setup_confirms_pre_selector_data_only_flat_rollback",
    "installer_upgrade::tests::internal_setup_refuses_unproved_pre_selector_data_only_flat_rollback",
    "updates::network::tests::policy_is_read_only_until_saved_and_compare_and_set_is_installation_bound",
    "updates::network::tests::torn_preference_does_not_block_a_new_save_or_damage_the_other_installation",
    "updates::network::tests::unknown_staging_is_not_activated_or_replaced",
    "updates::network::tests::data_preference_will_not_follow_hard_links_or_write_during_recovery",
    "updates::network::tests::system_proxy_never_silently_bypasses_automatic_configuration",
    "updates::network::tests::system_proxy_uses_https_mapping_and_no_proxy_rules_only_for_release_origins",
    "updates::network::tests::release_client_uses_the_stored_proxy_without_exposing_credentials_or_falling_back",
    "managed::download::tests::release_request_distinguishes_timeout_before_headers_from_a_stalled_body",
    "updates::desktop::tests::system_proxy_failure_explains_the_next_choice_without_disclosing_settings",
)
SPLIT_MODEL_REQUIRED = (
    "builtin_models::tests::complete_fresh_install_materializes_stock_only_at_the_installation_model_root",
    "builtin_models::tests::selected_framework_start_does_not_move_or_repopulate_legacy_models",
    "builtin_models::tests::managed_slot_model_move_can_restore_a_partial_move_and_never_touches_inactive_flat_files",
    "builtin_models::tests::installed_flat_framework_ignores_only_the_independent_model_root",
    "transaction::activation_tests::data_only_framework_archive_moves_models_and_preserves_absence_before_activation",
    "transaction::activation_tests::data_only_framework_archive_rollback_moves_the_original_model_back",
    "transaction::activation_tests::data_only_retirement_preserves_backup_when_parked_material_or_prior_consent_changes",
    "repair::tests::model_repair_is_separate_and_only_selected_leaves_are_read_after_final_approval",
    "builtin_model_download::tests::verified_upstream_archive_emits_only_the_exact_pinned_member",
)
SUMMARY = re.compile(r"test result: ok\. ([1-9][0-9]*) passed; 0 failed; 0 ignored; 0 measured; "
                     r"[0-9]+ filtered out; finished in [0-9]+(?:\.[0-9]+)?s")
TEST_OK = re.compile(r"test ([a-zA-Z0-9_:]+) \.\.\. ok")
PROOF_KEYS = {"schema_version", "kind", "status", "scope", "source_inputs_sha256", "receipt_sha256", "stdout_sha256",
              "test_count", "candidate_build_id", "candidate_manifest_sha256"}


def execute(evidence: Path):
    """The historical startup-protocol-1 recovery receipt."""
    evidence = owned(evidence, ".validation")
    evidence.mkdir()
    report = {"schema_version": 1, "kind": "internal_maintenance_synthetic_gate", "status": "running",
              "required_tests": REQUIRED, "real_user_data_opened": False, "application_starts": 0,
              "boundary": "Real isolated Windows files/security/backup/pointer/recovery; inert owner payload, not authenticated owner readback."}
    try:
        report["process"] = run_step(evidence, LABEL, list(V2_COMMAND), {0})
        raw = _read_bound(evidence / f"{LABEL}.stdout.log", 4 * 1024**2)
        _native_passes(raw, V1_REQUIRED)
        report["stdout_sha256"] = hashlib.sha256(raw).hexdigest()
        report["status"] = "passed"
    finally:
        if report["status"] != "passed":
            report["status"] = "HOLD_failed_or_unknown_no_replay"
        write_new_json(evidence / "receipt.json", report)
    print(report["status"])


def _ntfs_required(root: Path):
    if os.name != "nt" or not re.fullmatch(r"[a-zA-Z]:", root.drive):
        raise ValueError("release.maintenance_gate_local_ntfs_required")
    import ctypes
    from ctypes import wintypes

    api = ctypes.WinDLL("kernel32", use_last_error=True)
    api.GetDriveTypeW.argtypes = [wintypes.LPCWSTR]
    api.GetDriveTypeW.restype = wintypes.UINT
    api.GetVolumeInformationW.argtypes = [wintypes.LPCWSTR, wintypes.LPWSTR, wintypes.DWORD,
        ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p, wintypes.LPWSTR, wintypes.DWORD]
    api.GetVolumeInformationW.restype = wintypes.BOOL
    filesystem = ctypes.create_unicode_buffer(32)
    if (api.GetDriveTypeW(root.anchor) not in (2, 3)  # DRIVE_REMOVABLE, DRIVE_FIXED
            or not api.GetVolumeInformationW(root.anchor, None, 0, None, None, None, filesystem, len(filesystem))
            or filesystem.value != "NTFS"):
        raise ValueError("release.maintenance_gate_local_ntfs_required")


def _evidence_path(path: Path, root: Path) -> Path:
    path = scoped(path.absolute(), root, (".validation",))
    if any(part.casefold().rstrip(" .") in {"data", "resource-data"} or ":" in part or part.endswith((" ", "."))
           for part in path.relative_to(root).parts):
        raise ValueError("release.maintenance_gate_evidence_path_invalid")
    return path


def _read_bound(path: Path, limit: int) -> bytes:
    before = plain(path).stat()
    if not stat.S_ISREG(before.st_mode) or before.st_nlink != 1 or not 0 < before.st_size <= limit:
        raise ValueError("release.maintenance_gate_ordinary_bounded_file_required")

    def identity(info):
        return info.st_dev, info.st_ino, info.st_nlink, info.st_size, info.st_mtime_ns

    with path.open("rb") as stream:
        if identity(os.fstat(stream.fileno())) != identity(before):
            raise ValueError("release.maintenance_gate_input_changed")
        raw = stream.read(before.st_size + 1)
        if len(raw) != before.st_size or identity(path.stat()) != identity(before):
            raise ValueError("release.maintenance_gate_input_changed")
    return raw


def _required(inputs):
    files = {row["path"] for row in inputs["files"] if not row.get("deleted")}
    required = V2_REQUIRED + (SPLIT_MODEL_REQUIRED if MODEL_LOCK in files else ())
    if DATA_GUARD in files:
        required += DATA_REQUIRED
    if ROLLING_GATE in files:
        required += ROLLING_REQUIRED
    if MANUAL_BACKUP in files:
        required += MANUAL_REQUIRED
    if "architecture/reviewed_local_upgrade_0_2_1.json" in files:
        required += ("manifest::local_020_to_021::tests::reviewed_local_upgrade_requires_exact_predecessor_and_real_target_contract",
                     "builtin_models::tests::moving_legacy_models_preserves_user_bytes_missing_leaves_and_ntfs_identity",
                     "installer_program::tests::installer_archive_preview_rebinds_the_staged_release_and_cold_apply_rechecks_bytes",
                     "dependencies::tests::v2_furnace_openmp_companions_are_exact_and_two_loader_copies_match",
                     "dependencies::tests::v2_furnace_detached_weights_are_checked_against_sealed_model_inventory")
    if "apps/yichen-maintenance/src/manifest/p17_bootstrap/forward_codec_review.rs" in files:
        required += ("manifest::p17_bootstrap::tests::forward_codec_review_tests::internal_forward_codec_review_binds_exact_source_target_and_evidence_without_admitting_migrations",)
    if "architecture/reviewed_local_upgrade_0_2_2.json" in files:
        required += ("manifest::local_021_to_022::tests::exact_source_and_target_are_reserved_to_verified_setup_only",
                     "manifest::local_021_to_022::tests::every_changed_authority_and_dependent_requires_review",
                     "transaction::activation_tests::local_021_to_022_requires_a_target_inert_inspection_not_owner_validation")
    return required


def _native_passes(raw: bytes, required=V2_REQUIRED) -> int:
    lines = raw.decode("utf-8").splitlines()
    runs = [line for line in lines if line.startswith("running ")]
    terminal = [line for line in lines if line.startswith("test result:")]
    names = [match[1] for line in lines if (match := TEST_OK.fullmatch(line))]
    result = SUMMARY.fullmatch(terminal[0]) if len(terminal) == 1 else None
    if (not result or runs != [f"running {len(names)} tests"] or int(result[1]) != len(names)
            or len(names) != len(set(names)) or not set(required).issubset(names)):
        raise ValueError("release.required_native_tests_not_executed")
    return len(names)


def execute_v2(evidence: Path, source_export: tuple[Path, str] | None = None, *, root: Path = ROOT):
    root = plain(root.absolute()).resolve()
    _ntfs_required(root)
    evidence = _evidence_path(evidence, root)
    evidence.mkdir(parents=True)
    report = {"schema_version": 2, "kind": KIND, "status": "HOLD_failed_or_unknown_no_replay",
              "scope": V2_SCOPE, "filesystem": "windows_local_ntfs", "required_tests": list(V2_REQUIRED),
              "real_user_data_opened": False, "application_starts": 0}
    try:
        before = snapshot(root, source_export=source_export)
        required = _required(before)
        report["required_tests"] = list(required)
        report["source_inputs_sha256"] = before["inputs_sha256"]
        scratch = evidence / "synthetic-temp"
        scratch.mkdir()
        report["process"] = run_step(evidence, LABEL, [*V2_COMMAND, *required[len(V2_REQUIRED):]], {0}, temporary_directory=scratch)
        raw = _read_bound(evidence / f"{LABEL}.stdout.log", 4 * 1024**2)
        report["test_count"] = _native_passes(raw, required)
        report["stdout_sha256"] = hashlib.sha256(raw).hexdigest()
        if snapshot(root, source_export=source_export) != before:
            raise ValueError("release.maintenance_gate_source_changed_during_test")
        report["status"] = "passed"
    except StepObservationFailure as error:
        report["process"] = error.step
        raise
    finally:
        write_new_json(evidence / "receipt.json", report)
    return report


def verify_receipt(receipt: Path | None, source_inputs: dict, *, root: Path = ROOT) -> dict:
    if receipt is None:
        raise ValueError("release.maintenance_gate_receipt_required")
    path = _evidence_path(receipt, root)
    if path.name != "receipt.json" or path.parent == root / ".validation" or not path.is_file():
        raise ValueError("release.maintenance_gate_receipt_required")
    raw = _read_bound(path, 64 * 1024)
    value = _decode_json(raw)
    rows(source_inputs)
    required = _required(source_inputs)
    if (not isinstance(value, dict) or type(value.get("schema_version")) is not int or value["schema_version"] != 2
            or value.get("kind") != KIND or value.get("scope") != V2_SCOPE
            or value.get("status") != "passed" or value.get("filesystem") != "windows_local_ntfs"
            or value.get("required_tests") != list(required) or value.get("real_user_data_opened") is not False
            or type(value.get("application_starts")) is not int or value["application_starts"] != 0):
        raise ValueError("release.maintenance_gate_v2_pass_required")
    if value.get("source_inputs_sha256") != source_inputs["inputs_sha256"]:
        raise ValueError("release.maintenance_gate_source_inputs_mismatch")
    process = value.get("process")
    if (not isinstance(process, dict) or process.get("name") != LABEL or type(process.get("natural_exit_code")) is not int
            or process["natural_exit_code"] != 0 or type(process.get("pid")) is not int or process["pid"] <= 0
            or not all(isinstance(process.get(key), str) and process[key] for key in ("started_at_utc", "exited_at_utc"))
            or process != _decode_json(_read_bound(path.parent / f"{LABEL}.exit.json", 4096))
            or {key: process[key] for key in ("pid", "started_at_utc")}
            != _decode_json(_read_bound(path.parent / f"{LABEL}.started.json", 4096))):
        raise ValueError("release.maintenance_gate_child_exit_unproved")
    log = _read_bound(path.parent / f"{LABEL}.stdout.log", 4 * 1024**2)
    stdout_sha256 = hashlib.sha256(log).hexdigest()
    if value.get("stdout_sha256") != stdout_sha256:
        raise ValueError("release.maintenance_gate_stdout_changed")
    count = _native_passes(log, required)
    if type(value.get("test_count")) is not int or value["test_count"] != count:
        raise ValueError("release.maintenance_gate_test_count_changed")
    return {"schema_version": 2, "kind": KIND, "status": "passed", "scope": V2_SCOPE,
            "source_inputs_sha256": source_inputs["inputs_sha256"], "receipt_sha256": hashlib.sha256(raw).hexdigest(),
            "stdout_sha256": stdout_sha256, "test_count": count}


def verify_candidate_receipt(receipt: Path | None, candidate: Path, *, sealed: tuple[dict, str] | None = None,
                             root: Path = ROOT) -> dict:
    if receipt is None:
        raise ValueError("release.maintenance_gate_receipt_required")
    candidate = plain(candidate.absolute())
    if sealed is None:
        raw_manifest = _read_bound(candidate / "yichen-release-manifest.json", 128 * 1024**2)
        sealed = _decode_json(raw_manifest), hashlib.sha256(raw_manifest).hexdigest()
    manifest, manifest_sha256 = sealed
    protocol = (manifest.get("activation") or {}).get("startup_protocol")
    if (type(manifest.get("schema_version")) is not int or manifest["schema_version"] != 2
            or manifest.get("package_profile") != "internal"
            or manifest.get("temporary_auth_bypass_capable") is not False
            or type(protocol) is not int or protocol != 2
            or not isinstance(manifest.get("build_id"), str) or not HEX.fullmatch(manifest["build_id"])):
        raise ValueError("release.maintenance_gate_internal_v2_candidate_required")
    name = "release-source-inputs.json"
    bound = [row for row in manifest["program_files"] if row.get("path") == name]
    raw = _read_bound(candidate / name, 16 * 1024**2)
    if (len(bound) != 1 or type(bound[0].get("size_bytes")) is not int or bound[0]["size_bytes"] != len(raw)
            or bound[0].get("sha256") != hashlib.sha256(raw).hexdigest()):
        raise ValueError("release.maintenance_gate_source_inputs_not_sealed")
    inputs = _decode_json(raw)
    if any(row.get("path") == "runtime/maintenance/builtin-model-assets.json" for row in manifest["program_files"]):
        rows(inputs)
        if not set(SPLIT_MODEL_REQUIRED).issubset(_required(inputs)):
            raise ValueError("release.detached_model_gate_source_lock_required")
    return {**verify_receipt(receipt, inputs, root=root), "candidate_build_id": manifest["build_id"],
            "candidate_manifest_sha256": manifest_sha256}


def verify_compiled_gate(value, *, build_id, manifest_sha256) -> None:
    if (not isinstance(value, dict) or value.keys() != PROOF_KEYS
            or type(value.get("schema_version")) is not int or value["schema_version"] != 2
            or value.get("kind") != KIND or value.get("status") != "passed"
            or value.get("scope") != V2_SCOPE or type(value.get("test_count")) is not int
            or value["test_count"] < len(V2_REQUIRED)
            or value.get("candidate_build_id") != build_id or value.get("candidate_manifest_sha256") != manifest_sha256
            or any(not isinstance(value[key], str) or not HEX.fullmatch(value[key]) for key in
                   ("candidate_build_id", "candidate_manifest_sha256", "source_inputs_sha256", "receipt_sha256", "stdout_sha256"))):
        raise ValueError("release.maintenance_gate_compiled_binding_invalid")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--execute", action="store_true", help="historical v1 recovery evidence")
    mode.add_argument("--execute-v2", action="store_true", help="Windows NTFS source-bound maintenance gate")
    mode.add_argument("--check-receipt", type=Path, help="check an existing v2 receipt without Cargo")
    parser.add_argument("--evidence-root", type=Path)
    parser.add_argument("--source-export-receipt", type=Path)
    parser.add_argument("--source-export-sha256")
    inputs = parser.add_mutually_exclusive_group()
    inputs.add_argument("--source-inputs", type=Path)
    inputs.add_argument("--candidate-root", type=Path)
    args = parser.parse_args()
    if (bool(args.source_export_receipt) != bool(args.source_export_sha256)
            or (args.source_export_receipt and not args.execute_v2)):
        parser.error("source export receipt and digest must be supplied together for --execute-v2")
    try:
        if args.check_receipt:
            if args.evidence_root or not (args.source_inputs or args.candidate_root):
                parser.error("receipt checks require either --source-inputs or --candidate-root")
            if args.candidate_root:
                proof = verify_candidate_receipt(args.check_receipt, args.candidate_root)
            else:
                proof = verify_receipt(args.check_receipt, _decode_json(_read_bound(args.source_inputs.absolute(), 16 * 1024**2)))
            print(json.dumps(proof, sort_keys=True))
        else:
            if not args.evidence_root or args.source_inputs or args.candidate_root:
                parser.error("execution requires a new --evidence-root and no existing source-inputs or candidate")
            if args.execute_v2:
                source_export = (args.source_export_receipt, args.source_export_sha256) if args.source_export_receipt else None
                print(execute_v2(args.evidence_root, source_export)["status"])
            else:
                execute(args.evidence_root)
    except (ValueError, OSError, KeyError, TypeError, AttributeError) as error:
        parser.exit(2, f"{error}\n")


if __name__ == "__main__":
    main()
