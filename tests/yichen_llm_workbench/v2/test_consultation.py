from __future__ import annotations

from pathlib import Path

import pytest
from pydantic import ValidationError

from core.yichen_llm_workbench.v2.consultation import (
    CONSULTATION_DELIVERY_AUTHORITY_REF,
    CONSULTATION_OBLIGATION_AUTHORITY_REF,
    ConsultationCheckpointMaterial,
    ConsultationController,
    ConsultationDeadlineDecision,
    ConsultationDeliveryIntentVerifier,
    ConsultationDraft,
)
from core.yichen_llm_workbench.v2.contracts import (
    ConsultationReply,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.lifecycle import (
    EffectStartAuthorityRegistration,
    EffectStartSinkClaim,
)
from tests.yichen_llm_workbench.v2.test_planning import (
    NOW,
    _b05_stack,
    _origin,
    _refresh_fence,
    _request,
)


ANSWER_SCHEMA = {
    "$schema": "https://json-schema.org/draft/2020-12/schema",
    "type": "object",
    "required": ["decision"],
    "properties": {"decision": {"type": "string"}},
    "additionalProperties": False,
}


class _Checkpoint:
    def __init__(self, plan) -> None:
        self.plan = plan

    def freeze_checkpoint(self, **kwargs) -> ConsultationCheckpointMaterial:
        assert kwargs["plan_revision_id"] == self.plan.plan_revision_id
        return ConsultationCheckpointMaterial(
            source_authority=CONSULTATION_OBLIGATION_AUTHORITY_REF,
            plan_revision_id=self.plan.plan_revision_id,
            plan_sha256=canonical_sha256(self.plan),
            budget_sha256="1" * 64,
            context_sha256="2" * 64,
            child_barrier_closed=True,
            in_flight_tool_attempts=0,
        )


class _Policy:
    def __init__(self, on_timeout: str = "block_with_evidence") -> None:
        self.on_timeout = on_timeout

    def decide_deadline(self, **_kwargs) -> ConsultationDeadlineDecision:
        return ConsultationDeadlineDecision(
            reply_window_ms=10_000,
            on_timeout=self.on_timeout,
            default_resolution_summary="No authenticated answer arrived before the deadline.",
            policy_ref="policy:test",
        )


class _ConsultationSink:
    def __init__(self) -> None:
        self.enqueued: list[str] = []
        self.requests = []
        self._claims: dict[str, EffectStartSinkClaim] = {}
        self.fail_before_claim_once = False

    def ensure_started_once(self, claim_request):
        request = claim_request.request
        existing = self._claims.get(request.idempotency_key)
        if existing is not None:
            return existing
        if self.fail_before_claim_once:
            self.fail_before_claim_once = False
            raise RuntimeError("injected crash after delivery authorization")
        receipt = {
            "request_id": request.request_id,
            "outbox_ref": request.outbox_ref,
            "request_sha256": claim_request.request_sha256,
            "receiver_generation": request.expected_generation,
        }
        claim = EffectStartSinkClaim(
            authority_ref=request.authority_ref,
            kind=request.kind,
            task_execution_id=request.task_execution_id,
            idempotency_key=request.idempotency_key,
            authorization_payload_sha256=(
                claim_request.authorization_payload_sha256
            ),
            authorized_head_transaction_sha256=(
                claim_request.authorized_head_transaction_sha256
            ),
            authorized_sequence=claim_request.authorized_sequence,
            authorized_generation=claim_request.authorized_generation,
            trusted_now_unix_ms=claim_request.trusted_now_unix_ms,
            authorization_deadline_unix_ms=(
                claim_request.authorization_deadline_unix_ms
            ),
            request_sha256=claim_request.request_sha256,
            sink_claim_ref=f"beichen-claim-{request.idempotency_key[-24:]}",
            sink_claim_receipt=receipt,
            sink_claim_sha256=canonical_sha256(receipt),
            started_at_unix_ms=claim_request.trusted_now_unix_ms,
        )
        self._claims[request.idempotency_key] = claim
        self.enqueued.append(request.outbox_ref)
        self.requests.append(request)
        return claim


class _Authenticator:
    reply: ConsultationReply | None = None

    def authenticate_reply(self, received: object) -> ConsultationReply:
        if received != {"signed": "opaque-beichen-envelope"} or self.reply is None:
            raise PermissionError("reply authentication failed")
        return self.reply


class _CrashingWaiting:
    def __init__(self, inner, *, after_commit: bool) -> None:
        self.inner = inner
        self.after_commit = after_commit

    def enter_waiting(self, *args, **kwargs):
        if not self.after_commit:
            raise RuntimeError("injected pre-wait failure")
        self.inner.enter_waiting(*args, **kwargs)
        raise RuntimeError("injected response loss after waiting commit")

    def requeue_from_reply(self, *args, **kwargs):
        return self.inner.requeue_from_reply(*args, **kwargs)

    def expire_consultation(self, *args, **kwargs):
        return self.inner.expire_consultation(*args, **kwargs)


class _TakeoverBeforeWaiting:
    def __init__(self, inner, clock) -> None:
        self.inner = inner
        self.clock = clock
        self.takeover = None

    def enter_waiting(self, request, **kwargs):
        fence = kwargs["lease_fence"]
        self.clock["now"] = fence.lease_deadline_unix_ms
        self.takeover = self.inner.takeover_expired(
            request.task_execution_id,
            lease_owner_ref="worker-2",
            command_id="takeover-before-consultation-wait",
            observed_wall_clock_unix_ms=self.clock["now"],
        )
        raise RuntimeError("injected takeover before waiting commit")

    def requeue_from_reply(self, *args, **kwargs):
        return self.inner.requeue_from_reply(*args, **kwargs)

    def expire_consultation(self, *args, **kwargs):
        return self.inner.expire_consultation(*args, **kwargs)


def _draft() -> ConsultationDraft:
    return ConsultationDraft(
        question="Which durable option should the controller use?",
        blocking_reason="Only the authenticated Beichen origin has this authority.",
        known_facts=("All locally discoverable evidence has been exhausted.",),
        attempted_evidence=(),
        requested_answer_schema=ANSWER_SCHEMA,
    )


def _controller(
    stack,
    plan,
    *,
    on_timeout="block_with_evidence",
    lifecycle_override=None,
):
    (
        _execution_id,
        _admission,
        lifecycle,
        leases,
        _scheduler,
        _fence,
        codec,
        _planning,
    ) = stack
    authenticator = _Authenticator()
    controller = ConsultationController(
        domain_reader=lifecycle,
        writer=leases,
        codec=codec,
        lifecycle=leases if lifecycle_override is None else lifecycle_override,
        checkpoint_port=_Checkpoint(plan),
        policy_port=_Policy(on_timeout),
        effect_start_port=leases,
        reply_authenticator=authenticator,
    )
    return controller, authenticator


def _consultation_stack(
    tmp_path: Path,
    *,
    key: str,
    beichen: bool = True,
    wall_clock=None,
):
    sink = _ConsultationSink()

    stack = _b05_stack(
        tmp_path,
        request=_request(key=key),
        origin=_origin(beichen=beichen),
        wall_clock=(lambda: NOW) if wall_clock is None else wall_clock,
        effect_start_authorities=lambda codec: {
            CONSULTATION_DELIVERY_AUTHORITY_REF: EffectStartAuthorityRegistration(
                authority_ref=CONSULTATION_DELIVERY_AUTHORITY_REF,
                kind="consultation_delivery",
                intent_verifier=(verifier := ConsultationDeliveryIntentVerifier(
                    codec=codec
                )),
                sink=sink,
                domain_event_types=verifier.domain_event_types,
            )
        },
    )
    return stack, sink


def _beichen_plan(stack):
    execution_id, _admission, lifecycle, _leases, _scheduler, fence, _codec, planning = stack
    plan = planning.commit_initial_plan(
        execution_id,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="initial-plan",
        occurred_at_unix_ms=NOW,
    )
    return plan, _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)


def test_draft_rejects_controller_fields() -> None:
    payload = _draft().model_dump(mode="json")
    for forbidden in (
        "authority_ref",
        "owner",
        "generation",
        "deadline_unix_ms",
        "session_id",
        "lease_id",
        "title",
        "committed_by_controller",
    ):
        with pytest.raises(ValidationError):
            ConsultationDraft.model_validate({**payload, forbidden: "forbidden"})


















