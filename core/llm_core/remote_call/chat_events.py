"""Assemble OpenAI-shaped streams on the provider worker, not in a client."""

from __future__ import annotations

from collections import deque
from time import monotonic_ns

from core.openai_wire import ChatStream, InvalidStream, ResponsesStream, StreamCapacityExceeded
from core.shared.provider_observation import chat_items

from ..contracts import ErrorInfo
from .base import ProviderError, ProviderEvent, dynamic_http_timeout_seconds
from .http_transport import current_provider_cancellation_check


def chat_provider_items(data: dict) -> dict:
    return {**data, "provider_items": chat_items(data.get("text", ""), data.get("reasoning", ""))}


def assembled_events(adapter, request, path, payload, normalize, *, responses=False, observe_commentary=False,
                     owner_stream_idle=False):
    pending = deque()
    assembly_type = ResponsesStream if responses else ChatStream
    assembly = assembly_type(
        item_added=lambda index, data: pending.append(ProviderEvent("item_added", {"index": index, **data})),
        emit=lambda items: pending.append(ProviderEvent("delta", {"items": {str(i): dict(item) for i, item in items.items()}})),
        **({"item_completed": lambda index, data: pending.append(ProviderEvent(
            "delta", {"completed_item": {"index": index, **data}}))} if responses and observe_commentary else {}),
    )
    timeout = dynamic_http_timeout_seconds(request, adapter.runtime.retry.timeout_seconds,
        hard_ceiling=adapter.runtime.retry.timeout_is_hard_ceiling,
        fixed_budget=adapter.runtime.retry.timeout_is_fixed_budget)
    started = monotonic_ns()
    options = {"stream_progress_ns": lambda: assembly.last_ns} if owner_stream_idle else {}
    try:
        with adapter.transport.bounded_event_body(path, json_body=payload, timeout_seconds=timeout, **options) as (body, exchange):
            for line in assembly.iter_lines(body):
                check = current_provider_cancellation_check()
                if check is not None and check():
                    return
                assembly.feed(line)
                while pending:
                    yield pending.popleft()
            result = assembly.finish()
            exchange.report(result.get("usage"))
    except (InvalidStream, UnicodeError, RecursionError) as exc:
        stage = "event_stream_capacity" if isinstance(exc, StreamCapacityExceeded) else "event_stream_shape"
        raise ProviderError(ErrorInfo(code="furnace.result_unknown", module="REMOTE",
            message="The provider stream did not establish a terminal result.",
            details={"diagnostic_response_stage": stage})) from None
    normalized = normalize(result)
    data = dict(normalized.data)
    data["provider_timings"] = assembly.timings(started, (monotonic_ns() - started) // 1_000_000)
    yield ProviderEvent("completed", data, normalized.artifacts, normalized.usage)
