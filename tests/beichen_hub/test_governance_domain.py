from __future__ import annotations

from datetime import datetime, timedelta, timezone
import hashlib

import pytest

from core.beichen_hub.governance import (
    ALL_HARD_PERMISSIONS,
    ASSIGNABLE_HARD_PERMISSIONS,
    BEICHEN_SOFTWARE_PRINCIPAL,
    CORE_ADMIN_GROUP_ID,
    GOVERNANCE_VOTE_WINDOW,
    NORMAL_ADMIN_GROUP_ID,
    STRANGER_GROUP_ID,
    ApplyOutcome,
    ApplyReceipt,
    CoreAdminStatus,
    CredentialState,
    DefaultGroupKind,
    DuplicateVoteError,
    EffectAuthorizationError,
    EffectAuthorizationRequest,
    ExternalCoreAdmin,
    GovernanceDomainError,
    GovernanceService,
    HardPermission,
    InMemoryGovernanceRepository,
    PermissionGroup,
    PrincipalRef,
    ProposalDraft,
    ProposalKind,
    ProposalState,
    ProposalStateError,
    ReauthReceipt,
    VoteDecision,
    VoteRule,
    default_permission_groups,
    new_permission_group_id,
)


UTC = timezone.utc
NOW = datetime(2026, 8, 28, 12, 0, tzinfo=UTC)
HASH = hashlib.sha256(b"candidate").hexdigest()
OWNER_HASH = hashlib.sha256(b"owner receipt").hexdigest()


def person(index: int) -> PrincipalRef:
    return PrincipalRef.person(f"PID_{index:026X}")


def core_admin(
    principal: PrincipalRef,
    *,
    status: CoreAdminStatus = CoreAdminStatus.ACTIVE,
    credential_state: CredentialState = CredentialState.READY,
    credential_revision: int = 1,
) -> ExternalCoreAdmin:
    return ExternalCoreAdmin(
        principal=principal,
        status=status,
        credential_state=credential_state,
        credential_record_id=(
            "gcred" + hashlib.sha256(principal.key.encode("utf-8")).hexdigest()[:32]
        ),
        credential_revision=credential_revision,
    )


def make_service(*, voters: int = 0, beichen_enabled: bool = False):
    repository = InMemoryGovernanceRepository()
    for index in range(1, voters + 1):
        principal = person(index)
        repository.assign_person_group(principal.principal_id, CORE_ADMIN_GROUP_ID)
        repository.upsert_external_core_admin(core_admin(principal))
    repository.set_beichen_core_enabled(beichen_enabled)
    return repository, GovernanceService(repository)


def test_pending_credential_enrollment_is_not_core_or_vote_eligible() -> None:
    enrolled = core_admin(person(90), status=CoreAdminStatus.PENDING)

    assert enrolled.snapshot_eligible is False
    assert enrolled.may_cast_vote is False


def draft(kind: ProposalKind, **overrides) -> ProposalDraft:
    values = {
        "kind": kind,
        "candidate_ref": "m2:candidate:immutable-json",
        "candidate_hash": HASH,
        "candidate_byte_length": 19,
        "base_revision": "owner-r7",
    }
    values.update(overrides)
    return ProposalDraft(**values)


def receipt(
    proposal,
    voter: PrincipalRef,
    *,
    decision: VoteDecision,
    suffix: str = "a",
    credential_revision: int = 1,
) -> ReauthReceipt:
    return ReauthReceipt(
        receipt_id=f"reauth-{proposal.proposal_id}-{voter.principal_id}-{suffix}",
        principal=voter,
        proposal_id=proposal.proposal_id,
        candidate_hash=proposal.candidate_hash,
        decision=decision,
        credential_revision=credential_revision,
        issued_at=NOW,
        expires_at=NOW + timedelta(minutes=5),
        nonce=f"nonce-{suffix}",
        signing_key_id="m4-test-key",
    )


def vote(service, repository, proposal, voter, decision, *, suffix: str):
    if voter == BEICHEN_SOFTWARE_PRINCIPAL:
        return service.cast_vote(
            proposal.proposal_id,
            voter=voter,
            decision=decision,
            now=NOW + timedelta(minutes=1),
        )
    verified = receipt(proposal, voter, decision=decision, suffix=suffix)
    repository.issue_reauth_receipt(verified)
    return service.cast_vote(
        proposal.proposal_id,
        voter=voter,
        decision=decision,
        now=NOW + timedelta(minutes=1),
        reauth_receipt=verified,
    )


def test_default_groups_are_minimal_and_core_is_fixed() -> None:
    groups = {group.group_id: group for group in default_permission_groups()}

    assert len(groups) == 5
    assert groups[CORE_ADMIN_GROUP_ID].hard_permissions == ALL_HARD_PERMISSIONS
    assert HardPermission.MEMORY_PRIVILEGED_MAINTAIN in ALL_HARD_PERMISSIONS
    assert HardPermission.MEMORY_PRIVILEGED_MAINTAIN not in ASSIGNABLE_HARD_PERMISSIONS
    assert ASSIGNABLE_HARD_PERMISSIONS < ALL_HARD_PERMISSIONS
    assert groups[STRANGER_GROUP_ID].hard_permissions == frozenset()
    assert groups[NORMAL_ADMIN_GROUP_ID].hard_permissions == frozenset()
    assert groups[STRANGER_GROUP_ID].soft_prompt_description == "尚未建立稳定社会关系。"
    assert all(not group.group_id.endswith("00000000000000000000000001") for group in groups.values())

    configured_default = PermissionGroup(
        group_id=NORMAL_ADMIN_GROUP_ID,
        name="普通管理员",
        soft_prompt_description="标签可调整，权限只由明确开关产生。",
        hard_permissions=frozenset({HardPermission.WORKSPACE_WRITE}),
        builtin_kind=DefaultGroupKind.NORMAL_ADMIN,
    )
    assert configured_default.hard_permissions == frozenset(
        {HardPermission.WORKSPACE_WRITE}
    )
    custom_system_group = PermissionGroup(
        group_id="PGR_BBBBBBBBBBBBBBBBBBBBBBBBBB",
        name="系统维护组",
        soft_prompt_description="只允许明确分配的系统设置行为。",
        hard_permissions=frozenset({HardPermission.SYSTEM_SETTINGS}),
    )
    assert custom_system_group.hard_permissions == frozenset(
        {HardPermission.SYSTEM_SETTINGS}
    )
    custom = PermissionGroup(
        group_id="PGR_AAAAAAAAAAAAAAAAAAAAAAAAAA",
        name="受限执行组",
        soft_prompt_description="仅用于清晰、有限的执行授权。",
        hard_permissions=frozenset({HardPermission.WORKSPACE_WRITE}),
    )
    assert custom.hard_permissions == frozenset({HardPermission.WORKSPACE_WRITE})
    assert new_permission_group_id().startswith("PGR_")


def test_effect_authorization_separates_group_from_core_eligibility_and_beichen_switch() -> None:
    repository, service = make_service(voters=1)
    core = person(1)
    request = EffectAuthorizationRequest(
        principal=core,
        permission=HardPermission.SYSTEM_SETTINGS,
    )
    assert service.authorize_effect(request).allowed is True
    assert (
        service.authorize_effect(
            EffectAuthorizationRequest(
                principal=core,
                permission=HardPermission.GROUP_MEMBERSHIP_ASSIGN,
                target_group_id=CORE_ADMIN_GROUP_ID,
            )
        ).code
        == "core_group_membership_governance_required"
    )
    assert (
        service.authorize_effect(
            EffectAuthorizationRequest(
                principal=core,
                permission=HardPermission.GROUP_MEMBERSHIP_ASSIGN,
            )
        ).code
        == "group_assignment_target_required"
    )

    repository.upsert_external_core_admin(
        core_admin(core, status=CoreAdminStatus.REMOVED)
    )
    decision = service.authorize_effect(request)
    assert decision.allowed is False
    assert decision.code == "core_group_without_active_core_eligibility"

    beichen = EffectAuthorizationRequest(
        principal=BEICHEN_SOFTWARE_PRINCIPAL,
        permission=HardPermission.SYSTEM_SETTINGS,
    )
    assert service.authorize_effect(beichen).code == "beichen_core_disabled"
    repository.set_beichen_core_enabled(True)
    assert service.authorize_effect(beichen).allowed is True

    repository, service = make_service(voters=1)
    repository.upsert_external_core_admin(
        core_admin(person(1), credential_state=CredentialState.LOCKED)
    )
    assert service.authorize_effect(request).code == "core_credential_not_ready"


def test_prompt_group_falls_back_to_stranger_without_changing_identity() -> None:
    _, service = make_service()

    projection = service.prompt_group_for_person(None)

    assert projection.group_id == STRANGER_GROUP_ID
    assert projection.render_line() == "当前分组：陌生人组；尚未建立稳定社会关系。"


def test_add_and_remove_external_core_rules_are_unanimous_and_exclude_target() -> None:
    repository, service = make_service(voters=2)
    target = person(3)
    addition = service.create_proposal(
        draft(ProposalKind.ADD_EXTERNAL_CORE_ADMIN, target_principal=target),
        now=NOW,
    )
    assert addition.vote_rule == VoteRule.UNANIMOUS
    assert addition.eligible_voters == (person(1), person(2))
    assert vote(service, repository, addition, person(1), VoteDecision.YES, suffix="a").state == ProposalState.PENDING
    assert vote(service, repository, addition, person(2), VoteDecision.YES, suffix="b").state == ProposalState.APPROVED

    repository.assign_person_group(target.principal_id, CORE_ADMIN_GROUP_ID)
    repository.upsert_external_core_admin(
        core_admin(target)
    )
    removal = service.create_proposal(
        draft(ProposalKind.REMOVE_EXTERNAL_CORE_ADMIN, target_principal=target),
        now=NOW + timedelta(hours=1),
    )
    assert target not in removal.eligible_voters
    assert removal.eligible_voters == (person(1), person(2))


def test_proposal_creation_rejects_a_half_synced_external_core_record() -> None:
    repository, service = make_service(voters=1)
    out_of_group = person(2)
    repository.upsert_external_core_admin(core_admin(out_of_group))

    with pytest.raises(GovernanceDomainError, match="outside the fixed core group"):
        service.create_proposal(draft(ProposalKind.PERSONA_UPDATE), now=NOW)


def test_persona_and_work_mode_need_strict_two_thirds() -> None:
    repository, service = make_service(voters=4)
    proposal = service.create_proposal(draft(ProposalKind.PERSONA_UPDATE), now=NOW)

    assert proposal.vote_rule == VoteRule.STRICT_TWO_THIRDS
    assert proposal.required_approvals == 3
    vote(service, repository, proposal, person(1), VoteDecision.YES, suffix="a")
    vote(service, repository, proposal, person(2), VoteDecision.YES, suffix="b")
    assert vote(service, repository, proposal, person(3), VoteDecision.YES, suffix="c").state == ProposalState.APPROVED

    work = service.create_proposal(
        draft(ProposalKind.WORK_MODE_UPDATE, candidate_ref="m2:work-mode:immutable-json"),
        now=NOW + timedelta(hours=1),
    )
    assert work.required_approvals == 3


def test_canvas_proposals_cannot_be_created_anymore() -> None:
    _repository, service = make_service(voters=3)
    with pytest.raises(GovernanceDomainError, match="legacy records"):
        service.create_proposal(draft(ProposalKind.CANVAS_REPLACE), now=NOW)


def test_beichen_switch_proposals_cannot_be_created_anymore() -> None:
    repository, service = make_service(voters=2, beichen_enabled=True)
    locked = person(2)
    repository.upsert_external_core_admin(
        core_admin(locked, credential_state=CredentialState.LOCKED)
    )
    with pytest.raises(GovernanceDomainError, match="legacy records"):
        service.create_proposal(
            draft(
                ProposalKind.BEICHEN_CORE_SWITCH,
                target_principal=BEICHEN_SOFTWARE_PRINCIPAL,
                desired_beichen_core_enabled=False,
            ),
            now=NOW,
        )


def test_receipts_are_single_use_and_security_revision_invalidates_pending_proposal() -> None:
    repository, service = make_service(voters=2)
    proposal = service.create_proposal(draft(ProposalKind.PERSONA_UPDATE), now=NOW)
    verified = receipt(proposal, person(1), decision=VoteDecision.YES, suffix="single")
    repository.issue_reauth_receipt(verified)
    service.cast_vote(
        proposal.proposal_id,
        voter=person(1),
        decision=VoteDecision.YES,
        now=NOW + timedelta(minutes=1),
        reauth_receipt=verified,
    )
    with pytest.raises(DuplicateVoteError):
        service.cast_vote(
            proposal.proposal_id,
            voter=person(1),
            decision=VoteDecision.YES,
            now=NOW + timedelta(minutes=2),
            reauth_receipt=verified,
        )

    repository.set_beichen_core_enabled(True)
    changed = service.reconcile_due(now=NOW + timedelta(minutes=3))
    assert changed[0].state == ProposalState.INVALIDATED


def test_receipt_binds_the_selected_decision_and_credential_revision() -> None:
    repository, service = make_service(voters=1)
    proposal = service.create_proposal(draft(ProposalKind.PERSONA_UPDATE), now=NOW)
    yes_receipt = receipt(proposal, person(1), decision=VoteDecision.YES, suffix="yes")
    repository.issue_reauth_receipt(yes_receipt)

    with pytest.raises(EffectAuthorizationError, match="decision does not match"):
        service.cast_vote(
            proposal.proposal_id,
            voter=person(1),
            decision=VoteDecision.NO,
            now=NOW + timedelta(minutes=1),
            reauth_receipt=yes_receipt,
        )
    assert (
        service.cast_vote(
            proposal.proposal_id,
            voter=person(1),
            decision=VoteDecision.YES,
            now=NOW + timedelta(minutes=1),
            reauth_receipt=yes_receipt,
        ).state
        == ProposalState.APPROVED
    )

    repository, service = make_service(voters=1)
    repository.upsert_external_core_admin(
        core_admin(person(1), credential_revision=2)
    )
    proposal = service.create_proposal(draft(ProposalKind.WORK_MODE_UPDATE), now=NOW)
    stale_receipt = receipt(
        proposal,
        person(1),
        decision=VoteDecision.YES,
        credential_revision=1,
        suffix="stale",
    )
    repository.issue_reauth_receipt(stale_receipt)
    with pytest.raises(EffectAuthorizationError, match="credential revision is stale"):
        service.cast_vote(
            proposal.proposal_id,
            voter=person(1),
            decision=VoteDecision.YES,
            now=NOW + timedelta(minutes=1),
            reauth_receipt=stale_receipt,
        )


def test_vote_window_and_deterministic_apply_receipt_are_closed_and_idempotent() -> None:
    repository, service = make_service(voters=1)
    proposal = service.create_proposal(draft(ProposalKind.PERSONA_UPDATE), now=NOW)
    assert proposal.deadline_at == NOW + GOVERNANCE_VOTE_WINDOW
    approved = vote(service, repository, proposal, person(1), VoteDecision.YES, suffix="approve")
    command = service.prepare_apply(approved.proposal_id, now=NOW + timedelta(minutes=2))
    assert command.candidate_hash == HASH
    receipt_value = ApplyReceipt.deterministic(
        proposal=approved,
        outcome=ApplyOutcome.APPLIED,
        owner_receipt_hash=OWNER_HASH,
        recorded_at=NOW + timedelta(minutes=3),
    )
    applied = service.record_apply_receipt(receipt_value, now=NOW + timedelta(minutes=3))
    assert applied.state == ProposalState.APPLIED
    retry = ApplyReceipt.deterministic(
        proposal=approved,
        outcome=ApplyOutcome.APPLIED,
        owner_receipt_hash=OWNER_HASH,
        recorded_at=NOW + timedelta(minutes=4),
    )
    assert retry.receipt_id == receipt_value.receipt_id
    assert service.record_apply_receipt(retry, now=NOW + timedelta(minutes=4)).state == ProposalState.APPLIED

    expired = service.create_proposal(
        draft(ProposalKind.WORK_MODE_UPDATE),
        now=NOW + timedelta(days=1),
    )
    with pytest.raises(ProposalStateError, match="not open"):
        service.cast_vote(
            expired.proposal_id,
            voter=person(1),
            decision=VoteDecision.YES,
            now=expired.deadline_at,
            reauth_receipt=receipt(
                expired,
                person(1),
                decision=VoteDecision.YES,
                suffix="late",
            ),
        )
    assert service.proposal(expired.proposal_id).state == ProposalState.EXPIRED


def test_apply_stale_revision_commits_invalidation_before_reporting_error() -> None:
    repository, service = make_service(voters=1)
    proposal = service.create_proposal(draft(ProposalKind.PERSONA_UPDATE), now=NOW)
    approved = vote(service, repository, proposal, person(1), VoteDecision.YES, suffix="ready")
    service.prepare_apply(approved.proposal_id, now=NOW + timedelta(minutes=2))
    repository.set_beichen_core_enabled(True)
    stale = ApplyReceipt.deterministic(
        proposal=approved,
        outcome=ApplyOutcome.APPLIED,
        owner_receipt_hash=OWNER_HASH,
        recorded_at=NOW + timedelta(minutes=3),
    )

    with pytest.raises(ProposalStateError, match="governance changed"):
        service.record_apply_receipt(stale, now=NOW + timedelta(minutes=3))
    assert service.proposal(approved.proposal_id).state == ProposalState.INVALIDATED
