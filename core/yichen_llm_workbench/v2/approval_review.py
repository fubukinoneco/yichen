"""Bounded, single-use approval decisions on the existing physical executor."""

from __future__ import annotations

import json
import re
import threading
import time
from concurrent.futures import Future, ThreadPoolExecutor, TimeoutError
from hashlib import sha256
from uuid import uuid4

from core.conversation_framework.contracts import ApprovalReview, ApprovalReviewDecision
from core.llm_core.approval_evidence import MAX_REVIEW_INPUT_BYTES, ReviewUserIntent, review_public_text, valid_review_user_intent
from core.llm_core.bundled_local_channel import INTENT_REVIEW_MODEL_INSTRUCTIONS, MAX_APPROVAL_MODEL_ATTEMPTS

from ..contracts import JobRequest, Operation, RouteRequest
from ..providers import ProviderExecutionError
from .furnace_client import FurnaceTransportError, REVIEW_DEADLINE_CODE
from .model_options import BUNDLED_APPROVAL_MODEL_REF, ModelOptionUnavailable
from .task_runtime_provider import CurrentProviderSubmissionState, current_provider_failure_code
from .task_runtime_state import RuntimeAttemptKind, RuntimeAttemptStatus, RuntimeDataRef, RuntimeValueRef


_REVIEW_SECONDS = 60
_CANCEL_GRACE_SECONDS = 3
_MAX_RECENT_REVIEWS = 256
_HEX_ID = re.compile(r"^[a-f0-9]{32}$")
_DIGEST = re.compile(r"^[a-f0-9]{64}$")


REVIEW_DECODER_REASONS = frozenset({
    "invalid_text", "invalid_completion", "duplicate_field", "invalid_json", "invalid_fields",
    "proof_mismatch", "invalid_decision",
})
REVIEW_FAILURE_REASONS = frozenset({
    "model_unavailable", "not_dispatched", "provider_failed", "outcome_unknown",
    "deadline_elapsed", "deadline_outcome_unknown",
})


class ApprovalReviewUnavailable(RuntimeError):
    def __init__(self, reason=None, *, failure_reason=None, provider_code=None, http_status=None):
        super().__init__("llm.interactive.approval_review_unavailable")
        self.reason = reason if type(reason) is str and reason in REVIEW_DECODER_REASONS else None
        self.failure_reason = (failure_reason if type(failure_reason) is str and failure_reason in REVIEW_FAILURE_REASONS
                               else None)
        self.provider_code = current_provider_failure_code({"code": provider_code})
        self.http_status = http_status if type(http_status) is int and 400 <= http_status <= 599 else None


class _UnsettledReview(ApprovalReviewUnavailable):
    def __init__(self, failure_reason, signal=None, reconcile=None):
        super().__init__(failure_reason=failure_reason)
        self.signal = signal
        self.reconcile = reconcile


def require_approval_model(catalog, model_ref):
    option = catalog.ensure_configurable(model_ref, role="chat", _for_approval=True)
    if not option.selectable:
        raise ModelOptionUnavailable("the approval model is not available")
    if model_ref == BUNDLED_APPROVAL_MODEL_REF and not option.private_route_binding.reviewer_only:
        raise ModelOptionUnavailable("the reserved bundled reviewer reference does not identify the bundled reviewer")
    return option


def _valid_review(review):
    return (type(review) is ApprovalReview and review.action == "tool"
            and isinstance(review.ref, str) and 1 <= len(review.ref) <= 256
            and isinstance(review.approval_id, str) and _HEX_ID.fullmatch(review.approval_id) is not None
            and all(isinstance(value, str) and _DIGEST.fullmatch(value) is not None
                    for value in (review.action_sha256, review.permission_revision))
            and type(review.preview) is dict
            and (review.user_intent is None or (type(review.user_intent) is ReviewUserIntent
                                                and valid_review_user_intent(review.user_intent.payload())))
            and (review.model_explanation is None or review_public_text(review.model_explanation) == review.model_explanation)
            and all(value is None or type(value) is dict
                    for value in (review.observed_prior_effect, review.verified_target_reference))
            and review.authorization in ("within_owner_ceiling", "covered"))


def _proof(review):
    return {"approval_id": review.approval_id, "action_sha256": review.action_sha256,
            "permission_revision": review.permission_revision}


def _review_request(review, route, *, responses=False, attempt_id="review", bundled=False):
    try:
        preview = dict(review.preview)
        # Reserved evidence only comes from the host, never from tool arguments.
        for field in ("observed_prior_effect", "verified_target_reference"):
            preview.pop(field, None)
            if (evidence := getattr(review, field)) is not None:
                preview[field] = evidence
        data = json.dumps({**_proof(review), "tool": review.ref, "preview": preview,
                           "owner_authorization": review.authorization,
                           "user_intent": None if review.user_intent is None else review.user_intent.payload(),
                           "model_explanation": review.model_explanation}, ensure_ascii=False,
                          allow_nan=False, separators=(",", ":"))
        if len(data.encode("utf-8")) > MAX_REVIEW_INPUT_BYTES:
            raise ValueError("review preview exceeds its limit")
    except (ValueError, TypeError, RecursionError):
        raise ApprovalReviewUnavailable() from None
    return JobRequest(
        job_id="approval-review-" + review.approval_id, step_id=attempt_id, operation=Operation.CHAT,
        **route,
        input={"messages": [{"role": "system", "content": INTENT_REVIEW_MODEL_INSTRUCTIONS}, {"role": "user", "content": data}]},
        # Remote reviewers are ordinary chat calls. Only the bundled reviewer
        # uses its known local decoder constraint; both use the same local proof check.
        parameters={"response_format": "json_object" if bundled else None, "background": None, "n": None, "stop": None,
                    "previous_response_id": None, "conversation": None, "store": False if responses else None,
                    "features": {"thinking": False}, **({"temperature": 0} if bundled else {})},
    )


def _decode_decision(review, result, *, compact=False):
    data = result.get("data") if isinstance(result, dict) else None
    text = data.get("text") if isinstance(data, dict) else None
    if not isinstance(text, str) or len(text) > 4096:
        raise ApprovalReviewUnavailable("invalid_text")
    if (data.get("tool_calls") or data.get("finish_reason") not in (None, "stop", "end_turn", "completed")
            or data.get("status") not in (None, "completed", "succeeded")):
        raise ApprovalReviewUnavailable("invalid_completion")

    def unique_fields(pairs):
        value = {}
        for key, item in pairs:
            if key in value:
                raise ApprovalReviewUnavailable("duplicate_field")
            value[key] = item
        return value

    try:
        decision = json.loads(text, object_pairs_hook=unique_fields)
    except (ValueError, RecursionError):
        raise ApprovalReviewUnavailable("invalid_json") from None
    proof = _proof(review)
    if type(decision) is not dict:
        raise ApprovalReviewUnavailable("invalid_fields")
    fields = set(decision) - {"reason"}
    if not (compact and fields == {"decision"}):
        if fields != {*proof, "decision"}:
            raise ApprovalReviewUnavailable("invalid_fields")
        if any(decision[key] != value for key, value in proof.items()):
            raise ApprovalReviewUnavailable("proof_mismatch")
    if decision["decision"] not in ("approve", "escalate_user", "deny"):
        raise ApprovalReviewUnavailable("invalid_decision")
    reason = review_public_text(decision.get("reason"))
    if "reason" in decision and reason is None:
        raise ApprovalReviewUnavailable("invalid_fields")
    # Legacy and small models can say "deny". It is advisory, never a veto.
    return ApprovalReviewDecision("approve" if decision["decision"] == "approve" else "escalate_user", reason)


class ApprovalReviewLane:
    """Bound callback workers; model work still uses the same provider queue."""

    def __init__(self):
        self._executor = ThreadPoolExecutor(max_workers=2, thread_name_prefix="workbench-approval-review")
        self._slots = threading.BoundedSemaphore(2)
        self._seen = {}
        self._lock = threading.Lock()
        self._closed = threading.Event()

    def submit(self, application, *, model_ref, review, is_current, record=None, deadline=None):
        with self._lock:
            if len(self._seen) >= _MAX_RECENT_REVIEWS:
                # Only forget a proof after its issuing owner will no longer
                # authorize it, so even long-lived hosts cannot replay it.
                self._seen = {key: active for key, active in self._seen.items() if active()}
            if (self._closed.is_set() or not _valid_review(review) or not callable(is_current)
                    or review.approval_id in self._seen or len(self._seen) >= _MAX_RECENT_REVIEWS
                    or not self._slots.acquire(blocking=False)):
                failure = Future()
                failure.set_exception(ApprovalReviewUnavailable())
                return failure
            self._seen[review.approval_id] = is_current
            try:
                result = self._executor.submit(self._run, application, model_ref, review, is_current, record, deadline)
            except Exception:
                self._slots.release()
                raise
        result.add_done_callback(lambda future: self._slots.release() if future.cancelled() else None)
        return result

    def _run(self, application, model_ref, review, is_current, record, deadline):
        try:
            return application.review_interactive_action(model_ref=model_ref, review=review,
                is_current=is_current, cancelled=self._closed, deadline=deadline,
                **({"record": record} if record is not None else {}))
        except _UnsettledReview as error:
            if error.signal is not None:
                reconcile = error.reconcile
                # The broker resolves its signal under its own locks. Only
                # enqueue cleanup here; no provider API is called inline.
                error.signal.add_done_callback(lambda _: self._schedule_reconcile(reconcile))
            raise ApprovalReviewUnavailable(failure_reason=error.failure_reason) from None
        finally:
            self._slots.release()

    def _schedule_reconcile(self, reconcile):
        def complete():
            reconcile()
        try:
            self._executor.submit(complete)
        except RuntimeError:
            # The application owns provider shutdown and retirement.
            return

    def close(self):
        with self._lock:
            if not self._closed.is_set():
                self._closed.set()
                self._executor.shutdown(wait=False, cancel_futures=True)


def execute_approval_review(kernel, *, model_ref, review, is_current, cancelled, record=None, deadline=None):
    if not _valid_review(review):
        raise ApprovalReviewUnavailable()
    until = time.monotonic() + _REVIEW_SECONDS
    if deadline is not None:
        until = min(until, deadline - _CANCEL_GRACE_SECONDS)
    execution_id = "approval-review-" + review.approval_id
    release = True
    try:
        return _attempts(kernel, model_ref, review, is_current, cancelled, record, until)
    except _UnsettledReview:
        release = False  # Original result reconciliation owns this snapshot.
        raise
    finally:
        if release:
            kernel._release_furnace_snapshot(execution_id)


def _attempts(kernel, model_ref, review, is_current, cancelled, record, until):
    # The two local workers share a monotonic clock. Keep one cutoff across retries.
    review_deadline_ns = int(until * 1_000_000_000)
    for attempt in range(MAX_APPROVAL_MODEL_ATTEMPTS):
        try:
            return _execute_attempt(kernel, model_ref, review, is_current, cancelled, record, until, review_deadline_ns)
        except ApprovalReviewUnavailable as error:
            # Retry only an already settled supplier failure or a decoded, invalid reply.
            # Unknown delivery, cancellation and an actual decision are never replayed.
            if (attempt + 1 == MAX_APPROVAL_MODEL_ATTEMPTS or not (error.reason or error.failure_reason == "provider_failed")
                    or time.monotonic() >= until):
                raise


def _execute_attempt(kernel, model_ref, review, is_current, cancelled, record, until, review_deadline_ns):
    if not _valid_review(review) or cancelled.is_set() or is_current() is not True:
        raise ApprovalReviewUnavailable()

    with kernel._provider_config_lock:
        if (kernel.configuration.settings_store.load().default_approval_model_ref != model_ref
                or kernel._phase != "active"):
            raise ApprovalReviewUnavailable()
        if kernel._provider_catalog_identity is not None:
            kernel._provider_catalog_authority.require_published(kernel._provider_catalog_identity)
        option = require_approval_model(kernel.control_settings._model_options, model_ref)
        registration = next((item for item in kernel._provider_routes
                             if item.route.model_option_ref == model_ref), None)
        if registration is None or registration.private_route_binding != option.private_route_binding:
            raise ApprovalReviewUnavailable()
        binding = registration.private_route_binding
        provider = kernel._current_provider_executor
        route = provider.resolve_route(RouteRequest(
            channel_id=binding.channel_id, model_id=binding.model_id, operation=Operation.CHAT,
            definition_fingerprint=binding.definition_fingerprint,
        ))
        channel = next(item.model_copy(deep=True) for item in kernel._provider_runtime._channels_config.channels
                       if item.channel_id == binding.channel_id)
        if time.monotonic() >= until:
            raise ApprovalReviewUnavailable(failure_reason="deadline_elapsed")
        attempt_id = "attempt-" + uuid4().hex
        request = _review_request(review, route, attempt_id=attempt_id, bundled=binding.reviewer_only, responses=(
            channel.adapter == "openai" and channel.options.get("api_variant") == "responses"
        ))
        execution_id = request.job_id
        snapshot = kernel._owned_furnace.get(execution_id)
        if snapshot is None:
            try:
                snapshot = kernel._bind_furnace(kind="approval", scope_id=review.approval_id,
                    routes=((registration, Operation.CHAT),), review_proof={**_proof(review),
                        "review_input_sha256": sha256(request.input["messages"][1]["content"].encode("utf-8")).hexdigest()},
                    review_deadline_ns=review_deadline_ns)
            except FurnaceTransportError as error:
                if error.code != REVIEW_DEADLINE_CODE:
                    raise
                raise ApprovalReviewUnavailable(failure_reason="deadline_elapsed") from None
        with kernel._dispatch_lock:
            owner = kernel._current_tasks.admit(
                execution_id=execution_id, command_id=execution_id,
                admission=RuntimeValueRef("approval-review", request),
            )
            token = owner.claim_attempt(expected=owner.snapshot().version, command_id="claim",
                attempt_id=request.step_id, kind=RuntimeAttemptKind.MODEL,
                request_ref=RuntimeDataRef("approval-review-request")).attempt
            kernel._admitted_routes[execution_id] = tuple(route.items())
            kernel._admitted_provider_routes[execution_id] = registration, channel
            if snapshot is not None:
                kernel._admitted_furnace[execution_id] = kernel._owned_furnace[execution_id] = snapshot
            owner.mark_dispatched(expected=owner.snapshot().version, command_id="dispatch", token=token)

    def current():
        return (not cancelled.is_set() and is_current() is True
                and kernel.configuration.settings_store.load().default_approval_model_ref == model_ref)

    observation = None
    if record is not None:
        from .agent_runtime.timeline import ReviewObservation
        observation = ReviewObservation(attempt_id.removeprefix("attempt-"), record)

    def check_current():
        if time.monotonic() >= until or not current():
            raise ProviderExecutionError("llm.interactive.approval_review_unavailable",
                                         "The dedicated approval decision is no longer pending.")

    http_status = None
    wire_outcome = None

    def observe(kind, payload):
        nonlocal http_status, wire_outcome
        if kind == "model_response":
            status = payload.get("status_code")
            http_status = status if type(status) is int and 400 <= status <= 599 else None
            wire_outcome = payload.get("physical_outcome")
        if kind == "model_request" and payload.get("transport") != "furnace":
            check_current()
        if observation is not None:
            observation.wire(kind, payload)

    observe.furnace_check = check_current

    if observation is not None:
        observe.interactive_timing = True

    def settle(result, *, registered, resolving=False):
        output = (result.get("output") or result.get("late_output")) if registered else None
        record = owner.resolve_unknown if resolving else owner.accept_result
        record(command_id="resolution" if resolving else "result", token=token,
            outcome=(RuntimeAttemptStatus.NOT_EXECUTED if not registered else
                     RuntimeAttemptStatus.COMPLETED if output is not None else RuntimeAttemptStatus.FAILED),
            result_ref=RuntimeDataRef("approval-review-result"), usage_ref=RuntimeDataRef("approval-review-usage"))
        if not resolving:
            owner.request_terminal(expected=owner.snapshot().version, command_id="terminal",
                                   terminal_ref=RuntimeDataRef("approval-review-terminal"))
        if registered:
            provider.consume_terminal(owner, token)
        provider.release_session(owner)
        owner.retire(expected=owner.snapshot().version, command_id="retire")
        kernel.retire_current_task(execution_id, owner)
        if resolving:
            kernel._release_furnace_snapshot(execution_id)
        kernel._current_tasks.forget_retired(owner)
        if observation is not None:
            # The outcome is already owned/settled; a ledger failure cannot
            # change the reviewer decision or authorize a repeat.
            try:
                observation.finish(output)
            except Exception:
                pass
        return output

    def unsettled(signal=None, *, timed_out=False):
        failure_reason = "deadline_outcome_unknown" if timed_out else "outcome_unknown"
        owner.accept_result(command_id="result", token=token, outcome=RuntimeAttemptStatus.UNKNOWN,
            result_ref=RuntimeDataRef("approval-review-unknown"), usage_ref=RuntimeDataRef("approval-review-unknown-usage"))
        owner.request_terminal(expected=owner.snapshot().version, command_id="terminal",
                               terminal_ref=RuntimeDataRef("approval-review-unknown"))
        if observation is not None:
            try:
                observation.finish(None, uncertain=True)
            except Exception:
                pass

        def reconcile():
            with kernel._application_operation_scope():
                result = provider.wait(owner, token, timeout_seconds=0)
                if not result.get("physical_finished"):
                    return False
                settle(result, registered=True, resolving=True)
                return True

        if snapshot is not None:
            def reconcile_original(proof):
                if proof.get("physical_finished") is not True:
                    return False
                with kernel._application_operation_scope():
                    # Settle responsibility only; an expired approval never
                    # resumes with a model decision after it was abandoned.
                    settle({}, registered=True, resolving=True)
                    return True

            def abandon_delivery():
                kernel._release_furnace_snapshot(execution_id)
                return True

            kernel.responsibility_observer.watch_model(owner=owner, token=token, on_result=reconcile_original,
                                                      on_abandon=abandon_delivery)
            return _UnsettledReview(failure_reason)

        return _UnsettledReview(failure_reason, signal, reconcile)

    if time.monotonic() >= until:
        settle({}, registered=False)
        raise ApprovalReviewUnavailable(failure_reason="deadline_elapsed")
    rejected = False
    try:
        provider.submit(owner, token, request, wire_observer=observe)
    except Exception:
        try:
            outcome = provider.submission_outcome(owner, token)
        except Exception:
            raise unsettled() from None
        if outcome.state is CurrentProviderSubmissionState.NOT_REGISTERED:
            settle({}, registered=False)
            raise ApprovalReviewUnavailable(failure_reason="not_dispatched") from None
        if outcome.state is CurrentProviderSubmissionState.UNKNOWN:
            raise unsettled() from None
        rejected = True

    try:
        signal = provider.completion_signal(owner, token)
    except Exception:
        raise unsettled() from None
    timed_out = False
    while not rejected and not signal.done():
        remaining = until - time.monotonic()
        timed_out = remaining <= 0
        try:
            # Poll the issuing owner, not the default model setting for new calls.
            rejected = timed_out or cancelled.is_set() or is_current() is not True
        except Exception:
            # A failed owner check cannot orphan an already dispatched attempt.
            rejected = True
        if rejected:
            break
        try:
            signal.result(timeout=min(remaining, 0.2))
        except TimeoutError:
            continue
    # Signal delivery is not a license to use a result after the review window.
    timed_out = timed_out or (not rejected and time.monotonic() >= until)
    if rejected or timed_out:
        owner.request_cancel(command_id="cancel", reason_ref=RuntimeDataRef("approval-review-cancelled"))
        try:
            provider.cancel(owner, token)
            # After the decision cutoff, unconfirmed physical work can reconcile in the background.
            signal.result(timeout=0 if timed_out else _CANCEL_GRACE_SECONDS)
        except Exception:
            raise unsettled(signal, timed_out=timed_out) from None
    try:
        result = provider.wait(owner, token, timeout_seconds=0)
    except Exception:
        raise unsettled(signal, timed_out=timed_out) from None
    if not result.get("physical_finished") or result.get("outcome_unknown"):
        raise unsettled(signal, timed_out=timed_out)
    output = settle(result, registered=True)
    if timed_out or (not rejected and time.monotonic() >= until):
        raise ApprovalReviewUnavailable(failure_reason="deadline_elapsed")
    if rejected or not current():
        raise ApprovalReviewUnavailable()
    if output is None:
        error = result.get("error") or result.get("late_error")
        if snapshot is not None and type(error) is dict and error.get("code") == REVIEW_DEADLINE_CODE:
            raise ApprovalReviewUnavailable(failure_reason="deadline_elapsed")
        code = current_provider_failure_code(error)
        if code == "llm.provider_result_unknown" or wire_outcome == "unknown":
            raise ApprovalReviewUnavailable(failure_reason="outcome_unknown")
        if (code in {"llm.provider_execution_conflict", "llm.provider_response_cancelled", "llm.request_cancelled",
                     "llm.workbench.channels.revoked", "llm.workbench.channels.channel_revoked"}
                or wire_outcome == "cancelled"):
            raise ApprovalReviewUnavailable()
        if not (wire_outcome == "failed" or http_status or (code and code.startswith("llm.provider_"))):
            # Host or route rejection is not a supplier failure; never retry a revoked grant.
            raise ApprovalReviewUnavailable(failure_reason="not_dispatched")
        raise ApprovalReviewUnavailable(failure_reason="provider_failed", provider_code=code, http_status=http_status)
    # The owner accepted this exact physical attempt and rechecked the still-pending approval above.
    return _decode_decision(review, output, compact=True)
