from __future__ import annotations

import copy
from pathlib import Path
import runpy

import pytest

from core.beichen_hub.xingshi_graph import formal_analysis as formal


def annual_prepare(*, current: bool, period: str = "2026") -> dict:
    task = formal.XingshiFormalTaskKind.YEARLY_JOURNAL
    run_id, workspace = "yearly-run", "workspace-1"
    target = {"journal_id": period, "expected_revision": None, "snapshot": None,
        "snapshot_sha256": formal._sha256_json(None),
        "absence_proof_sha256": formal._target_journal_absence_proof_sha256(
            workspace_id=workspace, task_kind=task, period_key=period, journal_id=period)}
    start, end = formal._formal_period_window_for_timezone(task, period, "Asia/Hong_Kong",
        yearly_target_year=current)
    manifest = {"m01_cutoff_seq": 0, "organizer_input_cutoff_seq": 0, "selection_rule_version": 1, "members": []}
    manifest["manifest_sha256"] = formal._sha256_json(manifest)
    memory = {"schema_version": 4 if current else 3, "run_id": run_id, "workspace_id": workspace,
        "task_kind": task.value, "period_key": period, "timezone_name": "Asia/Hong_Kong",
        "window_start_unix_ms": start, "window_end_exclusive_unix_ms": end,
        "target_journal_binding": target, "organizer_input_manifest": manifest}
    memory["source_fingerprint_sha256"] = formal.formal_memory_source_fingerprint_sha256(memory)
    memory["bundle_sha256"] = formal._sha256_json(memory)
    memory["bundle_id"] = "xmbundle_" + formal._sha256_parts(run_id, period, memory["bundle_sha256"])
    host = {"schema_version": 3 if current else 2, "run_id": run_id, "workspace_id": workspace,
        "task_kind": task.value, "period_key": period,
        "formal_memory_source_fingerprint_sha256": memory["source_fingerprint_sha256"],
        "formal_memory_source_bundle": memory, "source_period_keys": [], "source_weekly_period_keys": [],
        "source_monthly_period_keys": [], "trigger_run_id": None, "prior_month_period_key": None,
        "prior_month_journal": None, "target_journal_binding": target, "journals": [],
        "commit_receipts": [], "run_receipts": []}
    host["coverage_sha256"] = formal.host_business_source_coverage_sha256(schema_version=2 if current else 1,
        task_kind=task, period_key=period, source_period_keys=[], source_weekly_period_keys=[], source_monthly_period_keys=[])
    host["source_fingerprint_sha256"] = formal.host_business_source_fingerprint_sha256(host)
    host["bundle_sha256"] = formal._sha256_json({key: value for key, value in host.items()
        if not (key in {"source_weekly_period_keys", "source_monthly_period_keys"} and not value)})
    host["bundle_id"] = "xbundle_" + formal._sha256_parts(run_id, period, host["bundle_sha256"])
    return {"schema_version": 1, "run_id": run_id, "workspace_id": workspace, "task_kind": task.value,
        "period_key": period, "generation": 1, "supersedes_run_id": None, "supersession_kind": None,
        "source_fingerprint_sha256": host["source_fingerprint_sha256"], "timezone_name": "Asia/Hong_Kong",
        "window_start_unix_ms": start, "window_end_exclusive_unix_ms": end,
        "graph_id": "default", "graph_hash": "a" * 64, "binding_version": 1, "prompt_bundle_hash": "b" * 64,
        "output_contract_version": 1, "route": {"channel_id": "process_openai", "model_id": "controlled", "generation": 1},
        "target_journal_binding": target, "formal_memory_source_bundle": None,
        "host_business_bundle": {"bundle_id": host["bundle_id"], "bundle_sha256": host["bundle_sha256"], "frozen_bundle": host}}


@pytest.mark.parametrize("current", [False, True])
def test_yearly_empty_source_roundtrip_preserves_frozen_binding_and_target_dates(tmp_path, current):
    raw = annual_prepare(current=current)
    original = copy.deepcopy(raw)
    bridge = runpy.run_path(str(Path(__file__).resolve().parents[1] / "fixtures/xingshi_yearly_period_bridge.py"))
    result = bridge["roundtrip"](raw, tmp_path / "formal")
    assert raw == original
    assert result["bundle"] == raw["host_business_bundle"]["frozen_bundle"]
    journal = result["proposal"]["journals"][0]
    assert journal["journal_id"] == "2026"
    assert (journal["period_start"], journal["period_end"]) == ("2026-01-01", "2026-12-31")
    assert journal["source_refs"] == []
    assert len(result["input_sha256"]) == len(result["continuation_sha256"]) == 64
    assert ("本期年记归属2026年，回顾2025年，展望2026年" in result["prompt"]) is current
    replay = bridge["roundtrip"](raw, tmp_path / "formal")
    assert replay["receipt"] == result["receipt"]
    assert replay["input_sha256"] == result["input_sha256"]
    assert replay["continuation_sha256"] == result["continuation_sha256"]


@pytest.mark.parametrize("current", [False, True])
def test_yearly_source_versions_reject_window_or_memory_downgrade(current):
    raw = annual_prepare(current=current)
    alternate = annual_prepare(current=not current)
    for key in ("window_start_unix_ms", "window_end_exclusive_unix_ms"):
        invalid = copy.deepcopy(raw)
        invalid[key] = alternate[key]
        with pytest.raises(ValueError, match="window"):
            formal.XingshiFormalPreparePayload.model_validate(invalid)
    invalid = copy.deepcopy(raw)
    memory = invalid["host_business_bundle"]["frozen_bundle"]["formal_memory_source_bundle"]
    memory["schema_version"] = 3 if current else 4
    with pytest.raises(ValueError):
        formal.XingshiFormalPreparePayload.model_validate(invalid)


def test_yearly_coverage_versions_bind_sparse_previous_year_and_keep_legacy_bytes():
    common = dict(task_kind="yearly_journal", period_key="2026", source_period_keys=[], source_weekly_period_keys=[])
    legacy = formal.host_business_source_coverage_sha256(**common, source_monthly_period_keys=["2026-02", "2026-12"])
    assert legacy == formal._sha256_json({"schema_version": 1, **common, "source_monthly_period_keys": ["2026-02", "2026-12"]})
    current = formal.host_business_source_coverage_sha256(schema_version=2, **common, source_monthly_period_keys=["2025-02", "2025-12"])
    assert current != legacy
    with pytest.raises(ValueError):
        formal.host_business_source_coverage_sha256(schema_version=2, **common, source_monthly_period_keys=["2026-02"])
    with pytest.raises(ValueError):
        formal.host_business_source_coverage_sha256(**common, source_monthly_period_keys=["2025-02"])
    with pytest.raises(ValueError):
        formal.host_business_source_coverage_sha256(schema_version=2, task_kind="monthly_journal", period_key="2026-02",
            source_period_keys=[], source_weekly_period_keys=[], source_monthly_period_keys=[])


def test_new_yearly_memory_version_cannot_be_used_for_weekly_or_monthly_sources():
    for kind, period in [("weekly_journal", "2026-W01"), ("monthly_journal", "2026-01")]:
        memory = annual_prepare(current=True)["host_business_bundle"]["frozen_bundle"]["formal_memory_source_bundle"]
        memory["task_kind"], memory["period_key"] = kind, period
        with pytest.raises(ValueError, match="yearly-only"):
            formal.XingshiFormalMemorySourceBundle.model_validate(memory)
