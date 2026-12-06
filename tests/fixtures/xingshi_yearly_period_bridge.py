"""Opt-in Rust/Python annual receipt roundtrip, without a model or product runtime."""

from __future__ import annotations

import json
from pathlib import Path
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from core.beichen_hub.xingshi_graph import formal_analysis as formal


def roundtrip(raw: dict, directory: Path) -> dict:
    prepare = formal.XingshiFormalPreparePayload.model_validate(raw)
    store = formal.XingshiFormalArtifactStore(directory)
    try:
        return _roundtrip_with_store(prepare, store)
    finally:
        store.close()


def _roundtrip_with_store(prepare, store) -> dict:
    receipt = formal.prepare_host_business_projection(store, prepare)["receipt"]
    bundle = prepare.host_business_bundle.frozen_bundle
    route = prepare.route
    submit = formal.XingshiFormalSubmitPayload.model_validate({
        "run_id": prepare.run_id, "job_id": "yearly-bridge-job", "step_id": "03-yearly-journal-write",
        "attempt": 1, "workspace_id": prepare.workspace_id, "actor_id": "bridge-owner",
        "task_kind": "yearly_journal", "period_key": prepare.period_key,
        "timezone_name": prepare.timezone_name, "window_start_unix_ms": prepare.window_start_unix_ms,
        "window_end_exclusive_unix_ms": prepare.window_end_exclusive_unix_ms,
        "generation": prepare.generation, "supersedes_run_id": prepare.supersedes_run_id,
        "supersession_kind": prepare.supersession_kind,
        "source_fingerprint_sha256": prepare.source_fingerprint_sha256,
        "target_journal_binding": prepare.target_journal_binding.model_dump(mode="json"),
        "step_kind": "yearly_journal_write", "graph_hash": prepare.graph_hash,
        "binding_version": prepare.binding_version, "prompt_bundle_hash": prepare.prompt_bundle_hash,
        "output_contract_version": "xingshi.proposal.v1",
        "source_manifest_sha256": receipt["projection_sha256"],
        "p0_policy_id": receipt["projection_policy_id"], "p0_receipt_sha256": receipt["receipt_sha256"],
        "source_batch_refs": [batch["batch_ref"] for batch in receipt["batches"]],
        "business_source_bundle": bundle.model_dump(mode="json"),
        "channel_id": route["channel_id"], "model_id": route["model_id"], "route_generation": route["generation"],
    })
    reading, _, _ = formal.build_frozen_reading_view(submit, store)
    kind, journal_id, start, end = formal._expected_journal_binding(prepare.task_kind, prepare.period_key)
    proposal = formal.XingshiFormalProposalEnvelope.model_validate({
        "schema_version": 1, "proposal_mode": "task_bound_direct", "run_id": prepare.run_id,
        "step_id": submit.step_id, "source_manifest_sha256": submit.source_manifest_sha256,
        "events": [], "cognitions": [], "cognition_revisions": [], "relationships": [],
        "temporary_knowledge": [], "organizations": [], "organization_memberships": [],
        "journals": [{"kind": kind, "journal_id": journal_id, "title": "Annual journal",
            "content": "There are no records for the review period. I hope to keep learning.",
            "period_start": start, "period_end": end, "source_refs": []}], "self_reflection": None,
    })
    return {
        "receipt": receipt, "proposal": proposal.model_dump(mode="json"),
        "input_sha256": formal.formal_input_sha256(submit, reading),
        "continuation_sha256": formal.formal_continuation_binding_sha256(submit, reading),
        "prompt": formal.build_formal_prompt(submit, reading),
        "bundle": bundle.model_dump(mode="json"),
    }


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="yichen-yearly-bridge-") as temporary:
        values = json.load(sys.stdin)
        json.dump([roundtrip(value, Path(temporary) / str(index)) for index, value in enumerate(values)],
            sys.stdout, ensure_ascii=True)
