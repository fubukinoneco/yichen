"""Finite synthetic stored-evidence contracts, not product installation or CPU inference."""
from copy import deepcopy
import hashlib
import importlib.util
import json
from pathlib import Path
import struct
import wave
import zipfile

import pytest


spec = importlib.util.spec_from_file_location("managed_prior_split", Path(__file__).with_name("test_split_stage_release_acceptance.py"))
prior = importlib.util.module_from_spec(spec)
spec.loader.exec_module(prior)
publisher = prior.publisher


def evidence(root=None):
    root = root or publisher.ROOT
    old, _, _, split, _ = prior.split_evidence()
    base, active, target = publisher.MANAGED_BASE, publisher.MANAGED_SOURCE, "9" * 64
    installation = root / ".validation/managed-fixture/installed-baseline"
    run = root / ".validation/new-managed-run"
    identity = {"person_id": "8" * 64, "device_id": "9" * 32, "workspace_id": "0" * 32}
    source_process = {"pid": 100, "creation_ticks_utc": "123456789012345670",
        "executable": str(installation / "releases" / active / "yichen.exe")}
    target_process = {**source_process, "pid": 101, "creation_ticks_utc": "123456789012345671",
        "executable": str(installation / "releases" / target / "yichen.exe")}
    descriptor = {"schema_version": 1, "installation_root": str(installation), "data_root": str(installation / "data"),
        "base_build_id": base, "active_build_id": active, "previous_build_id": None, "session_id": "2" * 64}
    current = {**descriptor, "active_build_id": target, "previous_build_id": active, "session_id": "3" * 64}
    notebook = {"schema_version": 1, "kind": "internal_release_managed_notebook_readback", "phase": "before_upgrade", "status": "passed",
        "auth_mode": "normal", "new_identity_only": True, "normal_identity": {**identity, "build_id": active, "process": source_process},
        "source_build_id": active, "target_build_id": target, "document": {"id": "inert-notebook", "revision": 1, "title": "fixture"},
        "receipt": {"operation_id": "managed-notebook-fixture", "document_id": "inert-notebook", "revision": 1},
        "native_format_sha256": "4" * 64, "auth_epoch_sha256": "5" * 64, "original_operation_queried_not_replayed": True,
        "model_chat_calls": 0, "notebook_commits": 1}
    after = {**deepcopy(notebook), "phase": "after_upgrade", "normal_identity": {**identity, "build_id": target, "process": target_process},
        "auth_epoch_sha256": "6" * 64, "new_auth_epoch": True, "same_new_identity": True}
    primary = {"status": "passed", "channel_id": "internal_managed_cpu_fixture", "base_url": "http://127.0.0.1:32123/v1",
        "model_id": "inert-local-model", "maximum_concurrency": 1, "provider_closed": True, "provider_failed": False,
        "model_requests": 0, "private_key_read": False, "provider_is_new_and_verifier_owned": True,
        "separate_primary_save_before_tts": True, "roles_before": {"primary_chat": None, "tts": None}}
    primary["roles_after"] = {**primary["roles_before"], "primary_chat": {
        "enabled": True, "channel_id": primary["channel_id"], "model_id": primary["model_id"]}}
    cpu = deepcopy(split["installed_cpu_speech"])
    expected_python = str(Path(target_process["executable"]).parent / "runtime/beichen-sidecar/_internal/runtime/gpt-sovits-minimal/python-runtime/python.exe")
    cpu.update(kind="installed_managed_notebook_cpu_speech_acceptance", owner=identity, data_root=str(installation / "data"),
        schema_version=1, evidence_class="REAL_INSTALLED_AUTHENTICATED_OWNER_CPU_SPEECH", cpu_health_receipts_verified=True,
        voice="official-base", mode="cpu_fp32", num_threads=4,
        managed_notebook_source={"path": str(run / "managed-notebook-after.json"), "sha256": "7" * 64,
            "source_build_id": active, "target_build_id": target},
        timing_boundaries={"native_frontend_http_timeout_ms": 120000, "speech_service_default_timeout_ms": 45000,
            "speech_service_timeout_source": "product_source_default_not_publicly_queryable", "actual_instance_timeout_observed": False},
        worker_reuse={"status": "verified", "worker_pid": 55, "engine_loads": 1, "requests": [1, 2]})
    cpu.pop("fresh_installation_source")
    cpu["worker_process"].update(expected_executable=expected_python)
    cpu["worker_process"]["observed"]["executable"] = expected_python
    cpu["configuration_readback"]["roles_before"] = primary["roles_after"]
    cpu["configuration_readback"]["roles_after"] = {**primary["roles_after"], "tts": {
        "enabled": True, "channel_id": "gpt_sovits_minimal", "model_id": "gpt_sovits_minimal_v2proplus"}}
    manifest = {"version": "0.1.1", "release_channel": "internal", "package_profile": "internal", "release_role": "update",
        "distribution": "portable-release", "temporary_auth_bypass_capable": False, "build_id": target,
        "activation": {"validated_from_build_ids": [base, active]}}
    compiled = {"status": "compiled_not_runtime_accepted", "build_id": target, "package_profile": "internal", "release_channel": "internal",
        "fresh_only": False, "release_role": "update", "publisher_signature_claimed": False, "sha256": "a" * 64}

    def fresh(build):
        return {"kind": "internal_release_fresh_acceptance", "status": "passed", "build_id": build,
            "manifest_sha256": "b" * 64, "installer_sha256": "a" * 64, "application_starts": 0, "old_data_inherited": False,
            "steps": [{"name": name, "natural_exit_code": code} for name, code in
                (("fresh-install", 0), ("existing-target-refusal", 2), ("installed-inventory", 0))]}

    target_fresh, source_fresh = fresh(target), fresh(base)
    compiled["cpu_data_companion"] = {"scope": "inert metadata; full stream binding belongs to the artifact gate"}
    target_fresh["cpu_data_companion"] = compiled["cpu_data_companion"]
    target_fresh["steps"].append({"name": "cpu-required-files", "natural_exit_code": 0})
    target_fresh["cpu_dependency_readiness"] = {"core_ready": True, "cpu_sovits_required_files_ready": True,
        "internal_user_assets_local_only_approved": True, "public_redistribution_approved": False, "model_inference_tested": False}
    update = {"schema_version": 1, "kind": publisher.MANAGED_KIND, "status": "passed", "installation": str(installation),
        "data": str(installation / "data"), "seals": {"baseline_build": active, "baseline_manifest_sha256": publisher.MANAGED_SOURCE_MANIFEST,
            "candidate_build": target, "candidate_manifest_sha256": target_fresh["manifest_sha256"], "installer_sha256": compiled["sha256"]},
        "managed_source": {"kind": "a08_committed_history_with_new_managed_identity", "installation_base_build_id": base,
            "historical_receipts_unchanged": True, "original_identity_relogin_claimed": False, "source_activation": descriptor,
            "history": {"summary": {"original_identity": {key: old["owner_readback"]["before"]["native_persistent_owners"]["normal_identity"][key]
                for key in identity}}}},
        "transaction_proof": {"phase": "activated_without_data_migration", "data_snapshot_unchanged": True, "not_first_adoption": True,
            "installation_base_build_id": base, "previous_active_build_id": active, "previous_descriptor": descriptor, "active_descriptor": current},
        "commit": {"outcome": "committed", "current_build_id": active, "candidate_build_id": target, "active_build_id": target,
            "phase": "activated_without_data_migration", "session_id": "3" * 64},
        "counters": {"original_update_attempts": 1, "identity_creates": 1, "notebook_commits": 1, "business_retries": 0,
            "model_calls_issued": 0, "model_chat_calls": 0}, "input_installer": str(root / "build/a09-a02-setup.exe"),
        "processes": [{**source_process, "exit": {"code": 0, "signal": None}},
            {"pid": 9, "executable": str(root / "build/a09-a02-setup.exe"), "exit": {"code": 0, "signal": None}}],
        "updated_process": target_process, "baseline_natural_exit": {"code": 0, "signal": None}, "probe_natural_exit": {"code": 0, "signal": None},
        "baseline_exit_acknowledgement": {"kind": "acknowledged", "accepted": True},
        "probe_exit_acknowledgement": {"kind": "acknowledged", "accepted": True},
        "baseline_output_completion": split["application_output_completion"], "installer_output_completion": split["application_output_completion"],
        "backup_readback": {"old-data": {"files": 2}, "old-program": {"files": 3}},
        "baseline_application_version": "0.1.1", "probe_application_version": "0.1.1", "code_payload_changed": True,
        "application_version_transition_validated": False,
        "raw_worker_derivation": {"kind": "raw_worker_candidate_derivation_validation", "status": "verified_metadata_and_inventory_projection",
            "base_build_id": active, "base_manifest_sha256": publisher.MANAGED_SOURCE_MANIFEST, "child_build_id": target,
            "child_manifest_sha256": target_fresh["manifest_sha256"], "validated_from_build_ids": [base, active],
            "runtime_acceptance_inherited": False, "compatibility_runtime_validated": False},
        "managed_registration": {"initial_identity_count": 1, "identity_count_after": 2, "normal_formal_device": True,
            "password_persisted": False, "original_identity_relogin_claimed": False, **identity},
        "managed_login_selection": {"method": "explicit_in_memory_account_name_not_default_identity", "selected_person_id": identity["person_id"],
            "expected_device_id": identity["device_id"], "account_name_sha256": "c" * 64, "registered_identity_count": 2},
        "synthetic_identity": {"person_id": identity["person_id"], "device_id": identity["device_id"], "password_persisted": False,
            "backup_outside_data": True, "backup_bytes_equal": True},
        "native_readback": {"new_managed_identity_reopened": True, "original_identity_relogin_claimed": False},
        "managed_notebook": {"before": notebook, "after": after}, "installed_cpu_speech": cpu, "managed_cpu_primary": primary,
        "owner_http_commands": [{"method": "POST", "path": path} for path in ["/api/llm/channels", "/api/settings",
            "/api/llm/sovits/references/import", "/api/llm/channels", "/api/settings", "/api/test/speech/synthesize", "/api/test/speech/synthesize"]]}
    recovery = {"kind": "internal_maintenance_synthetic_gate", "status": "passed", "required_tests": publisher.REQUIRED,
        "process": {"natural_exit_code": 0}}
    return manifest, compiled, target_fresh, update, recovery, source_fresh


def test_managed_type_keeps_a07_base_a08_source_and_new_notebook_cpu_separate_without_mutating_evidence():
    values = evidence()
    before = deepcopy(values)
    publisher.validate_reports(*values[:5], source_fresh=values[5])
    assert values == before and "owner_readback" not in values[3]
    assert values[3]["seals"]["baseline_build"] != values[5]["build_id"]
    with pytest.raises(ValueError, match="managed_cannot_borrow"):
        publisher.validate_reports(*values[:5], source_fresh=values[5], split={"scope": "forbidden old CPU borrowing"})


@pytest.mark.parametrize("change", ["base-as-active", "first-adoption", "fake-owner", "old-cpu", "same-epoch", "changed-document",
    "changed-operation", "outside-python", "not-exposed-reuse", "second-engine", "other-role", "extra-chat", "no-eof", "no-exit",
    "wrong-account", "unapproved-source", "raised-product-budget"], ids=str)
def test_managed_type_rejects_wrong_lineage_identity_notebook_cpu_and_lifecycle(change):
    values = list(evidence())
    manifest, _, _, update, _, _ = values
    cpu, notebook = update["installed_cpu_speech"], update["managed_notebook"]
    if change == "base-as-active": update["seals"]["baseline_build"] = publisher.MANAGED_BASE
    elif change == "first-adoption": update["transaction_proof"]["first_adoption_previous_build_id"] = None
    elif change == "fake-owner": update["owner_readback"] = {}
    elif change == "old-cpu": cpu["kind"] = "installed_fresh_cpu_speech_acceptance"
    elif change == "same-epoch": notebook["after"]["auth_epoch_sha256"] = notebook["before"]["auth_epoch_sha256"]
    elif change == "changed-document": notebook["after"]["document"]["title"] = "changed after commit"
    elif change == "changed-operation": notebook["after"]["receipt"]["revision"] = 2
    elif change == "outside-python": cpu["worker_process"]["observed"]["executable"] = str(publisher.ROOT / "var/outside/python.exe")
    elif change == "not-exposed-reuse": cpu["worker_reuse"] = {"status": "not_exposed", "verified": False}
    elif change == "second-engine": cpu["attempts"][1]["health"]["effective"]["engine_loads"] = 2
    elif change == "other-role": update["managed_cpu_primary"]["roles_after"]["tts"] = {"enabled": True}
    elif change == "extra-chat": update["owner_http_commands"].append({"method": "POST", "path": "/api/chat"})
    elif change == "no-eof": update["installer_output_completion"] = {"complete": False}
    elif change == "no-exit": update["processes"][-1]["exit"] = None
    elif change == "wrong-account": update["managed_login_selection"]["selected_person_id"] = "f" * 64
    elif change == "unapproved-source": manifest["activation"]["validated_from_build_ids"] = [publisher.MANAGED_SOURCE]
    else: cpu["timing_boundaries"]["speech_service_default_timeout_ms"] = 120000
    with pytest.raises(ValueError, match=r"release\."):
        publisher.validate_reports(*values[:5], source_fresh=values[5])


def test_pcm_and_cpu_artifact_bytes_are_checked_not_just_the_passed_label(tmp_path, monkeypatch):
    monkeypatch.setattr(publisher, "ROOT", tmp_path)
    root = tmp_path / ".validation/cpu"
    root.mkdir(parents=True)
    cpu = {"status": "passed", "attempts": []}
    samples = struct.pack("<8h", 0, 100, -100, 40, -40, 200, 1, 0)
    for index in (1, 2):
        path = root / f"audio-{index}.wav"
        with wave.open(str(path), "wb") as stream:
            stream.setnchannels(1); stream.setsampwidth(2); stream.setframerate(32000); stream.writeframes(samples)
        cpu["attempts"].append({"audio_artifact": str(path), "audio_sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
            "attachment": {"attachment_id": "att_" + str(index) * 32, "size_bytes": path.stat().st_size},
            "pcm": {"frames": 8, "nonzero_samples": 6, "pcm_sha256": hashlib.sha256(samples).hexdigest()}})
    receipt = root / "owner-installed-cpu-speech.json"
    receipt.write_text(json.dumps(cpu), encoding="utf-8")
    cpu["receipt_artifact"] = str(receipt)
    assert publisher.read_cpu_artifacts(cpu, root, "release.managed")["receipt_sha256"] == hashlib.sha256(receipt.read_bytes()).hexdigest()
    Path(cpu["attempts"][0]["audio_artifact"]).write_bytes(b"not a preserved WAV")
    with pytest.raises(ValueError, match="cpu_audio_changed"):
        publisher.read_cpu_artifacts(cpu, root, "release.managed")


def test_real_publisher_stored_transaction_dispatch_keeps_base_and_active_source_separate(tmp_path, monkeypatch):
    # Native owner/history and recipe proofs have their own real validators; this exercises publisher path/transaction/staging glue only.
    monkeypatch.setattr(publisher, "ROOT", tmp_path)
    manifest, compiled, fresh, update, recovery, base = evidence(tmp_path)
    candidate = tmp_path / "build/candidate"
    installer = tmp_path / "build/a09-a02-setup.exe"
    run, installation = tmp_path / ".validation/new-managed-run", Path(update["installation"])
    fresh_root, base_root = tmp_path / ".validation/target-fresh", tmp_path / ".validation/base-fresh"
    backup = run / "backup"
    output = tmp_path / "dist/accepted.exe"

    def write(path, value):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(value), encoding="utf-8")

    def sha(path):
        return hashlib.sha256(path.read_bytes()).hexdigest()

    candidate.mkdir(parents=True)
    installer.write_bytes(b"inert NSIS fixture; never executed")
    cpu = __import__("installer_cpu_companion")
    files = {name + "/inert.bin": b"inert CPU asset" for name in cpu.CPU_ROOTS}
    manifest.update(schema_version=2, maintenance={"schema_version": 3, "persistent_owner_catalog": {}},
        program_files=[{"path": name, "size_bytes": len(raw), "sha256": hashlib.sha256(raw).hexdigest()} for name, raw in files.items()])
    source_manifest = deepcopy(manifest)
    source_manifest["build_id"] = publisher.MANAGED_SOURCE
    source_manifest["program_files"].append({"path": "old-inert-marker", "size_bytes": 1, "sha256": "f" * 64})
    source_manifest_path = installation / "releases" / publisher.MANAGED_SOURCE / "yichen-release-manifest.json"
    write(source_manifest_path, source_manifest)
    monkeypatch.setattr(publisher, "MANAGED_SOURCE_MANIFEST", sha(source_manifest_path))
    update["seals"]["baseline_manifest_sha256"] = sha(source_manifest_path)
    update["raw_worker_derivation"]["base_manifest_sha256"] = sha(source_manifest_path)
    manifest_path = candidate / "yichen-release-manifest.json"
    write(manifest_path, manifest)
    fresh["manifest_sha256"] = update["seals"]["candidate_manifest_sha256"] = sha(manifest_path)
    update["raw_worker_derivation"]["child_manifest_sha256"] = sha(manifest_path)
    archive = Path(str(installer) + publisher.SUFFIX)
    with zipfile.ZipFile(archive, "x") as stream:
        for name, raw in files.items(): stream.writestr(name, raw)
    binding = {"schema_version": 1, "format": cpu.FORMAT, "file_suffix": cpu.SUFFIX, "build_id": manifest["build_id"],
        "sha256": sha(archive), "length": archive.stat().st_size, "uncompressed_bytes": sum(map(len, files.values())),
        "file_count": len(files), "roots": list(cpu.CPU_ROOTS), "internal_user_assets_local_only_approved": True,
        "public_redistribution_approved": False, "model_inference_tested": False}
    compiled.update(source_root=str(candidate), output=str(installer), length=installer.stat().st_size,
        sha256=sha(installer), cpu_data_companion=binding)
    fresh.update(candidate=str(candidate), installer=str(installer), installer_sha256=sha(installer),
        installed_program=str(fresh_root / "installed-baseline"), cpu_data_companion=binding)
    ready = {"schema_version": 1, "profile": "cpu", "core_ready": True, "cpu_sovits_required_files_ready": True,
        "selected_profile_ready": True, "inference_tested": False, "artifacts": []}
    fresh["cpu_dependency_readiness"] = cpu.cpu_readiness(ready, binding)
    write(fresh_root / "cpu-required-files.stdout.log", ready)
    write(Path(str(installer) + ".json"), compiled)
    update.update(candidate=str(candidate), input_installer=str(installer), backup_root=str(backup))
    update["seals"]["installer_sha256"] = sha(installer)
    base_installer = tmp_path / "build/base-installer.exe"
    base.update(installer=str(base_installer))
    write(Path(str(base_installer) + ".json"), {"status": "compiled_not_runtime_accepted", "build_id": base["build_id"],
        "sha256": base["installer_sha256"], "cpu_data_companion": None})
    fresh_path, base_path = fresh_root / "receipt.json", base_root / "receipt.json"
    for path, report in ((fresh_path, fresh), (base_path, base)):
        write(path, report)
        for row in report["steps"]: write(path.parent / (row["name"] + ".exit.json"), row)
    update["input_receipts"] = {"fresh": {"path": str(base_path), "sha256": sha(base_path)}}
    session = "3" * 64
    journal_path = backup / ("yichen-upgrade-" + session) / "maintenance-journal.json"
    inventory = journal_path.parent / "backup-inventory.json"
    write(inventory, {"scope": "inert stored transaction metadata; no actual Data"})
    journal = {"request": {"session_id": session, "program_root": str(source_manifest_path.parent)},
        "phase": "activated_without_data_migration", "activation": {"previous": update["managed_source"]["source_activation"],
            "candidate": update["transaction_proof"]["active_descriptor"]},
        "program_only_validation": {"data_snapshot_unchanged": True}, "owner_validation": None, "inventory_sha256": sha(inventory)}
    write(journal_path, journal)
    update["commit"]["journal_path"] = str(journal_path)
    write(backup / "installer-result.json", update["commit"])
    write(backup / "installer-result.started.json", {"session_id": session})
    write(installation / "active-release.json", update["transaction_proof"]["active_descriptor"])
    update_path = run / "receipt.json"
    write(update_path, update)
    recovery_root = tmp_path / ".validation/recovery"
    recovery_root.mkdir()
    recovery_log = recovery_root / "maintenance-contracts.stdout.log"
    recovery_log.write_text("\n".join("::" + name + " ... ok" for name in publisher.REQUIRED), encoding="utf-8")
    recovery["stdout_sha256"] = sha(recovery_log)
    recovery_path = recovery_root / "receipt.json"
    write(recovery_path, recovery)
    output.parent.mkdir()
    monkeypatch.setattr(publisher, "validate_compiled_packaging", lambda *args, **kwargs: {"binding": {"scope": "isolated fixture"}, "record": None})
    monkeypatch.setattr(publisher, "validate_owner_transition", lambda *args: "same_contract")
    calls = []

    def stored_managed(path, actual, target, target_manifest):
        calls.append((path, actual["seals"]["baseline_build"], target))
        return {"scope": "history/native proofs mocked only in this stored-transaction routing fixture"}

    monkeypatch.setattr(publisher, "read_managed_evidence", stored_managed)
    publisher.publish(candidate, installer, fresh_path, update_path, recovery_path, output, base_path)
    receipt = json.loads(Path(str(output) + ".json").read_text())
    assert calls == [(update_path, publisher.MANAGED_SOURCE, candidate)]
    assert receipt["kind"] == "accepted_internal_managed_notebook_release"
    assert receipt["source_build_id"] == publisher.MANAGED_SOURCE and receipt["installation_base_build_id"] == publisher.MANAGED_BASE
    assert receipt["source_fresh_role"] == "installation_base_artifact_not_active_source_identity"
    assert receipt["limitations"]["a07_to_a09_direct_update_executed"] is False
    assert receipt["limitations"]["new_run_original_identity_relogin_claimed"] is False
    assert receipt["owner_evidence_sha256"] == {} and output.read_bytes() == installer.read_bytes()
    assert Path(str(output) + publisher.SUFFIX).read_bytes() == archive.read_bytes()
