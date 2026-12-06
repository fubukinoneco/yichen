from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime

from .contracts import (
    ApplyCommand,
    ApplyOutcome,
    ApplyReceipt,
    BEICHEN_SOFTWARE_PRINCIPAL,
    CORE_ADMIN_GROUP_ID,
    CREATABLE_PROPOSAL_KINDS,
    CredentialState,
    GovernanceProposal,
    GOVERNANCE_VOTE_WINDOW,
    HardPermission,
    PermissionGroup,
    PrincipalKind,
    PrincipalRef,
    ProposalDraft,
    ProposalKind,
    ProposalState,
    ReauthReceipt,
    STRANGER_GROUP_ID,
    TERMINAL_PROPOSAL_STATES,
    VoteDecision,
    VoteRecord,
    VoteRule,
    new_proposal_id,
    proposal_rule,
)
from .repository import (
    DuplicateVoteError,
    GovernanceRepository,
    GovernanceTransaction,
    ReauthReceiptRejected,
)


class GovernanceDomainError(RuntimeError):
    pass


class ProposalStateError(GovernanceDomainError):
    pass


class EffectAuthorizationError(GovernanceDomainError):
    pass


@dataclass(frozen=True, slots=True)
class EffectAuthorizationRequest:
    principal: PrincipalRef
    permission: HardPermission
    target_group_id: str | None = None


@dataclass(frozen=True, slots=True)
class EffectAuthorizationDecision:
    allowed: bool
    code: str
    governance_revision: int
    principal: PrincipalRef
    group_id: str | None
    reason: str


@dataclass(frozen=True, slots=True)
class GroupPromptProjection:
    group_id: str
    group_name: str
    soft_prompt_description: str
    governance_revision: int

    def render_line(self) -> str:
        return f"当前分组：{self.group_name}；{self.soft_prompt_description}"


class GovernanceService:
    """Minimal M4 governance domain.

    It owns permission-group definitions, core eligibility, proposal/vote state,
    and effect authorization. It deliberately owns neither people nor channel
    account bindings; production repository adapters read those from M2.
    """

    def __init__(self, repository: GovernanceRepository) -> None:
        self._repository = repository

    def authorize_effect(
        self,
        request: EffectAuthorizationRequest,
    ) -> EffectAuthorizationDecision:
        """Re-read current truth at a hard-effect boundary.

        This never authorizes a ``ProposalKind`` change itself. Persona, work
        mode, canvas, core membership, and the Beichen switch are only applied
        from an approved exact proposal and its owner receipt.
        """

        with self._repository.transaction() as transaction:
            revision = transaction.governance_revision()
            principal = request.principal
            if request.permission == HardPermission.GROUP_MEMBERSHIP_ASSIGN:
                if request.target_group_id is None:
                    return _deny(
                        principal,
                        revision,
                        None,
                        "group_assignment_target_required",
                        "Membership authorization requires the exact target group.",
                    )
                if request.target_group_id == CORE_ADMIN_GROUP_ID:
                    return _deny(
                        principal,
                        revision,
                        CORE_ADMIN_GROUP_ID,
                        "core_group_membership_governance_required",
                        "Core membership changes only through an approved governance proposal.",
                    )
            if principal == BEICHEN_SOFTWARE_PRINCIPAL:
                if not transaction.beichen_core_enabled():
                    return _deny(
                        principal,
                        revision,
                        None,
                        "beichen_core_disabled",
                        "Beichen core-administrator capability is disabled.",
                    )
                group = transaction.get_group(CORE_ADMIN_GROUP_ID)
                return _group_decision(principal, request.permission, revision, group)
            if principal.kind != PrincipalKind.PERSON:
                return _deny(
                    principal,
                    revision,
                    None,
                    "principal_not_authorizable",
                    "Only M2 person references and the built-in Beichen principal are valid.",
                )
            group_id = transaction.person_group_id(principal.principal_id)
            group = transaction.get_group(group_id) if group_id is not None else None
            core = transaction.get_external_core_admin(principal)
            if group is not None and group.is_core_group:
                if core is None or not core.snapshot_eligible:
                    return _deny(
                        principal,
                        revision,
                        group.group_id,
                        "core_group_without_active_core_eligibility",
                        "Core-group membership alone never grants core authority.",
                    )
                if core.credential_state != CredentialState.READY:
                    return _deny(
                        principal,
                        revision,
                        group.group_id,
                        "core_credential_not_ready",
                        "A locked or revoked core credential cannot produce hard effects.",
                    )
                return _group_decision(principal, request.permission, revision, group)
            if core is not None and core.snapshot_eligible:
                return _deny(
                    principal,
                    revision,
                    group_id,
                    "active_core_group_membership_inconsistent",
                    "An active external core administrator must retain the fixed core group.",
                )
            return _group_decision(principal, request.permission, revision, group)

    def prompt_group_for_person(
        self,
        person_id: str | None,
    ) -> GroupPromptProjection:
        """Returns only the soft line for an already-resolved M2 person.

        A caller with no exact person match receives the built-in stranger group;
        this never overwrites the original channel actor or grants hard rights.
        """

        with self._repository.transaction() as transaction:
            group_id = (
                transaction.person_group_id(person_id) if person_id is not None else None
            )
            group = transaction.get_group(group_id) if group_id is not None else None
            if group is None:
                group = transaction.get_group(STRANGER_GROUP_ID)
            if group is None:  # Production schema must always seed this builtin.
                raise GovernanceDomainError("the stranger permission group is missing")
            return GroupPromptProjection(
                group_id=group.group_id,
                group_name=group.name,
                soft_prompt_description=group.soft_prompt_description,
                governance_revision=transaction.governance_revision(),
            )

    def create_proposal(
        self,
        draft: ProposalDraft,
        *,
        now: datetime,
        proposal_id: str | None = None,
    ) -> GovernanceProposal:
        """Freeze an exact candidate; creation alone grants no effect authority."""

        _require_aware(now, "proposal creation time")
        if draft.kind not in CREATABLE_PROPOSAL_KINDS:
            raise GovernanceDomainError("proposal kind is retained only for legacy records")
        with self._repository.transaction() as transaction:
            self._validate_draft_target(transaction, draft)
            voters = self._freeze_voters(transaction, draft)
            rule, required = proposal_rule(draft.kind, len(voters))
            proposal = GovernanceProposal(
                proposal_id=proposal_id or new_proposal_id(),
                kind=draft.kind,
                candidate_ref=draft.candidate_ref,
                candidate_hash=draft.candidate_hash,
                candidate_byte_length=draft.candidate_byte_length,
                base_revision=draft.base_revision,
                governance_revision=transaction.governance_revision(),
                eligible_voters=voters,
                vote_rule=rule,
                required_approvals=required,
                created_at=now,
                deadline_at=now + GOVERNANCE_VOTE_WINDOW,
                target_principal=draft.target_principal,
                desired_beichen_core_enabled=draft.desired_beichen_core_enabled,
                requested_by=draft.requested_by,
            )
            transaction.insert_proposal(proposal)
            return proposal

    def cast_vote(
        self,
        proposal_id: str,
        *,
        voter: PrincipalRef,
        decision: VoteDecision,
        now: datetime,
        reauth_receipt: ReauthReceipt | None = None,
    ) -> GovernanceProposal:
        _require_aware(now, "vote time")
        closed_state: ProposalState | None = None
        with self._repository.transaction() as transaction:
            proposal = self._require_proposal(transaction, proposal_id)
            proposal = self._reconcile_proposal(transaction, proposal, now)
            if proposal.state != ProposalState.PENDING:
                # Let this transaction commit the terminal reconciliation before
                # reporting the closed state to the caller.
                closed_state = proposal.state
            else:
                if voter not in proposal.eligible_voters:
                    raise EffectAuthorizationError("voter is absent from the frozen snapshot")
                existing = {vote.voter for vote in transaction.list_votes(proposal_id)}
                if voter in existing:
                    raise DuplicateVoteError("a voter may cast only one non-anonymous vote")
                self._authorize_vote(
                    transaction,
                    proposal,
                    voter=voter,
                    reauth_receipt=reauth_receipt,
                    decision=decision,
                    now=now,
                )
                transaction.add_vote(
                    VoteRecord(
                        proposal_id=proposal_id,
                        voter=voter,
                        decision=decision,
                        cast_at=now,
                        reauth_receipt_id=(
                            reauth_receipt.receipt_id
                            if reauth_receipt is not None
                            else None
                        ),
                    )
                )
                return self._reconcile_proposal(transaction, proposal, now)
        if closed_state is None:
            raise GovernanceDomainError("closed proposal state was not recorded")
        raise ProposalStateError(f"proposal is not open: {closed_state.value}")

    def reconcile_due(self, *, now: datetime) -> tuple[GovernanceProposal, ...]:
        """Expires or invalidates pending/approved proposals in one transaction."""

        _require_aware(now, "proposal reconciliation time")
        changed: list[GovernanceProposal] = []
        with self._repository.transaction() as transaction:
            for proposal in transaction.list_proposals():
                if proposal.state not in {ProposalState.PENDING, ProposalState.APPROVED}:
                    continue
                reconciled = self._reconcile_proposal(transaction, proposal, now)
                if reconciled != proposal:
                    changed.append(reconciled)
        return tuple(changed)

    def prepare_apply(
        self,
        proposal_id: str,
        *,
        now: datetime,
    ) -> ApplyCommand:
        """Reserves a single approved exact candidate for its owner to install."""

        _require_aware(now, "apply preparation time")
        command: ApplyCommand | None = None
        blocked_state: ProposalState | None = None
        with self._repository.transaction() as transaction:
            proposal = self._require_proposal(transaction, proposal_id)
            proposal = self._reconcile_proposal(transaction, proposal, now)
            if proposal.state == ProposalState.APPLYING:
                command = _apply_command(proposal)
            elif proposal.state != ProposalState.APPROVED:
                blocked_state = proposal.state
            else:
                applying = proposal.with_state(ProposalState.APPLYING)
                transaction.replace_proposal(applying)
                command = _apply_command(applying)
        if command is not None:
            return command
        if blocked_state is None:
            raise GovernanceDomainError("application proposal state was not recorded")
        raise ProposalStateError(f"proposal cannot be applied from {blocked_state.value}")

    def record_apply_receipt(
        self,
        receipt: ApplyReceipt,
        *,
        now: datetime,
    ) -> GovernanceProposal:
        """Commits one deterministic owner receipt; retrying the same receipt is safe."""

        _require_aware(now, "apply receipt time")
        invalidated_state_recorded = False
        with self._repository.transaction() as transaction:
            proposal = self._require_proposal(transaction, receipt.proposal_id)
            existing = transaction.get_apply_receipt(proposal.proposal_id)
            if existing is not None:
                if not _same_apply_binding(existing, receipt):
                    raise ProposalStateError("proposal already has a different apply receipt")
                return proposal
            if proposal.state != ProposalState.APPLYING:
                raise ProposalStateError("proposal was not reserved for application")
            if (
                receipt.candidate_hash != proposal.candidate_hash
                or receipt.governance_revision != proposal.governance_revision
            ):
                raise ProposalStateError("apply receipt is not bound to the approved candidate")
            if proposal.governance_revision != transaction.governance_revision():
                transaction.replace_proposal(proposal.with_state(ProposalState.INVALIDATED))
                invalidated_state_recorded = True
            else:
                transaction.insert_apply_receipt(receipt)
                state = (
                    ProposalState.APPLIED
                    if receipt.outcome == ApplyOutcome.APPLIED
                    else ProposalState.APPLY_FAILED
                )
                applied = proposal.with_state(state)
                transaction.replace_proposal(applied)
                return applied
        if invalidated_state_recorded:
            raise ProposalStateError("governance changed before application")
        raise GovernanceDomainError("application receipt outcome was not recorded")

    def proposal(self, proposal_id: str) -> GovernanceProposal:
        with self._repository.transaction() as transaction:
            return self._require_proposal(transaction, proposal_id)

    def _validate_draft_target(
        self,
        transaction: GovernanceTransaction,
        draft: ProposalDraft,
    ) -> None:
        target = draft.target_principal
        if draft.kind == ProposalKind.ADD_EXTERNAL_CORE_ADMIN:
            if target is None or target.kind != PrincipalKind.PERSON:
                raise GovernanceDomainError("core addition needs an external person target")
            current = transaction.get_external_core_admin(target)
            if current is not None and current.snapshot_eligible:
                raise GovernanceDomainError("target is already an active core administrator")
            return
        if draft.kind == ProposalKind.REMOVE_EXTERNAL_CORE_ADMIN:
            if target is None or target.kind != PrincipalKind.PERSON:
                raise GovernanceDomainError("core removal needs an external person target")
            current = transaction.get_external_core_admin(target)
            if current is None or not current.snapshot_eligible:
                raise GovernanceDomainError("target is not an active external core administrator")
            return
        if draft.kind == ProposalKind.BEICHEN_CORE_SWITCH:
            if target != BEICHEN_SOFTWARE_PRINCIPAL:
                raise GovernanceDomainError("only the built-in Beichen principal can switch")
            if draft.desired_beichen_core_enabled == transaction.beichen_core_enabled():
                raise GovernanceDomainError("Beichen core switch would make no change")
            return
        if target is not None or draft.desired_beichen_core_enabled is not None:
            raise GovernanceDomainError("this proposal kind has no principal switch target")

    def _freeze_voters(
        self,
        transaction: GovernanceTransaction,
        draft: ProposalDraft,
    ) -> tuple[PrincipalRef, ...]:
        voters: list[PrincipalRef] = []
        for record in transaction.list_external_core_admins():
            if not record.snapshot_eligible:
                continue
            if (
                transaction.person_group_id(record.principal.principal_id)
                != CORE_ADMIN_GROUP_ID
            ):
                raise GovernanceDomainError(
                    "active external core administrator is outside the fixed core group"
                )
            voters.append(record.principal)
        if transaction.beichen_core_enabled():
            voters.append(BEICHEN_SOFTWARE_PRINCIPAL)
        if draft.kind == ProposalKind.ADD_EXTERNAL_CORE_ADMIN:
            voters = [voter for voter in voters if voter != draft.target_principal]
        elif draft.kind == ProposalKind.REMOVE_EXTERNAL_CORE_ADMIN:
            voters = [voter for voter in voters if voter != draft.target_principal]
        elif draft.kind == ProposalKind.BEICHEN_CORE_SWITCH:
            # Beichen cannot decide whether it receives its own core authority.
            voters = [voter for voter in voters if voter != BEICHEN_SOFTWARE_PRINCIPAL]
        snapshot = tuple(sorted(set(voters), key=lambda voter: voter.key))
        if not snapshot:
            raise GovernanceDomainError("proposal has no eligible core voters")
        return snapshot

    def _authorize_vote(
        self,
        transaction: GovernanceTransaction,
        proposal: GovernanceProposal,
        *,
        voter: PrincipalRef,
        reauth_receipt: ReauthReceipt | None,
        decision: VoteDecision,
        now: datetime,
    ) -> None:
        if voter == BEICHEN_SOFTWARE_PRINCIPAL:
            if not transaction.beichen_core_enabled():
                raise EffectAuthorizationError("Beichen core authority is disabled")
            if reauth_receipt is not None:
                raise EffectAuthorizationError("software votes do not accept human receipts")
            return
        record = transaction.get_external_core_admin(voter)
        if record is None or not record.snapshot_eligible:
            raise EffectAuthorizationError("voter no longer has active core eligibility")
        if transaction.person_group_id(voter.principal_id) != CORE_ADMIN_GROUP_ID:
            raise EffectAuthorizationError("voter is outside the fixed core group")
        if record.credential_state != CredentialState.READY:
            raise EffectAuthorizationError("voter credential is not ready")
        if reauth_receipt is None:
            raise EffectAuthorizationError("external core votes require a reauth receipt")
        if reauth_receipt.decision != decision:
            raise EffectAuthorizationError("reauth receipt decision does not match the vote")
        if reauth_receipt.credential_revision != record.credential_revision:
            raise EffectAuthorizationError("reauth receipt credential revision is stale")
        try:
            transaction.consume_reauth_receipt(
                reauth_receipt,
                now=now,
                proposal=proposal,
                voter=voter,
                decision=decision,
            )
        except ReauthReceiptRejected as exc:
            raise EffectAuthorizationError(str(exc)) from exc

    def _reconcile_proposal(
        self,
        transaction: GovernanceTransaction,
        proposal: GovernanceProposal,
        now: datetime,
    ) -> GovernanceProposal:
        if proposal.state in TERMINAL_PROPOSAL_STATES:
            return proposal
        if proposal.governance_revision != transaction.governance_revision():
            invalidated = proposal.with_state(ProposalState.INVALIDATED)
            transaction.replace_proposal(invalidated)
            return invalidated
        if proposal.state == ProposalState.APPROVED:
            return proposal
        if proposal.state == ProposalState.APPLYING:
            return proposal
        if now >= proposal.deadline_at:
            expired = proposal.with_state(ProposalState.EXPIRED)
            transaction.replace_proposal(expired)
            return expired
        votes = transaction.list_votes(proposal.proposal_id)
        yes = sum(vote.decision == VoteDecision.YES for vote in votes)
        no = sum(vote.decision == VoteDecision.NO for vote in votes)
        remaining = len(proposal.eligible_voters) - yes - no
        next_state = _decision_state(proposal, yes=yes, no=no, remaining=remaining)
        if next_state == ProposalState.PENDING:
            return proposal
        decided = proposal.with_state(next_state)
        transaction.replace_proposal(decided)
        return decided

    @staticmethod
    def _require_proposal(
        transaction: GovernanceTransaction,
        proposal_id: str,
    ) -> GovernanceProposal:
        proposal = transaction.get_proposal(proposal_id)
        if proposal is None:
            raise GovernanceDomainError("governance proposal does not exist")
        return proposal


def _decision_state(
    proposal: GovernanceProposal,
    *,
    yes: int,
    no: int,
    remaining: int,
) -> ProposalState:
    if proposal.vote_rule == VoteRule.UNANIMOUS:
        if no:
            return ProposalState.REJECTED
        if yes == len(proposal.eligible_voters):
            return ProposalState.APPROVED
        return ProposalState.PENDING
    if proposal.vote_rule == VoteRule.STRICT_TWO_THIRDS:
        required = proposal.required_approvals
        if required is None:
            raise GovernanceDomainError("supermajority proposal lacks its threshold")
        if yes >= required:
            return ProposalState.APPROVED
        if yes + remaining < required:
            return ProposalState.REJECTED
        return ProposalState.PENDING
    if proposal.vote_rule == VoteRule.ALL_VOTERS_MAJORITY:
        if yes + no == len(proposal.eligible_voters):
            return ProposalState.APPROVED if yes > no else ProposalState.REJECTED
        if yes + remaining <= no:
            return ProposalState.REJECTED
        return ProposalState.PENDING
    raise GovernanceDomainError("unknown proposal vote rule")


def _group_decision(
    principal: PrincipalRef,
    permission: HardPermission,
    revision: int,
    group: PermissionGroup | None,
) -> EffectAuthorizationDecision:
    if group is None:
        return _deny(
            principal,
            revision,
            None,
            "permission_group_unresolved",
            "No current permission group could be resolved for this principal.",
        )
    if permission in group.hard_permissions:
        return EffectAuthorizationDecision(
            allowed=True,
            code="governance_effect_authorized",
            governance_revision=revision,
            principal=principal,
            group_id=group.group_id,
            reason="Current group has the required fixed hard permission.",
        )
    return _deny(
        principal,
        revision,
        group.group_id,
        "hard_permission_missing",
        "Current group does not hold this hard permission.",
    )


def _deny(
    principal: PrincipalRef,
    revision: int,
    group_id: str | None,
    code: str,
    reason: str,
) -> EffectAuthorizationDecision:
    return EffectAuthorizationDecision(
        allowed=False,
        code=code,
        governance_revision=revision,
        principal=principal,
        group_id=group_id,
        reason=reason,
    )


def _apply_command(proposal: GovernanceProposal) -> ApplyCommand:
    return ApplyCommand(
        proposal_id=proposal.proposal_id,
        kind=proposal.kind,
        candidate_ref=proposal.candidate_ref,
        candidate_hash=proposal.candidate_hash,
        candidate_byte_length=proposal.candidate_byte_length,
        base_revision=proposal.base_revision,
        governance_revision=proposal.governance_revision,
        target_principal=proposal.target_principal,
        desired_beichen_core_enabled=proposal.desired_beichen_core_enabled,
    )


def _same_apply_binding(left: ApplyReceipt, right: ApplyReceipt) -> bool:
    """Receipt timestamps are audit metadata, not part of deterministic identity."""

    return (
        left.receipt_id == right.receipt_id
        and left.proposal_id == right.proposal_id
        and left.candidate_hash == right.candidate_hash
        and left.governance_revision == right.governance_revision
        and left.outcome == right.outcome
        and left.owner_receipt_hash == right.owner_receipt_hash
    )


def _require_aware(value: datetime, field_name: str) -> None:
    if value.tzinfo is None or value.utcoffset() is None:
        raise ValueError(f"{field_name} must be timezone-aware")
