from __future__ import annotations

from datetime import date, datetime, time, timedelta, timezone

import pytest
from pydantic import ValidationError

from core.beichen_hub.xingshi_graph.formal_analysis import (
    XingshiFormalArtifactStore,
    XingshiFormalPreparePayload,
    XingshiFormalProposalEnvelope,
    _sha256_json,
    _sha256_parts,
    formal_memory_source_fingerprint_sha256,
    prepare_formal_source,
)


def _window(period_key: str) -> tuple[int, int]:
    start = datetime.combine(
        date.fromisoformat(period_key),
        time.min,
        tzinfo=timezone.utc,
    )
    return (
        int(start.timestamp() * 1000),
        int((start + timedelta(days=1)).timestamp() * 1000),
    )


def _target(period_key: str) -> dict[str, object]:
    task_kind = "daily_event"
    journal_id = f"daily:{task_kind}:{period_key}"
    return {
        "journal_id": journal_id,
        "expected_revision": None,
        "snapshot_sha256": _sha256_json(None),
        "snapshot": None,
        "absence_proof_sha256": _sha256_json(
            {
                "proof_kind": "xingshi.daily_target_absent_at_freeze.v1",
                "workspace_id": "workspace-1",
                "task_kind": task_kind,
                "period_key": period_key,
                "journal_id": journal_id,
            }
        ),
    }


def _organizer_member(index: int, text: str) -> dict[str, object]:
    canonical_memory_id = f"20260826-{index:09d}+0000-{index:010d}"
    actor = {
        "kind": "human",
        "channel_account_id": f"account-{index}",
        "display_name_snapshot": f"Subject {index}",
    }
    path = {
        "ingress_domain": "yichen_native",
        "stable_endpoint": "native:desktop-main",
        "activity_scope": f"conversation:{index}",
    }
    body_parts = [{"kind": "text", "part_id": f"part-{index}", "text": text}]
    final = {
        "schema_name": "beichen.final_standard_information",
        "schema_version": "1.0",
        "information_id": f"information-{index}",
        "direction": "inbound",
        "category": "human_message",
        "path": path,
        "actor": actor,
        "content": body_parts,
        "runtime": {"run_id": f"source-run-{index}"},
    }
    zones = {
        "zone_schema_version": 1,
        "canonical_memory_id": canonical_memory_id,
        "path": path,
        "memory_type": "inbound.human_message",
        "source_identity": {
            "actor": actor,
            "source": {"information_id": f"information-{index}"},
            "identity_snapshot": {},
        },
        "body_parts": body_parts,
        "relations": [],
        "memory_status": {"state": "complete", "objective_report": None},
    }
    organizer_input = {
        "input_schema_version": 1,
        "input_revision": 1,
        "canonical_memory_id": canonical_memory_id,
        "origin_m01_seq": index,
        "information_id": f"information-{index}",
        "final_hash": f"{index:064x}",
        "journal_content_hash": f"{index + 1:064x}",
        "final_standard_information": final,
        "zones": zones,
        "renderer_version": "xingshi.formal_memory.render.v1",
        "projection_version": "xingshi.formal_memory.projection.v1",
    }
    organizer_input["input_sha256"] = _sha256_json(organizer_input)
    member = {
        "organizer_input_seq": index,
        "canonical_memory_id": canonical_memory_id,
        "memory_revision": 1,
        "origin_kind": "initial",
        "origin_m01_seq": index,
        "organizer_input_sha256": organizer_input["input_sha256"],
        "organizer_input": organizer_input,
    }
    member["member_sha256"] = _sha256_json(
        {
            key: value
            for key, value in member.items()
            if key != "organizer_input"
        }
    )
    return member


def _prepare_payload(
    members: list[dict[str, object]],
) -> XingshiFormalPreparePayload:
    period_key = "2026-08-26"
    window_start, window_end = _window(period_key)
    target = _target(period_key)
    cutoff = max((int(member["organizer_input_seq"]) for member in members), default=0)
    manifest = {
        "m01_cutoff_seq": cutoff,
        "organizer_input_cutoff_seq": cutoff,
        "selection_rule_version": 1,
        "members": members,
    }
    manifest["manifest_sha256"] = _sha256_json(manifest)
    bundle = {
        "schema_version": 3,
        "bundle_id": "pending",
        "run_id": "formal-run-1",
        "workspace_id": "workspace-1",
        "task_kind": "daily_event",
        "period_key": period_key,
        "timezone_name": "UTC",
        "window_start_unix_ms": window_start,
        "window_end_exclusive_unix_ms": window_end,
        "source_fingerprint_sha256": "0" * 64,
        "target_journal_binding": target,
        "organizer_input_manifest": manifest,
        "bundle_sha256": "0" * 64,
    }
    bundle["source_fingerprint_sha256"] = formal_memory_source_fingerprint_sha256(
        bundle
    )
    bundle["bundle_sha256"] = _sha256_json(
        {
            key: value
            for key, value in bundle.items()
            if key not in {"bundle_id", "bundle_sha256"}
        }
    )
    bundle["bundle_id"] = "xmbundle_" + _sha256_parts(
        "formal-run-1",
        period_key,
        str(bundle["bundle_sha256"]),
    )
    return XingshiFormalPreparePayload.model_validate(
        {
            "schema_version": 1,
            "run_id": "formal-run-1",
            "workspace_id": "workspace-1",
            "task_kind": "daily_event",
            "period_key": period_key,
            "generation": 1,
            "source_fingerprint_sha256": bundle["source_fingerprint_sha256"],
            "timezone_name": "UTC",
            "window_start_unix_ms": window_start,
            "window_end_exclusive_unix_ms": window_end,
            "graph_id": "graph-1",
            "graph_hash": "3" * 64,
            "binding_version": 1,
            "prompt_bundle_hash": "4" * 64,
            "output_contract_version": 1,
            "route": {
                "channel_id": "channel-1",
                "model_id": "model-1",
                "generation": 1,
            },
            "target_journal_binding": target,
            "formal_memory_source_bundle": {
                "bundle_id": bundle["bundle_id"],
                "bundle_sha256": bundle["bundle_sha256"],
                "frozen_bundle": bundle,
            },
        }
    )


def test_current_organizer_manifest_projects_complete_primary_content(tmp_path) -> None:
    payload = _prepare_payload(
        [
            _organizer_member(1, "first complete dialogue"),
            _organizer_member(2, "second complete dialogue"),
        ]
    )
    store = XingshiFormalArtifactStore(tmp_path / "formal")
    prepared = prepare_formal_source(None, store, payload)
    receipt = prepared["receipt"]
    manifest = store.load_source_manifest(
        receipt["manifest_ref"],
        receipt["manifest_sha256"],
    )
    assert manifest["record_coverage_count"] == 2
    assert manifest["organizer_input_manifest_sha256"] == (
        payload.formal_memory_source_bundle.frozen_bundle.organizer_input_manifest.manifest_sha256
    )
    batch_text = "\n".join(
        fragment["text"]
        for item in receipt["reading_view"]["batches"]
        for fragment in store.load_evidence_batch(item["batch_ref"])["fragments"]
    )
    assert "first complete dialogue" in batch_text
    assert "second complete dialogue" in batch_text


def test_optional_rows_stay_omitted_and_fast_map_is_not_an_input() -> None:
    value = {
        "schema_version": 1,
        "proposal_mode": "task_bound_direct",
        "run_id": "formal-run-1",
        "step_id": "formal-step-1",
        "source_manifest_sha256": "a" * 64,
        "events": [{"summary": "event", "source_refs": ["source-1"]}],
        "cognitions": [],
        "cognition_revisions": [],
        "relationships": [],
        "temporary_knowledge": [
            {
                "knowledge_id": "knowledge-1",
                "content": "temporary fact",
                "source_refs": ["source-1"],
            }
        ],
        "organizations": [],
        "organization_memberships": [],
        "journals": [],
        "self_reflection": None,
    }
    envelope = XingshiFormalProposalEnvelope.model_validate(value)
    current = envelope.model_dump(mode="json", exclude_none=True)
    assert "notes" not in current["events"][0]
    assert "score" not in current["events"][0]
    assert "classification_basis" not in current["temporary_knowledge"][0]
    assert "cognition_fast_map" not in current

    with_fast_map = dict(value)
    with_fast_map["cognition_fast_map"] = []
    with pytest.raises(ValidationError):
        XingshiFormalProposalEnvelope.model_validate(with_fast_map)


def test_monthly_journal_requires_body_but_not_plan_fields() -> None:
    common = {
        "kind": "monthly",
        "journal_id": "2026-08",
        "title": "Monthly journal",
        "period_start": "2026-08-01",
        "period_end": "2026-09-01",
        "source_refs": [],
    }
    value = {
        "schema_version": 1,
        "proposal_mode": "task_bound_direct",
        "run_id": "formal-run-1",
        "step_id": "formal-step-1",
        "source_manifest_sha256": "a" * 64,
        "events": [],
        "cognitions": [],
        "cognition_revisions": [],
        "relationships": [],
        "temporary_knowledge": [],
        "organizations": [],
        "organization_memberships": [],
        "journals": [{**common, "content": "required body"}],
        "self_reflection": None,
    }
    assert XingshiFormalProposalEnvelope.model_validate(value).journals[0].content
    value["journals"] = [common]
    with pytest.raises(ValidationError):
        XingshiFormalProposalEnvelope.model_validate(value)
