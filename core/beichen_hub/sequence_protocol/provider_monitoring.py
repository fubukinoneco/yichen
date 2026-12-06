"""Map private transport facts to an original Sequence owner terminal."""
from __future__ import annotations

from typing import Literal

from core.shared.provider_observation import ModelRequestCollection

from .monitoring import AttemptError, AttemptFact, Outcome, RequestUsage


def project_provider_collection(
    collection: ModelRequestCollection, *, invocation_id: str, outcome: Outcome,
    phase: Literal["execution", "approval_review"] = "execution", elapsed_ms: int | None = None,
) -> AttemptFact:
    requests = tuple(RequestUsage(
        provider=fact.provider, request_id=fact.request_id, channel_ref=fact.channel_ref,
        model_ref=fact.model_ref, phase=phase, actual_input_tokens=fact.input_tokens,
        actual_output_tokens=fact.output_tokens, actual_total_tokens=fact.total_tokens,
    ) for fact in collection.requests)
    errors = tuple(AttemptError(error_id=fact.request_id,
        code=f"HTTP-{fact.http_status}" if fact.http_status is not None and fact.http_status >= 400
        else "MODEL-TRANSPORT-FAILED")
        for fact in collection.requests if fact.outcome == "failed")
    return AttemptFact(attempt_id=invocation_id, outcome=outcome, requests=requests, errors=errors[:8],
                       elapsed_ms=elapsed_ms)
