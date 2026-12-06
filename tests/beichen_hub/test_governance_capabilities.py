from __future__ import annotations

from typing import Any
from pathlib import Path
from types import SimpleNamespace

from core.beichen_hub import JsonPersonaStateStore
from core.beichen_hub.governance.capabilities import GovernanceCapabilityProvider
from core.beichen_hub.governance.content_apply import ContentApplyOwner


class _Bridge:
    def __init__(self) -> None:
        self.calls: list[tuple[str, str, dict[str, object]]] = []

    def request(
        self,
        run_id: str,
        operation: str,
        payload: dict[str, object],
    ) -> dict[str, object]:
        self.calls.append((run_id, operation, dict(payload)))
        return {"ok": True}


class _ApplyingBridge:
    def __init__(self) -> None:
        self.calls: list[tuple[str, str, dict[str, object]]] = []

    def request(
        self,
        run_id: str,
        operation: str,
        payload: dict[str, object],
    ) -> dict[str, object]:
        self.calls.append((run_id, operation, dict(payload)))
        if operation == "beichen.governance.proposal.vote_beichen":
            return {
                "proposal": {"proposal_id": "proposal-1", "state": "applying"},
                "apply_command": {
                    "proposal_id": "proposal-1",
                    "kind": "persona_update",
                    "candidate_ref": "persona.json",
                    "candidate_sha256": "a" * 64,
                    "candidate_byte_length": 128,
                    "base_revision": "b" * 64,
                    "governance_revision": 7,
                },
            }
        if operation == "beichen.governance.content_apply_receipt":
            return {
                "proposal": {"proposal_id": "proposal-1", "state": "applied"}
            }
        raise AssertionError(operation)


def test_governance_provider_exposes_only_three_fixed_tools() -> None:
    registrations = GovernanceCapabilityProvider(_Bridge()).load()
    assert [item.definition.capability_id for item in registrations] == [
        "beichen.governance.proposal.design",
        "beichen.governance.proposal.view",
        "beichen.governance.proposal.vote_beichen",
    ]
    design = registrations[0].definition.input_schema
    assert design["properties"]["kind"]["enum"] == [
        "add_external_core_admin",
        "remove_external_core_admin",
        "persona_update",
        "work_mode_update",
    ]
    for internal in (
        "candidate_ref",
        "candidate_sha256",
        "candidate_byte_length",
        "base_revision",
        "target_identity_person_id",
    ):
        assert internal not in design["properties"]
    assert "apply" not in {item.definition.llm_name for item in registrations}


def test_governance_tool_schemas_reject_additional_fields() -> None:
    registrations = GovernanceCapabilityProvider(_Bridge()).load()
    for registration in registrations:
        schema: dict[str, Any] = registration.definition.input_schema
        assert schema["type"] == "object"
        assert schema["additionalProperties"] is False


def test_fixed_design_tool_hides_integrity_fields_and_freezes_content() -> None:
    bridge = _Bridge()
    owner = SimpleNamespace(
        freeze_candidate=lambda **values: {
            "candidate_ref": "governance/candidates/frozen.json",
            "candidate_sha256": "a" * 64,
            "candidate_byte_length": 42,
            "base_revision": "persona-revision-1",
        }
    )
    registration = GovernanceCapabilityProvider(
        bridge,
        content_apply_owner_provider=lambda: owner,  # type: ignore[arg-type]
    ).load()[0]

    result = registration.handler.execute(  # type: ignore[arg-type]
        {
            "kind": "persona_update",
            "reason": "明确新的称呼。",
            "personality": "你的名字叫小明",
        },
        SimpleNamespace(run_id="run-design-1"),
    )

    assert result == {"status": "completed"}
    assert bridge.calls == [
        (
            "run-design-1",
            "beichen.governance.proposal.design",
            {
                "kind": "persona_update",
                "reason": "明确新的称呼。",
                "candidate_ref": "governance/candidates/frozen.json",
                "candidate_sha256": "a" * 64,
                "candidate_byte_length": 42,
                "base_revision": "persona-revision-1",
            },
        )
    ]


def test_persona_design_freezes_then_creates_and_reads_pending_proposal(
    tmp_path: Path,
) -> None:
    class Barrier:
        def begin_personality_model_switch(self) -> None: pass
        def finish_personality_model_switch(self) -> None: pass

    class ProposalBridge:
        def __init__(self) -> None:
            self.proposal: dict[str, object] | None = None

        def request(
            self, run_id: str, operation: str, payload: dict[str, object]
        ) -> dict[str, object]:
            if operation == "beichen.governance.proposal.design":
                self.proposal = {
                    "proposal_id": "proposal-persona-1",
                    "kind": payload["kind"],
                    "state": "pending",
                    "vote_rule": "strict_two_thirds",
                    "required_approvals": 2,
                    "voters": [
                        {"principal_id": "hidden-voter-a"},
                        {"principal_id": "hidden-voter-b"},
                    ],
                    "votes": [{"principal_id": "hidden-voter-a", "decision": "yes"}],
                    "governance_revision": 7,
                    **payload,
                }
                return {"proposal": self.proposal}
            if operation == "beichen.governance.proposal.view":
                return {"proposal": self.proposal}
            raise AssertionError((run_id, operation))

    store = JsonPersonaStateStore(tmp_path / "persona.json")
    owner = ContentApplyOwner(
        candidate_root=tmp_path / "candidate-root",
        persona_store=store,
        switch_barrier=Barrier(),  # type: ignore[arg-type]
    )
    bridge = ProposalBridge()
    registrations = GovernanceCapabilityProvider(
        bridge,  # type: ignore[arg-type]
        content_apply_owner_provider=lambda: owner,
    ).load()

    created = registrations[0].handler.execute(  # type: ignore[arg-type]
        {
            "kind": "persona_update",
            "reason": "明确正式称呼。",
            "personality": "你的名字叫小明",
        },
        SimpleNamespace(run_id="run-persona-create"),
    )
    viewed = registrations[1].handler.execute(  # type: ignore[arg-type]
        {"proposal_id": "proposal-persona-1"},
        SimpleNamespace(run_id="run-persona-view"),
    )

    assert created["proposal"]["state"] == "pending"
    assert viewed["proposal"]["vote_rule"] == "strict_two_thirds"
    assert viewed["proposal"]["vote_counts"] == {"yes": 1, "no": 0, "remaining": 1}
    assert "candidate_sha256" not in created["proposal"]
    assert "candidate_ref" not in viewed["proposal"]
    assert "governance_revision" not in viewed["proposal"]
    assert "voters" not in viewed["proposal"]
    assert "votes" not in viewed["proposal"]
    proposal = bridge.proposal
    assert proposal is not None
    candidate = owner.read_frozen_candidate(
        candidate_ref=str(proposal["candidate_ref"]),
        candidate_sha256=str(proposal["candidate_sha256"]),
        candidate_byte_length=int(proposal["candidate_byte_length"]),
    )
    assert candidate["personality"] == "你的名字叫小明"


def test_admin_design_tool_accepts_only_person_id_and_reason() -> None:
    bridge = _Bridge()
    registration = GovernanceCapabilityProvider(bridge).load()[0]

    registration.handler.execute(  # type: ignore[arg-type]
        {
            "kind": "remove_external_core_admin",
            "reason": "管理员主动退出。",
            "target_person_id": "PID_TARGET",
        },
        SimpleNamespace(run_id="run-design-2"),
    )

    payload = bridge.calls[-1][2]
    assert payload["target_person_id"] == "PID_TARGET"
    assert payload["base_revision"] == "governance:current"
    assert "target_identity_person_id" not in payload


def test_work_mode_design_accepts_only_mode_id_and_replacement_prompt() -> None:
    bridge = _Bridge()
    calls: list[dict[str, object]] = []

    def freeze(**values: object) -> dict[str, object]:
        calls.append(values)
        return {
            "candidate_ref": "governance/candidates/work-mode-2-frozen.json",
            "candidate_sha256": "b" * 64,
            "candidate_byte_length": 64,
            "base_revision": "persona-revision-2",
        }

    registration = GovernanceCapabilityProvider(
        bridge,
        content_apply_owner_provider=lambda: SimpleNamespace(freeze_candidate=freeze),
    ).load()[0]

    registration.handler.execute(  # type: ignore[arg-type]
        {
            "kind": "work_mode_update",
            "reason": "调整专注工作状态。",
            "work_mode_id": 2,
            "work_mode_prompt": "集中处理当前任务。",
        },
        SimpleNamespace(run_id="run-design-work-mode"),
    )

    assert calls == [
        {
            "kind": "work_mode_update",
            "personality": None,
            "work_mode_id": 2,
            "work_mode_prompt": "集中处理当前任务。",
        }
    ]
    assert "work_modes" not in bridge.calls[-1][2]


def test_beichen_vote_uses_same_parent_for_owner_apply_receipt_callbacks() -> None:
    bridge = _ApplyingBridge()
    owner = SimpleNamespace(
        execute=lambda command: SimpleNamespace(
            applied=True,
            owner_receipt_sha256="c" * 64,
        )
    )
    registration = GovernanceCapabilityProvider(
        bridge,
        content_apply_owner_provider=lambda: owner,  # type: ignore[arg-type]
    ).load()[2]

    result = registration.handler.execute(  # type: ignore[arg-type]
        {"proposal_id": "proposal-1", "decision": "yes"},
        SimpleNamespace(run_id="run-parent-1"),
    )

    assert result == {
        "proposal": {"proposal_id": "proposal-1", "state": "applied"}
    }
    assert bridge.calls == [
        (
            "run-parent-1",
            "beichen.governance.proposal.vote_beichen",
            {"proposal_id": "proposal-1", "decision": "yes"},
        ),
        (
            "run-parent-1",
            "beichen.governance.content_apply_receipt",
            {
                "proposal_id": "proposal-1",
                "candidate_sha256": "a" * 64,
                "governance_revision": 7,
                "applied": True,
                "owner_receipt_sha256": "c" * 64,
                "failure_code": None,
            },
        ),
    ]
