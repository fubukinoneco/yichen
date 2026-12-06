from __future__ import annotations

from contextlib import AbstractContextManager, contextmanager
from dataclasses import replace
from datetime import datetime
import threading
from typing import Iterator, Protocol, runtime_checkable

from .contracts import (
    ApplyReceipt,
    BEICHEN_SOFTWARE_PRINCIPAL,
    CoreAdminStatus,
    ExternalCoreAdmin,
    GovernanceProposal,
    PermissionGroup,
    PrincipalRef,
    ReauthReceipt,
    VoteDecision,
    VoteRecord,
    default_permission_groups,
)


class GovernanceRepositoryError(RuntimeError):
    pass


class DuplicateVoteError(GovernanceRepositoryError):
    pass


class ReauthReceiptRejected(GovernanceRepositoryError):
    pass


@runtime_checkable
class GovernanceTransaction(Protocol):
    """Narrow persistence contract; person/identity truth remains outside M4.

    A production implementation must use one database transaction for receipt
    consumption and vote insertion. Any group, M2 person-group, external-core,
    or Beichen-switch mutation must advance ``governance_revision`` in that
    same transaction so frozen proposals fail closed instead of voting on stale
    eligibility.
    """

    def governance_revision(self) -> int: ...

    def get_group(self, group_id: str) -> PermissionGroup | None: ...

    def list_groups(self) -> tuple[PermissionGroup, ...]: ...

    def person_group_id(self, person_id: str) -> str | None: ...

    def get_external_core_admin(
        self, principal: PrincipalRef
    ) -> ExternalCoreAdmin | None: ...

    def list_external_core_admins(self) -> tuple[ExternalCoreAdmin, ...]: ...

    def beichen_core_enabled(self) -> bool: ...

    def get_proposal(self, proposal_id: str) -> GovernanceProposal | None: ...

    def list_proposals(self) -> tuple[GovernanceProposal, ...]: ...

    def insert_proposal(self, proposal: GovernanceProposal) -> None: ...

    def replace_proposal(self, proposal: GovernanceProposal) -> None: ...

    def list_votes(self, proposal_id: str) -> tuple[VoteRecord, ...]: ...

    def add_vote(self, vote: VoteRecord) -> None: ...

    def consume_reauth_receipt(
        self,
        receipt: ReauthReceipt,
        *,
        now: datetime,
        proposal: GovernanceProposal,
        voter: PrincipalRef,
        decision: VoteDecision,
    ) -> None: ...

    def get_apply_receipt(self, proposal_id: str) -> ApplyReceipt | None: ...

    def insert_apply_receipt(self, receipt: ApplyReceipt) -> None: ...


@runtime_checkable
class GovernanceRepository(Protocol):
    def transaction(self) -> AbstractContextManager[GovernanceTransaction]: ...


class InMemoryGovernanceRepository:
    """Reference-only transactional repository for domain tests.

    It deliberately is not a SQLite fallback. Production must adapt this protocol
    to the module-four PostgreSQL schema and use M2's owner port for person-group
    reads and writes.
    """

    def __init__(self) -> None:
        self._lock = threading.RLock()
        self._groups = {group.group_id: group for group in default_permission_groups()}
        self._person_groups: dict[str, str] = {}
        self._external_core_admins: dict[str, ExternalCoreAdmin] = {}
        self._beichen_core_enabled = False
        self._governance_revision = 1
        self._proposals: dict[str, GovernanceProposal] = {}
        self._votes: dict[str, dict[str, VoteRecord]] = {}
        self._issued_reauth_receipts: dict[str, ReauthReceipt] = {}
        self._consumed_reauth_receipts: set[str] = set()
        self._apply_receipts: dict[str, ApplyReceipt] = {}

    @contextmanager
    def transaction(self) -> Iterator["InMemoryGovernanceRepository"]:
        with self._lock:
            backup = (
                dict(self._groups),
                dict(self._person_groups),
                dict(self._external_core_admins),
                self._beichen_core_enabled,
                self._governance_revision,
                dict(self._proposals),
                {key: dict(value) for key, value in self._votes.items()},
                dict(self._issued_reauth_receipts),
                set(self._consumed_reauth_receipts),
                dict(self._apply_receipts),
            )
            try:
                yield self
            except Exception:
                (
                    self._groups,
                    self._person_groups,
                    self._external_core_admins,
                    self._beichen_core_enabled,
                    self._governance_revision,
                    self._proposals,
                    self._votes,
                    self._issued_reauth_receipts,
                    self._consumed_reauth_receipts,
                    self._apply_receipts,
                ) = backup
                raise

    # Test/bootstrap helpers. Production adapters must route person-group changes
    # through M2 instead of persisting a second membership table here.
    def assign_person_group(self, person_id: str, group_id: str) -> None:
        if not person_id.startswith("PID_"):
            raise ValueError("person group assignment needs an M2 PID")
        with self.transaction():
            if group_id not in self._groups:
                raise GovernanceRepositoryError("permission group is unknown")
            if self._person_groups.get(person_id) != group_id:
                self._person_groups[person_id] = group_id
                self._advance_governance_revision()

    def upsert_group(self, group: PermissionGroup) -> None:
        with self.transaction():
            existing = self._groups.get(group.group_id)
            if existing != group:
                revision = (existing.revision + 1) if existing is not None else 1
                self._groups[group.group_id] = replace(group, revision=revision)
                self._advance_governance_revision()

    def upsert_external_core_admin(self, record: ExternalCoreAdmin) -> None:
        with self.transaction():
            key = record.principal.key
            existing = self._external_core_admins.get(key)
            if existing != record:
                revision = (existing.revision + 1) if existing is not None else 1
                self._external_core_admins[key] = replace(record, revision=revision)
                self._advance_governance_revision()

    def set_beichen_core_enabled(self, enabled: bool) -> None:
        if not isinstance(enabled, bool):
            raise ValueError("Beichen core switch must be boolean")
        with self.transaction():
            if self._beichen_core_enabled != enabled:
                self._beichen_core_enabled = enabled
                self._advance_governance_revision()

    def issue_reauth_receipt(self, receipt: ReauthReceipt) -> None:
        """Test stand-in for the protected Rust Credential Host."""

        with self.transaction():
            if receipt.receipt_id in self._issued_reauth_receipts:
                raise GovernanceRepositoryError("reauth receipt ID was reused")
            self._issued_reauth_receipts[receipt.receipt_id] = receipt

    def governance_revision(self) -> int:
        return self._governance_revision

    def get_group(self, group_id: str) -> PermissionGroup | None:
        return self._groups.get(group_id)

    def list_groups(self) -> tuple[PermissionGroup, ...]:
        return tuple(sorted(self._groups.values(), key=lambda group: group.group_id))

    def person_group_id(self, person_id: str) -> str | None:
        return self._person_groups.get(person_id)

    def get_external_core_admin(
        self, principal: PrincipalRef
    ) -> ExternalCoreAdmin | None:
        return self._external_core_admins.get(principal.key)

    def list_external_core_admins(self) -> tuple[ExternalCoreAdmin, ...]:
        return tuple(
            sorted(
                self._external_core_admins.values(),
                key=lambda record: record.principal.key,
            )
        )

    def beichen_core_enabled(self) -> bool:
        return self._beichen_core_enabled

    def get_proposal(self, proposal_id: str) -> GovernanceProposal | None:
        return self._proposals.get(proposal_id)

    def list_proposals(self) -> tuple[GovernanceProposal, ...]:
        return tuple(sorted(self._proposals.values(), key=lambda value: value.proposal_id))

    def insert_proposal(self, proposal: GovernanceProposal) -> None:
        if proposal.proposal_id in self._proposals:
            raise GovernanceRepositoryError("proposal ID was reused")
        self._proposals[proposal.proposal_id] = proposal

    def replace_proposal(self, proposal: GovernanceProposal) -> None:
        if proposal.proposal_id not in self._proposals:
            raise GovernanceRepositoryError("proposal does not exist")
        self._proposals[proposal.proposal_id] = proposal

    def list_votes(self, proposal_id: str) -> tuple[VoteRecord, ...]:
        votes = self._votes.get(proposal_id, {})
        return tuple(sorted(votes.values(), key=lambda vote: vote.voter.key))

    def add_vote(self, vote: VoteRecord) -> None:
        votes = self._votes.setdefault(vote.proposal_id, {})
        if vote.voter.key in votes:
            raise DuplicateVoteError("a voter may cast only one non-anonymous vote")
        votes[vote.voter.key] = vote

    def consume_reauth_receipt(
        self,
        receipt: ReauthReceipt,
        *,
        now: datetime,
        proposal: GovernanceProposal,
        voter: PrincipalRef,
        decision: VoteDecision,
    ) -> None:
        issued = self._issued_reauth_receipts.get(receipt.receipt_id)
        if issued != receipt or receipt.receipt_id in self._consumed_reauth_receipts:
            raise ReauthReceiptRejected("reauth receipt is unavailable or already consumed")
        if (
            not receipt.is_valid_at(now)
            or receipt.principal != voter
            or receipt.proposal_id != proposal.proposal_id
            or receipt.candidate_hash != proposal.candidate_hash
            or receipt.decision != decision
        ):
            raise ReauthReceiptRejected("reauth receipt is not bound to this vote")
        self._consumed_reauth_receipts.add(receipt.receipt_id)

    def get_apply_receipt(self, proposal_id: str) -> ApplyReceipt | None:
        return self._apply_receipts.get(proposal_id)

    def insert_apply_receipt(self, receipt: ApplyReceipt) -> None:
        existing = self._apply_receipts.get(receipt.proposal_id)
        if existing is not None and existing != receipt:
            raise GovernanceRepositoryError("proposal already has a different apply receipt")
        self._apply_receipts[receipt.proposal_id] = receipt

    def _advance_governance_revision(self) -> None:
        self._governance_revision += 1


def is_active_external_core(record: ExternalCoreAdmin | None) -> bool:
    return record is not None and record.status == CoreAdminStatus.ACTIVE


def is_beichen(principal: PrincipalRef) -> bool:
    return principal == BEICHEN_SOFTWARE_PRINCIPAL
