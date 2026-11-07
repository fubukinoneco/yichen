from copy import deepcopy
import importlib.util
from pathlib import Path

import pytest


spec = importlib.util.spec_from_file_location("split_prior_fixture", Path(__file__).with_name("test_committed_release_supplement.py"))
prior = importlib.util.module_from_spec(spec)
spec.loader.exec_module(prior)
publisher = prior.publisher


def split_evidence():
    original, supplement = prior.evidence()
    old_cpu = supplement["installed_cpu_speech"]
    supplement.update(status="HOLD_failed_or_unknown_no_replay", stage="installed_cpu_speech",
                      failure={"code": "internal_update.owner_hook_failed", "owner_code": "owner_readback.cpu_speech_failed_no_replay"})
    reference = {"content_sha256": "a" * 64, "size_bytes": 100, "imported": {"audio": "references/reference-" + "a" * 32 + ".wav"}}
    supplement["installed_cpu_speech"] = {"status": "failed", "automatic_retries": 0, "prewarm_calls": 0, "attempts": [{}],
        "reference": reference, "http_failure": {"http_status": 409, "outcome": "rejected", "path": "/api/test/speech/synthesize"}}
    historical_identity = supplement["owner_readback"]["after"]["native_persistent_owners"]["normal_identity"]
    counters = {"installer_starts": 0, "app_starts": 0, "identity_creates": 0, "seed_replays": 0,
                "model_chat_calls": 0, "business_retries": 0, "normal_exit_dispatches": 1}
    history = {"original": {"path": "old.json", "sha256": "1" * 64}, "supplement": {"path": "a03.json", "sha256": "2" * 64}}
    settlement = {"schema_version": 1, "kind": "internal_release_original_instance_settlement", "status": "passed",
        "history": history, "original_receipts_unchanged": True, "normal_identity": {key: historical_identity[key]
            for key in ("person_id", "device_id", "workspace_id", "process")}, "counters": counters,
        "natural_exit": {"status": "exited", "natural_exit_code": 0}, "exit_acknowledgement": {"kind": "acknowledged", "accepted": True},
        "original_installer_natural_exit": {"code": 0, "signal": None}, "installer_output_completion": supplement["installer_output_completion"],
        "cdp_disconnected": True}
    program = prior.ROOT / ".validation/split-fresh-fixture/installed-baseline"
    fresh = {"installed_program": str(program)}
    fresh_ref = {"path": "fresh.json", "sha256": "3" * 64}
    identity = {"person_id": "8" * 64, "device_id": "9" * 32, "workspace_id": "0" * 32}
    process = {"pid": 101, "creation_ticks_utc": "123456789012345678", "executable": str(program / "yichen.exe")}
    python = str(program / "runtime/beichen-sidecar/_internal/runtime/gpt-sovits-minimal/python-runtime/python.exe")
    cpu = {"schema_version": 1, "kind": "internal_release_short_layout_cpu_acceptance", "status": "passed", "history": history,
        "original_receipts_unchanged": True, "counters": {**counters, "app_starts": 1, "identity_creates": 1},
        "registration": {"initial_identity_count": 0, "normal_formal_device": True, "device_created": True,
            "password_persisted": False, "backup_outside_data": True, "backup_bytes_equal": True, "identity": identity},
        "application_process": process, "path_observation": {"program_root": str(program),
            "scope": "sealed_python_native_inventory_projection_for_this_flat_root_only", "inference_or_other_installation_paths_proved": False},
        "natural_exit": {"code": 0, "signal": None}, "exit_acknowledgement": {"kind": "acknowledged", "accepted": True},
        "application_output_completion": supplement["installer_output_completion"], "cdp_disconnected": True, "fresh": fresh_ref,
        "owner_http_commands": [{"method": "POST", "path": path} for path in ["/api/llm/sovits/references/import",
            "/api/llm/channels", "/api/settings", "/api/test/speech/synthesize", "/api/test/speech/synthesize"]]}
    nested = {**old_cpu, "kind": "installed_fresh_cpu_speech_acceptance", "owner": identity,
        "data_root": str(program / "data"), "external_model_calls": 0, "gpu_downloads": 0, "paid_provider_calls": 0,
        "configuration_requested_sha256": "b" * 64,
        "configuration_readback": {"requested_channel_and_other_channel_values_verified": True, "only_tts_role_changed": True,
            "roles_before": {"primary_chat": None, "tts": None}, "roles_after": {"primary_chat": None,
                "tts": {"enabled": True, "channel_id": "gpt_sovits_minimal", "model_id": "gpt_sovits_minimal_v2proplus"}}},
        "reference": {**reference, "imported": {"voice_id": "official-base", "content_sha256": reference["content_sha256"],
            "size_bytes": 100, "audio": "references/reference-" + "b" * 32 + ".wav"}},
        "fresh_installation_source": {**fresh_ref, "build_id": original["seals"]["candidate_build"],
            "manifest_sha256": original["seals"]["candidate_manifest_sha256"] if "candidate_manifest_sha256" in original["seals"] else "4" * 64,
            "installer_sha256": original["seals"]["installer_sha256"], "independent_of_original_upgrade_instance": True},
        "worker_reuse": {"status": "verified"}, "worker_process": {"status": "verified_installed_interpreter", "observation_attempts": 1,
            "expected_executable": python, "observed": {"pid": 55, "executable": python, "creation_ticks_utc": "123456789012345678"},
            "public_worker_pids": [55, 55]}}
    original["seals"]["candidate_manifest_sha256"] = nested["fresh_installation_source"]["manifest_sha256"]
    nested["attempts"] = [{"index": index, "status": "passed", "synthesis_elapsed_ms": 1000.5,
        "health": {"effective": {"ok": True, "voice": "official-base", "effective_mode": "cpu_fp32",
            "effective_options": {"mode": "cpu_fp32", "num_threads": 4}, "worker_pid": 55, "engine_loads": 1,
            "request_index": index, "engine_reused": index == 2}}, "pcm": {"nonzero_samples": 8}} for index in (1, 2)]
    cpu["installed_cpu_speech"] = nested
    return original, supplement, settlement, cpu, fresh


def test_split_acceptance_keeps_both_hold_verdicts_and_distinct_identity_and_layout():
    values = split_evidence()
    snapshot = deepcopy(values)
    result = publisher.split_stage_view(*values)
    assert values == snapshot
    assert result["status"] == values[1]["status"] == "HOLD_failed_or_unknown_no_replay"
    assert result["owner_readback"]["after"]["native_persistent_owners"]["normal_identity"] != values[3]["registration"]["identity"]
    assert "exit" not in values[0]["processes"][0]


@pytest.mark.parametrize("case", ["empty-backup", "unknown-historical-cpu", "cpu-greenwashed", "seed-replayed", "wrong-settlement-identity",
    "settlement-no-ack", "settlement-no-eof", "fresh-not-first", "old-identity-borrowed", "app-wrong-root", "fresh-no-exit",
    "cpu-only-status", "wrong-python", "worker-pid-mismatch", "second-engine-load", "gpu-mode", "missing-audio", "extra-chat-write",
    "wrong-reference", "changed-other-role", "bool-counter", "fake-preservation"])
def test_split_refuses_incomplete_unknown_replayed_or_cross_instance_proofs(case):
    original, supplement, settlement, cpu, fresh = split_evidence()
    if case == "empty-backup": original["backup_readback"]["old-data"]["files"] = 0
    elif case == "unknown-historical-cpu": supplement["installed_cpu_speech"]["http_failure"]["outcome"] = "unknown"
    elif case == "cpu-greenwashed": supplement["status"] = "passed"
    elif case == "seed-replayed": cpu["counters"]["seed_replays"] = 1
    elif case == "wrong-settlement-identity": settlement["normal_identity"]["device_id"] = "a" * 32
    elif case == "settlement-no-ack": settlement["exit_acknowledgement"] = {"kind": "unknown_transport"}
    elif case == "settlement-no-eof": settlement["installer_output_completion"] = {"complete": True}
    elif case == "fresh-not-first": cpu["registration"]["initial_identity_count"] = 1
    elif case == "old-identity-borrowed": cpu["registration"]["identity"] = {k: settlement["normal_identity"][k] for k in ("person_id", "device_id", "workspace_id")}
    elif case == "app-wrong-root": cpu["application_process"]["executable"] = str(prior.ROOT / "foreign/yichen.exe")
    elif case == "fresh-no-exit": cpu["natural_exit"] = {"code": None, "signal": None}
    elif case == "cpu-only-status": cpu["installed_cpu_speech"] = {"status": "passed"}
    elif case == "wrong-python": cpu["installed_cpu_speech"]["worker_process"]["observed"]["executable"] = str(prior.ROOT / "foreign/python.exe")
    elif case == "worker-pid-mismatch": cpu["installed_cpu_speech"]["worker_process"]["public_worker_pids"][1] = 56
    elif case == "second-engine-load": cpu["installed_cpu_speech"]["attempts"][1]["health"]["effective"]["engine_loads"] = 2
    elif case == "gpu-mode": cpu["installed_cpu_speech"]["attempts"][0]["health"]["effective"]["effective_mode"] = "gpu_fp32"
    elif case == "missing-audio": cpu["installed_cpu_speech"]["attempts"][0]["pcm"]["nonzero_samples"] = 0
    elif case == "extra-chat-write": cpu["owner_http_commands"].append({"method": "POST", "path": "/api/agent/v1/beichen/conversation/send"})
    elif case == "wrong-reference": cpu["installed_cpu_speech"]["reference"]["content_sha256"] = "f" * 64
    elif case == "changed-other-role": cpu["installed_cpu_speech"]["configuration_readback"]["roles_after"]["primary_chat"] = {"enabled": True}
    elif case == "bool-counter": cpu["counters"]["seed_replays"] = False
    elif case == "fake-preservation": cpu["installed_cpu_speech"]["preservation"] = {"status": "passed"}
    with pytest.raises((ValueError, KeyError)):
        publisher.split_stage_view(original, supplement, settlement, cpu, fresh)
