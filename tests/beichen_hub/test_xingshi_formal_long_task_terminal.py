from __future__ import annotations

from types import SimpleNamespace

import pytest

from core.beichen_hub.sidecar_application import (
    _formal_long_task_finished_proposal,
    _formal_long_task_terminal_error,
)
from core.beichen_hub.xingshi_graph.formal_analysis import proposal_payload


SOURCE_SHA256 = "a" * 64


def _job_ref() -> SimpleNamespace:
    return SimpleNamespace(run_id="formal-run-1", step_id="formal-step-1")


def _source_metadata() -> dict[str, object]:
    return {"formal_source_manifest_sha256": SOURCE_SHA256}


def _proposal() -> dict[str, object]:
    return {
        "schema_version": 1,
        "proposal_mode": "task_bound_direct",
        "run_id": "formal-run-1",
        "step_id": "formal-step-1",
        "source_manifest_sha256": SOURCE_SHA256,
        "events": [],
        "cognitions": [],
        "cognition_revisions": [],
        "relationships": [],
        "temporary_knowledge": [],
        "organizations": [],
        "organization_memberships": [],
        "journals": [],
        "self_reflection": None,
    }


def test_finished_long_task_reads_only_the_persisted_proposal() -> None:
    proposal = _proposal()
    output = _formal_long_task_finished_proposal(
        {"proposal": proposal},
        job_ref=_job_ref(),
        source_metadata=_source_metadata(),
    )
    assert output.model_dump(mode="json") == proposal


def test_finished_long_task_wire_omits_optional_null_business_fields() -> None:
    proposal = _proposal()
    proposal["events"] = [
        {
            "existing_event_id": None,
            "summary": "A source-backed event",
            "notes": None,
            "score": None,
            "source_refs": ["source-1"],
            "expected_revision": None,
        }
    ]
    output = _formal_long_task_finished_proposal(
        {"proposal": proposal},
        job_ref=_job_ref(),
        source_metadata=_source_metadata(),
    )

    payload, _ = proposal_payload(output)

    assert payload["events"] == [
        {
            "summary": "A source-backed event",
            "source_refs": ["source-1"],
        }
    ]
    assert "self_reflection" in payload
    assert payload["self_reflection"] is None


@pytest.mark.parametrize(
    ("finish", "error_code"),
    [
        (None, "xingshi.formal.long_task_finish_missing"),
        ({}, "xingshi.formal.long_task_proposal_missing"),
        ({"proposal": None}, "xingshi.formal.long_task_proposal_missing"),
        ({"proposal": []}, "xingshi.formal.long_task_proposal_invalid"),
        ({"proposal": {}}, "xingshi.formal.long_task_proposal_invalid"),
    ],
)
def test_finished_long_task_contract_errors_are_terminal(
    finish: object,
    error_code: str,
) -> None:
    with pytest.raises(ValueError, match=error_code) as caught:
        _formal_long_task_finished_proposal(
            finish,
            job_ref=_job_ref(),
            source_metadata=_source_metadata(),
        )
    assert _formal_long_task_terminal_error(caught.value) == {
        "code": error_code,
        "validation_error_code": error_code,
        "retryable": False,
    }


@pytest.mark.parametrize("field", ["run_id", "step_id", "source_manifest_sha256"])
def test_finished_long_task_binding_mismatch_is_terminal(field: str) -> None:
    proposal = _proposal()
    proposal[field] = "b" * 64 if field.endswith("sha256") else "other-binding"
    with pytest.raises(
        ValueError,
        match="xingshi.formal.proposal_binding_mismatch",
    ) as caught:
        _formal_long_task_finished_proposal(
            {"proposal": proposal},
            job_ref=_job_ref(),
            source_metadata=_source_metadata(),
        )
    error = _formal_long_task_terminal_error(caught.value)
    assert error["retryable"] is False
    assert "correction_attempt" not in error
    assert "validation_feedback_artifact" not in error
