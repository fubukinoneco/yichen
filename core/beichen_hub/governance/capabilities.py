from __future__ import annotations

import hashlib
import json
from collections.abc import Callable
from typing import Any, Protocol

from ..capabilities.provider import CapabilityRegistration, ToolExecutionContext
from ..contracts import CapabilityDefinition, CapabilitySideEffect, ControlMode


PROPOSAL_DESIGN_OPERATION = "beichen.governance.proposal.design"
PROPOSAL_VIEW_OPERATION = "beichen.governance.proposal.view"
PROPOSAL_VOTE_OPERATION = "beichen.governance.proposal.vote_beichen"
CONTENT_APPLY_RECEIPT_OPERATION = "beichen.governance.content_apply_receipt"


class GovernanceHostBridge(Protocol):
    def request(
        self,
        run_id: str,
        operation: str,
        payload: dict[str, object],
    ) -> dict[str, object]: ...


class _ContentApplyReceipt(Protocol):
    applied: bool
    owner_receipt_sha256: str
    failure_code: str | None


class ContentApplyOwnerPort(Protocol):
    def execute(self, command: object) -> _ContentApplyReceipt: ...

    def freeze_candidate(
        self,
        *,
        kind: str,
        personality: str | None = None,
        work_mode_id: int | None = None,
        work_mode_prompt: str | None = None,
    ) -> dict[str, object]: ...


def _proposal_model_projection(value: object) -> dict[str, object] | None:
    if not isinstance(value, dict):
        return None
    proposal_id = value.get("proposal_id")
    state = value.get("state")
    if not isinstance(proposal_id, str) or not isinstance(state, str):
        return None
    projected: dict[str, object] = {
        "proposal_id": proposal_id,
        "state": state,
    }
    for key in (
        "kind",
        "reason",
        "target_person_id",
        "target_identity_person_id",
        "desired_beichen_core_enabled",
        "removal_destination_group_id",
        "vote_rule",
        "required_approvals",
        "created_at_unix_ms",
        "deadline_at_unix_ms",
    ):
        if key in value and value[key] is not None:
            projected[key] = value[key]
    voters = value.get("voters")
    votes = value.get("votes")
    if isinstance(voters, list):
        projected["eligible_voter_count"] = len(voters)
    if isinstance(votes, list):
        yes = sum(
            isinstance(vote, dict) and vote.get("decision") == "yes" for vote in votes
        )
        no = sum(
            isinstance(vote, dict) and vote.get("decision") == "no" for vote in votes
        )
        projected["vote_counts"] = {
            "yes": yes,
            "no": no,
            "remaining": max(
                0,
                int(projected.get("eligible_voter_count", len(votes))) - yes - no,
            ),
        }
    return projected


def _governance_model_projection(value: object) -> dict[str, object]:
    if not isinstance(value, dict):
        raise RuntimeError("beichen.governance.response_invalid")
    raw_proposal = value.get("proposal")
    if raw_proposal is None and "proposal_id" in value:
        raw_proposal = value
    proposal = _proposal_model_projection(raw_proposal)
    if proposal is not None:
        return {"proposal": proposal}
    raw_proposals = value.get("proposals")
    if isinstance(raw_proposals, list):
        return {
            "proposals": [
                projected
                for item in raw_proposals
                if (projected := _proposal_model_projection(item)) is not None
            ]
        }
    if value.get("ok") is True:
        return {"status": "completed"}
    raise RuntimeError("beichen.governance.response_invalid")


class _Handler:
    def __init__(
        self,
        bridge: GovernanceHostBridge,
        operation: str,
        prepare: Callable[[dict[str, Any]], dict[str, object]] | None = None,
    ) -> None:
        self._bridge = bridge
        self._operation = operation
        self._prepare = prepare

    def execute(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> dict[str, object]:
        payload = self._prepare(arguments) if self._prepare is not None else arguments
        response = self._bridge.request(str(context.run_id), self._operation, payload)
        return _governance_model_projection(response)


class _VoteHandler:
    def __init__(
        self,
        bridge: GovernanceHostBridge,
        owner_provider: Callable[[], ContentApplyOwnerPort],
    ) -> None:
        self._bridge = bridge
        self._owner_provider = owner_provider

    def execute(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> dict[str, object]:
        run_id = str(context.run_id)
        outcome = self._bridge.request(run_id, PROPOSAL_VOTE_OPERATION, arguments)
        if set(outcome) != {"proposal", "apply_command"}:
            raise RuntimeError("beichen.governance.vote_response_invalid")
        apply_payload = outcome.get("apply_command")
        if apply_payload is None:
            return _governance_model_projection(outcome)
        from .content_apply import parse_governance_apply_command

        command = parse_governance_apply_command(apply_payload)
        # Applying remains durable in the host. Any uncertain owner exception
        # propagates without being rewritten as a deterministic failed receipt.
        receipt = self._owner_provider().execute(command)
        final = self._bridge.request(
            run_id,
            CONTENT_APPLY_RECEIPT_OPERATION,
            {
                "proposal_id": command.proposal_id,
                "candidate_sha256": command.candidate_sha256,
                "governance_revision": command.governance_revision,
                "applied": receipt.applied,
                "owner_receipt_sha256": receipt.owner_receipt_sha256,
                "failure_code": getattr(receipt, "failure_code", None),
            },
        )
        if set(final) != {"proposal"}:
            raise RuntimeError("beichen.governance.apply_receipt_response_invalid")
        return _governance_model_projection(final)


class _ProposalDesignHandler:
    _CONTENT_KINDS = {"persona_update", "work_mode_update"}
    _ADMIN_KINDS = {"add_external_core_admin", "remove_external_core_admin"}

    def __init__(
        self,
        bridge: GovernanceHostBridge,
        owner_provider: Callable[[], ContentApplyOwnerPort] | None,
    ) -> None:
        self._bridge = bridge
        self._owner_provider = owner_provider

    def execute(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> dict[str, object]:
        kind = str(arguments["kind"])
        reason = str(arguments["reason"]).strip()
        if not reason:
            raise RuntimeError("beichen.governance.proposal_reason_invalid")
        target_person_id = arguments.get("target_person_id")
        payload: dict[str, object] = {"kind": kind, "reason": reason}
        if kind in self._CONTENT_KINDS:
            allowed = (
                {"kind", "reason", "personality"}
                if kind == "persona_update"
                else {"kind", "reason", "work_mode_id", "work_mode_prompt"}
            )
            if set(arguments) != allowed:
                raise RuntimeError("beichen.governance.candidate_input_invalid")
            if self._owner_provider is None:
                raise RuntimeError("beichen.governance.candidate_owner_unavailable")
            owner = self._owner_provider()
            frozen = owner.freeze_candidate(
                kind=kind,
                personality=arguments.get("personality"),
                work_mode_id=arguments.get("work_mode_id"),
                work_mode_prompt=arguments.get("work_mode_prompt"),
            )
            payload.update(frozen)
        elif kind in self._ADMIN_KINDS:
            if set(arguments) != {"kind", "reason", "target_person_id"} or not isinstance(
                target_person_id, str
            ):
                raise RuntimeError("beichen.governance.proposal_target_invalid")
            metadata = json.dumps(
                {"kind": kind, "reason": reason, "target_person_id": target_person_id},
                ensure_ascii=False,
                sort_keys=True,
                separators=(",", ":"),
            ).encode("utf-8")
            digest = hashlib.sha256(metadata).hexdigest()
            payload.update(
                {
                    "target_person_id": target_person_id,
                    "candidate_ref": f"governance/metadata/{digest}.json",
                    "candidate_sha256": digest,
                    "candidate_byte_length": len(metadata),
                    "base_revision": "governance:current",
                }
            )
        else:  # The schema already closes this branch.
            raise RuntimeError("beichen.governance.proposal_kind_invalid")
        return _governance_model_projection(
            self._bridge.request(
                str(context.run_id),
                PROPOSAL_DESIGN_OPERATION,
                payload,
            )
        )


class GovernanceCapabilityProvider:
    """Fixed governance tools plus the hard-authorized self-identity operation."""

    provider_id = "beichen.governance"

    def __init__(
        self,
        bridge: GovernanceHostBridge,
        *,
        content_apply_owner_provider: Callable[[], ContentApplyOwnerPort] | None = None,
    ) -> None:
        self._bridge = bridge
        self._content_apply_owner_provider = content_apply_owner_provider

    def load(self) -> tuple[CapabilityRegistration, ...]:
        return (
            self._registration(
                capability_id="beichen.governance.proposal.design",
                llm_name="beichen_design_vote",
                description=(
                    "发起规定类型的治理提案。增删核心管理员只接受既有人物 ID 与理由，须全票通过；修改人格或工作状态提交完整新内容及理由，须严格超过三分之二赞成。"
                ),
                properties={
                    "kind": {
                        "type": "string",
                        "enum": [
                            "add_external_core_admin",
                            "remove_external_core_admin",
                            "persona_update",
                            "work_mode_update",
                        ],
                    },
                    "reason": {"type": "string", "minLength": 1, "maxLength": 2048},
                    "target_person_id": {"type": "string", "pattern": "^PID_"},
                    "personality": {"type": "string", "maxLength": 32768},
                    "work_mode_id": {"type": "integer", "minimum": 1},
                    "work_mode_prompt": {"type": "string", "maxLength": 32768},
                },
                required=("kind", "reason"),
                operation=PROPOSAL_DESIGN_OPERATION,
                side_effect=CapabilitySideEffect.WRITE,
                handler=_ProposalDesignHandler(
                    self._bridge,
                    self._content_apply_owner_provider,
                ),
            ),
            self._registration(
                capability_id="beichen.governance.proposal.view",
                llm_name="beichen_view_votes",
                description="查看一项精确治理提案或有界的近期投票列表。",
                properties={
                    "proposal_id": {"type": "string", "minLength": 1, "maxLength": 128},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 200},
                },
                required=(),
                operation=PROPOSAL_VIEW_OPERATION,
                side_effect=CapabilitySideEffect.READ,
            ),
            self._registration(
                capability_id="beichen.governance.proposal.vote_beichen",
                llm_name="beichen_cast_vote",
                description=(
                    "以我的身份投出非匿名 yes/no 票；只有北辰核心权限已开启且我在冻结投票人快照中，宿主才接受投票。"
                ),
                properties={
                    "proposal_id": {"type": "string", "minLength": 1, "maxLength": 128},
                    "decision": {"type": "string", "enum": ["yes", "no"]},
                },
                required=("proposal_id", "decision"),
                operation=PROPOSAL_VOTE_OPERATION,
                side_effect=CapabilitySideEffect.ADMINISTRATIVE,
                handler=(
                    _VoteHandler(
                        self._bridge,
                        self._content_apply_owner_provider,
                    )
                    if self._content_apply_owner_provider is not None
                    else _Handler(self._bridge, PROPOSAL_VOTE_OPERATION)
                ),
            ),
        )

    def _registration(
        self,
        *,
        capability_id: str,
        llm_name: str,
        description: str,
        properties: dict[str, Any],
        required: tuple[str, ...],
        operation: str,
        side_effect: CapabilitySideEffect,
        handler: _Handler | _VoteHandler | _ProposalDesignHandler | None = None,
        canonical_action_ref: str | None = None,
    ) -> CapabilityRegistration:
        return CapabilityRegistration(
            definition=CapabilityDefinition(
                capability_id=capability_id,
                llm_name=llm_name,
                description=description,
                package_id="beichen.behavior.governance",
                behavior_path=("治理", "投票"),
                input_schema={
                    "type": "object",
                    "properties": properties,
                    "required": list(required),
                    "additionalProperties": False,
                },
                output_schema={"type": "object"},
                strict=False,
                foundational=False,
                side_effect=side_effect,
                canonical_action_ref=canonical_action_ref,
                allowed_control_modes=(ControlMode.WORKSPACE, ControlMode.PROJECT),
            ),
            handler=handler or _Handler(self._bridge, operation),
        )


__all__ = ["GovernanceCapabilityProvider"]
