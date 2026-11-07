"""Finite stored evidence only; no installer, identity, App or CPU model is executed."""
from copy import deepcopy
import importlib.util
import hashlib
import json
from pathlib import Path

import pytest

spec = importlib.util.spec_from_file_location("prior_managed_acceptance", Path(__file__).with_name("test_managed_release_acceptance.py"))
prior = importlib.util.module_from_spec(spec)
spec.loader.exec_module(prior)
publisher = prior.publisher


def evidence(root=None):
    root = root or publisher.ROOT
    # Reuse the previously verified CPU/PCM metadata shape, never its runtime pass as new evidence.
    def target(value):
        if isinstance(value, str):
            return value.replace("9" * 64, publisher.COMPOSITE_TARGET)
        if isinstance(value, dict):
            return {key: target(item) for key, item in value.items()}
        if isinstance(value, list):
            return [target(item) for item in value]
        return value
    manifest, compiled, fresh, update, recovery, base = target(list(prior.evidence(root)))
    worker = {"path": "runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/sovits_worker.py",
        "sha256": publisher.COMPOSITE_WORKER, "size_bytes": 12}
    manifest["program_files"] = [worker]
    fresh_root = root / ".validation/independent-fresh/installed-baseline"
    fresh["installed_program"] = str(fresh_root)
    old_cpu, primary = update.pop("installed_cpu_speech"), update.pop("managed_cpu_primary")
    update["stage"] = "original_commit_observation_started"
    update["failure"] = {"code": "internal_update.observation_unknown"}
    update["status"] = "HOLD_failed_or_unknown_no_replay"
    update["managed_source"].pop("historical_receipts_unchanged")
    update["attempt"] = {"session_id": update["commit"]["session_id"]}
    update["commit"]["error"] = update["commit"]["error_code"] = None
    update["commit"].update(application_started=True, authenticated_owner_readback_performed=False)
    terminal = {"schema_version": 1, "kind": publisher.COMPOSITE_KIND, "status": "passed",
        "stage": "read_only_terminal_settlement_complete", "seals": deepcopy(update["seals"]),
        "session_id": update["commit"]["session_id"], "commit": update.pop("commit"),
        "transaction_proof": update.pop("transaction_proof"), "backup_readback": update.pop("backup_readback"),
        "original_installer_natural_exit": {"code": 0, "signal": None}, "installer_output_completion": update.pop("installer_output_completion"),
        "original_hold_changed": False, "original_identity_relogin_claimed": False, "notebook_after_readback_performed": False,
        "authenticated_owner_readback_performed": False, "current_data_after_app_start_preservation_claimed": False,
        "counters": {"installer_starts": 0, "app_starts": 0, "identity_creates": 0, "seed_replays": 0,
            "native_calls": 0, "model_calls_issued": 0, "business_retries": 0, "normal_exit_dispatches": 0}}
    for row in terminal["backup_readback"].values():
        row.update(directories=0, hash_passes_per_file=1)
    update["commit"] = None
    update["managed_notebook"].pop("after")
    for row in update["processes"]:
        if row["executable"] == update["input_installer"]:
            row["exit"] = None
    identity = {"person_id": "7" * 64, "device_id": "6" * 32, "workspace_id": "5" * 32}
    cpu = old_cpu
    cpu["kind"] = "installed_fresh_cpu_speech_acceptance"
    cpu.pop("managed_notebook_source")
    cpu.update(owner=identity, data_root=str(fresh_root / "data"))
    python = str(fresh_root / "runtime/beichen-sidecar/_internal/runtime/gpt-sovits-minimal/python-runtime/python.exe")
    cpu["worker_process"]["expected_executable"] = python
    cpu["worker_process"]["observed"]["executable"] = python
    primary["channel_id"] = "internal_fresh_cpu_fixture"
    primary["roles_after"]["primary_chat"]["channel_id"] = primary["channel_id"]
    cpu["configuration_readback"]["roles_before"] = deepcopy(primary["roles_after"])
    cpu["configuration_readback"]["roles_after"]["primary_chat"] = deepcopy(primary["roles_after"]["primary_chat"])
    app = {"pid": 999, "creation_ticks_utc": "123456789012345678", "executable": str(fresh_root / "yichen.exe")}
    cpu_report = {"schema_version": 1, "kind": "internal_release_independent_fresh_cpu_acceptance", "status": "passed",
        "target": {"build_id": manifest["build_id"], "manifest_sha256": fresh["manifest_sha256"],
            "installer_sha256": compiled["sha256"], "worker_sha256": worker["sha256"]}, "installed_worker": worker,
        "original_upgrade_identity_readback_claimed": False,
        "counters": {"installer_starts": 0, "app_starts": 1, "identity_creates": 1, "seed_replays": 0,
            "model_chat_calls": 0, "business_retries": 0, "normal_exit_dispatches": 1},
        "registration": {"initial_identity_count": 0, "normal_formal_device": True, "device_created": True,
            "password_persisted": False, "backup_outside_data": True, "backup_bytes_equal": True, "identity": identity},
        "application_process": app, "processes": [{**app, "exit": {"code": 0, "signal": None}}],
        "path_observation": {"program_root": str(fresh_root)}, "installed_cpu_speech": cpu, "fresh_cpu_primary": primary,
        "owner_http_commands": update["owner_http_commands"], "natural_exit": {"code": 0, "signal": None},
        "exit_acknowledgement": {"kind": "acknowledged", "accepted": True},
        "application_output_completion": deepcopy(terminal["installer_output_completion"]), "cdp_disconnected": True}
    return manifest, compiled, fresh, update, terminal, cpu_report, recovery, base


def test_composite_is_independent_and_never_promotes_the_original_hold_or_claims_a_notebook_after():
    values = evidence()
    before = deepcopy(values)
    publisher.validate_composite_reports(*values)
    assert values == before and values[3]["status"] == "HOLD_failed_or_unknown_no_replay"
    assert values[3]["commit"] is None and "after" not in values[3]["managed_notebook"]
    with pytest.raises(ValueError, match="managed_active_source"):
        publisher.validate_reports(*values[:4], values[6], source_fresh=values[7])


@pytest.mark.parametrize("change", ["failed-cpu-45s", "old-preseal-cpu", "one-clip", "cpu-old-worker", "wrong-target", "wrong-source",
    "base-as-active", "unapproved-source", "owner-after-fiction", "hold-promoted", "second-install", "wrong-session", "no-eof",
    "no-backup", "no-byte-preservation", "changed-contract", "no-derivation", "different-python", "reuse-unexposed", "thread-change",
    "higher-product-budget", "other-role", "paid-chat", "missing-fresh-exit"], ids=str)
def test_composite_rejects_failed_cpu_foreign_artifacts_false_history_and_unknown_terminal(change):
    values = list(evidence())
    manifest, _, _, old, late, report, _, _ = values
    cpu = report["installed_cpu_speech"]
    if change == "failed-cpu-45s":
        report["status"] = "HOLD_failed_or_unknown_no_replay"
        cpu.update(status="failed", http_failure={"http_status": 409, "code": "speech.inference_timed_out"})
        cpu["attempts"] = cpu["attempts"][:1]
    elif change == "old-preseal-cpu": report["kind"] = "source_cpu_preseal_acceptance"
    elif change == "one-clip": cpu["attempts"] = cpu["attempts"][:1]
    elif change == "cpu-old-worker": report["installed_worker"] = {**report["installed_worker"], "sha256": "0" * 64}
    elif change == "wrong-target": report["target"]["installer_sha256"] = "0" * 64
    elif change == "wrong-source": old["seals"]["baseline_build"] = "0" * 64
    elif change == "base-as-active": late["transaction_proof"]["previous_active_build_id"] = publisher.MANAGED_BASE
    elif change == "unapproved-source": manifest["activation"]["validated_from_build_ids"] = [publisher.MANAGED_SOURCE]
    elif change == "owner-after-fiction": old["managed_notebook"]["after"] = old["managed_notebook"]["before"]
    elif change == "hold-promoted": old["status"] = "passed"
    elif change == "second-install": late["counters"]["installer_starts"] = 1
    elif change == "wrong-session": late["session_id"] = "0" * 64
    elif change == "no-eof": late["installer_output_completion"]["complete"] = False
    elif change == "no-backup": late["backup_readback"]["old-data"]["files"] = 0
    elif change == "no-byte-preservation": late["transaction_proof"]["data_snapshot_unchanged"] = False
    elif change == "changed-contract": old["raw_worker_derivation"]["validated_from_build_ids"] = [publisher.MANAGED_BASE]
    elif change == "no-derivation": old.pop("raw_worker_derivation")
    elif change == "different-python": cpu["worker_process"]["observed"]["executable"] = "I:/outside/python.exe"
    elif change == "reuse-unexposed": cpu["worker_reuse"]["status"] = "not_exposed"
    elif change == "thread-change": cpu["attempts"][0]["health"]["effective"]["effective_options"]["num_threads"] = 8
    elif change == "higher-product-budget": cpu["timing_boundaries"]["speech_service_default_timeout_ms"] = 120000
    elif change == "other-role": report["fresh_cpu_primary"]["roles_after"]["tts"] = {}
    elif change == "paid-chat": report["owner_http_commands"].append({"method": "POST", "path": "/api/chat"})
    else: report["natural_exit"] = None
    with pytest.raises(ValueError, match=r"release\."):
        publisher.validate_composite_reports(*values)


def test_stored_publisher_uses_late_commit_without_rewriting_hold_or_inventing_notebook_after(tmp_path, monkeypatch):
    # Artifact/history/CPU validators are separately tested. This tests actual JSON routing and create-only EXE staging.
    monkeypatch.setattr(publisher, "ROOT", tmp_path)
    manifest, compiled, fresh, old, late, cpu, recovery, base = evidence(tmp_path)
    candidate, installer = tmp_path / "build/candidate", tmp_path / "build/a09-a02-setup.exe"
    run, installation = tmp_path / ".validation/new-managed-run", Path(old["installation"])
    fresh_root, base_root = Path(fresh["installed_program"]).parent, tmp_path / ".validation/base"
    late_path, cpu_path = tmp_path / ".validation/late/receipt.json", tmp_path / ".validation/cpu/receipt.json"
    backup, output = run / "backup", tmp_path / "dist/accepted.exe"

    def write(path, value):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(value), encoding="utf-8")

    def sha(path):
        return hashlib.sha256(path.read_bytes()).hexdigest()

    candidate.mkdir(parents=True)
    installer.write_bytes(b"inert sample; never executed")
    manifest.update(maintenance={"schema_version": 3, "persistent_owner_catalog": {}})
    source = deepcopy(manifest)
    source["build_id"] = publisher.MANAGED_SOURCE
    source["program_files"].append({"path": "old-inert-marker", "sha256": "f" * 64, "size_bytes": 1})
    source_path = installation / "releases" / publisher.MANAGED_SOURCE / "yichen-release-manifest.json"
    write(source_path, source)
    monkeypatch.setattr(publisher, "MANAGED_SOURCE_MANIFEST", sha(source_path))
    old["seals"]["baseline_manifest_sha256"] = sha(source_path)
    old["raw_worker_derivation"]["base_manifest_sha256"] = sha(source_path)
    manifest_path = candidate / "yichen-release-manifest.json"
    write(manifest_path, manifest)
    fresh["manifest_sha256"] = old["seals"]["candidate_manifest_sha256"] = sha(manifest_path)
    old["raw_worker_derivation"]["child_manifest_sha256"] = sha(manifest_path)
    compiled.update(source_root=str(candidate), output=str(installer), sha256=sha(installer), length=installer.stat().st_size)
    fresh.update(candidate=str(candidate), installer=str(installer), installer_sha256=sha(installer))
    old.update(candidate=str(candidate), input_installer=str(installer), backup_root=str(backup))
    old["seals"]["installer_sha256"] = sha(installer)
    late["seals"] = deepcopy(old["seals"])
    cpu["target"].update(manifest_sha256=sha(manifest_path), installer_sha256=sha(installer))
    write(Path(str(installer) + ".json"), compiled)
    base_installer = tmp_path / "build/base.exe"
    base["installer"] = str(base_installer)
    write(Path(str(base_installer) + ".json"), {"status": "compiled_not_runtime_accepted", "build_id": base["build_id"],
        "sha256": base["installer_sha256"], "cpu_data_companion": None})
    fresh_path, base_path = fresh_root / "receipt.json", base_root / "receipt.json"
    for path, value in ((fresh_path, fresh), (base_path, base)):
        write(path, value)
        for row in value["steps"]:
            write(path.parent / (row["name"] + ".exit.json"), row)
    old["input_receipts"] = {"fresh": {"path": str(base_path), "sha256": sha(base_path)}}
    journal_path = backup / ("yichen-upgrade-" + late["session_id"]) / "maintenance-journal.json"
    inventory = journal_path.parent / "backup-inventory.json"
    write(inventory, {"scope": "inert control metadata; actual backup verifier covered in Node fixture"})
    journal = {"request": {"session_id": late["session_id"], "program_root": str(source_path.parent)},
        "phase": "activated_without_data_migration", "activation": {"previous": old["managed_source"]["source_activation"],
            "candidate": late["transaction_proof"]["active_descriptor"]}, "program_only_validation": {"data_snapshot_unchanged": True},
        "owner_validation": None, "inventory_sha256": sha(inventory)}
    late["commit"]["journal_path"] = str(journal_path)
    write(journal_path, journal)
    write(backup / "installer-result.json", late["commit"])
    write(backup / "installer-result.started.json", {"session_id": late["session_id"]})
    write(installation / "active-release.json", late["transaction_proof"]["active_descriptor"])
    old_path = run / "receipt.json"
    write(old_path, old); write(late_path, late); write(cpu_path, cpu)
    before = old_path.read_bytes()
    recovery_path = tmp_path / ".validation/recovery/receipt.json"
    recovery_log = recovery_path.parent / "maintenance-contracts.stdout.log"
    recovery_log.parent.mkdir(parents=True)
    recovery_log.write_text("\n".join("::" + name + " ... ok" for name in publisher.REQUIRED), encoding="utf-8")
    recovery["stdout_sha256"] = sha(recovery_log)
    write(recovery_path, recovery)
    output.parent.mkdir()
    monkeypatch.setattr(publisher, "validate_compiled_packaging", lambda *args, **kwargs: {"binding": {"scope": "inert recipe boundary"}, "record": None})
    monkeypatch.setattr(publisher, "companion_binding", lambda *args: None)
    monkeypatch.setattr(publisher, "validate_owner_transition", lambda *args: "same_contract")
    monkeypatch.setattr(__import__("installer_cpu_companion"), "cpu_readiness", lambda *args: fresh["cpu_dependency_readiness"])
    write(fresh_root / "cpu-required-files.stdout.log", {})
    calls = []

    def typed_bridge(*args):
        calls.append((args[0], args[1], args[4]["status"], args[4]["commit"]))
        return {"scope": "isolated source/history/CPU artifact boundary"}

    monkeypatch.setattr(publisher, "read_composite_evidence", typed_bridge)
    publisher.publish(candidate, installer, fresh_path, old_path, recovery_path, output, base_path,
        late_terminal_path=late_path, independent_cpu_path=cpu_path)
    accepted = json.loads(Path(str(output) + ".json").read_text())
    assert calls == [(late_path, cpu_path, "HOLD_failed_or_unknown_no_replay", None)]
    assert old_path.read_bytes() == before and output.read_bytes() == installer.read_bytes()
    assert accepted["kind"] == "accepted_internal_raw_worker_composite_release"
    assert accepted["source_build_id"] == publisher.MANAGED_SOURCE and accepted["installation_base_build_id"] == publisher.MANAGED_BASE
    assert accepted["limitations"]["managed_notebook_after_readback_performed"] is False
    assert accepted["limitations"]["original_upgraded_instance_cpu_verified"] is False
    assert accepted["limitations"]["a07_to_a09_direct_update_executed"] is False
    assert accepted["update_acceptance"]["original_status"] == "HOLD_failed_or_unknown_no_replay"


def timeout_evidence():
    values = list(evidence())
    report, cpu = values[5], values[5]["installed_cpu_speech"]
    report.update(status="HOLD_failed_or_unknown_no_replay", failure={"code": "owner_readback.cpu_speech_failed_no_replay"},
        natural_exit=None, exit_acknowledgement=None, application_output_completion=None)
    report["counters"]["normal_exit_dispatches"] = 0
    report["processes"][0]["exit"] = None
    cpu.update(status="failed", error_code="owner_readback.request_rejected", enabled=True,
        http_failure={"method": "POST", "path": "/api/test/speech/synthesize", "outcome": "rejected", "http_status": 409,
            "code": "speech.inference_timed_out"}, attempts=[{"index": 1, "status": "dispatch_attempted", "synthesis_elapsed_ms": 45088.37820000001}])
    for key in ("cpu_health_receipts_verified", "worker_process", "worker_reuse"):
        cpu.pop(key)
    report["owner_http_commands"] = [{"method": "POST", "path": row["path"], "outcome": "succeeded", "http_status": 200}
        for row in report["owner_http_commands"][:-2]] + [deepcopy(cpu["http_failure"])]
    return values


def test_known_cpu_timeout_requires_explicit_approval_and_keeps_failed_report_unchanged():
    values = timeout_evidence()
    before = deepcopy(values)
    with pytest.raises(ValueError, match="independent_actual_target_cpu"):
        publisher.validate_composite_reports(*values)
    publisher.validate_composite_reports(*values, accept_known_cpu_timeout_a09=True)
    assert values == before and values[5]["status"] == "HOLD_failed_or_unknown_no_replay"
    assert "cpu_health_receipts_verified" not in values[5]["installed_cpu_speech"]


@pytest.mark.parametrize("change", ["other-error", "not-executed", "second-request", "automatic-retry", "other-duration", "fake-health",
    "preconfiguration-failed", "foreign-worker"], ids=str)
def test_known_cpu_timeout_does_not_accept_other_failures_or_omit_preconditions(change):
    values = timeout_evidence()
    report, cpu = values[5], values[5]["installed_cpu_speech"]
    if change == "other-error": cpu["http_failure"]["code"] = "speech.dependencies_not_ready"
    elif change == "not-executed": cpu["attempts"] = []
    elif change == "second-request": cpu["attempts"].append({"index": 2})
    elif change == "automatic-retry": cpu["automatic_retries"] = 1
    elif change == "other-duration": cpu["attempts"][0]["synthesis_elapsed_ms"] = 120000
    elif change == "fake-health": cpu["cpu_health_receipts_verified"] = True
    elif change == "preconfiguration-failed": report["owner_http_commands"][0]["outcome"] = "rejected"
    else: report["installed_worker"] = {**report["installed_worker"], "sha256": "0" * 64}
    with pytest.raises(ValueError, match=r"release\."):
        publisher.validate_composite_reports(*values, accept_known_cpu_timeout_a09=True)


def test_known_cpu_timeout_requires_the_two_actual_receipt_hashes_before_reading_history(tmp_path, monkeypatch):
    report, exit_receipt = tmp_path / "cpu.json", tmp_path / "exit.json"
    report.write_bytes(b"inert unrelated failure")
    exit_receipt.write_bytes(b"inert unrelated exit")
    args = (None, report, None, None, None, None, None, None, None)
    with pytest.raises(ValueError, match="exact_receipts_required"):
        publisher.read_composite_evidence(*args, accept_known_cpu_timeout_a09=True, cpu_exit_path=exit_receipt)
    monkeypatch.setattr(publisher, "KNOWN_CPU_TIMEOUT_SHA", hashlib.sha256(report.read_bytes()).hexdigest())
    with pytest.raises(ValueError, match="exact_receipts_required"):
        publisher.read_composite_evidence(*args, accept_known_cpu_timeout_a09=True, cpu_exit_path=exit_receipt)


def test_known_cpu_timeout_exit_is_only_lifecycle_not_cpu_pass_or_new_login():
    report = timeout_evidence()[5]
    target = report["application_process"]
    reference = {"path": "I:/synthetic/failed.json", "sha256": publisher.KNOWN_CPU_TIMEOUT_SHA}
    program = Path(target["executable"]).parent
    value = {"schema_version": 1, "kind": "internal_release_failed_fresh_cpu_app_normal_exit", "status": "passed",
        "original_hold": reference, "target": report["target"], "target_process": target, "identity_binding": report["registration"]["identity"],
        "native_binding": {"build_id": publisher.COMPOSITE_TARGET, "program_root": str(program), "data_root": str(program / "data")},
        "normal_exit_dispatches": 1, "identity_login_calls": 0, "synthesis_calls": 0, "configuration_writes": 0,
        "original_hold_unchanged": True, "original_controller_stdout_eof_observed": False,
        "exit_acknowledgement": {"kind": "acknowledged", "accepted": True},
        "natural_exit": {"status": "exited", "pid": target["pid"], "natural_exit_code": 0, "timed_out": False},
        "commands": [{"command": name, "outcome": "succeeded"} for name in
            ("identity.auth_status", "desktop.version_maintenance", "desktop.exit_plan", "desktop.exit_confirm")]}
    publisher.validate_known_cpu_exit(value, report, reference)
    for change in ("different-process", "new-login", "second-synthesis", "false-eof"):
        bad = deepcopy(value)
        if change == "different-process": bad["target_process"]["creation_ticks_utc"] += "1"
        elif change == "new-login": bad["identity_login_calls"] = 1
        elif change == "second-synthesis": bad["synthesis_calls"] = 1
        else: bad["original_controller_stdout_eof_observed"] = True
        with pytest.raises(ValueError, match="independent_exit_unproven"):
            publisher.validate_known_cpu_exit(bad, report, reference)


def test_composite_hold_shape_keeps_uncompleted_history_marker_absent_without_claiming_it_passed():
    values = timeout_evidence()
    publisher.validate_composite_reports(*values, accept_known_cpu_timeout_a09=True)
    assert "historical_receipts_unchanged" not in values[3]["managed_source"]
    for recorded in (True, False, None):
        changed = deepcopy(values)
        changed[3]["managed_source"]["historical_receipts_unchanged"] = recorded
        with pytest.raises(ValueError, match="original_hold_scope_changed"):
            publisher.validate_composite_reports(*changed, accept_known_cpu_timeout_a09=True)
