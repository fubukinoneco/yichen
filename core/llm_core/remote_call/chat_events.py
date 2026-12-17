"""Assemble OpenAI-shaped streams on the provider worker, not in a client."""

from __future__ import annotations

from collections import deque
from time import monotonic_ns

from core.design_preview import DesignPreviewStream
from core.openai_wire import ChatStream, InvalidStream, ResponsesStream, StreamCapacityExceeded
from core.shared.provider_observation import chat_items

from ..contracts import ErrorInfo
from .base import ProviderError, ProviderEvent, dynamic_http_timeout_seconds, is_native_chat_stream, private_design_preview_tools
from .http_transport import current_provider_cancellation_check


def chat_provider_items(data: dict) -> dict:
    return {**data, "provider_items": chat_items(data.get("text", ""), data.get("reasoning", ""))}


def _design_tools_on_wire(payload: dict, *, responses: bool) -> frozenset[str]:
    admitted = private_design_preview_tools()
    tools = payload.get("tools")
    if not admitted or payload.get("stream") is not True or type(tools) is not list:
        return frozenset()
    names = set()
    for tool in tools:
        if type(tool) is dict and tool.get("type") == "function":
            declaration = tool if responses else tool.get("function")
            if type(declaration) is dict and type(name := declaration.get("name")) is str and name in admitted:
                names.add(name)
    return frozenset(names)


def assembled_events(adapter, request, path, payload, normalize, *, responses=False, observe_commentary=False,
                     owner_stream_idle=False):
    pending = deque()
    assembly_type = ResponsesStream if responses else ChatStream
    if is_native_chat_stream():
        payload = {**payload, "stream": True}
        # The local preview observes one declared public body, never the
        # provider's reasoning, tool items or partial multi-item projection.
        preview_index = None
        preview_bytes = 0
        preview_frames = 0

        def public_delta(index: int, text: str) -> None:
            nonlocal preview_index, preview_bytes, preview_frames
            if preview_index is None:
                preview_index = index
            if index != preview_index or preview_bytes >= 64 * 1024 or preview_frames >= 4096:
                return
            try:
                size = len(text.encode("utf-8"))
            except UnicodeError:
                preview_bytes = 64 * 1024
                return
            preview_bytes += size
            if preview_bytes > 64 * 1024:
                return
            preview_frames += 1
            pending.append(ProviderEvent("delta", {"native_text": text}))

        assembly = assembly_type(emit_public_text=public_delta)
    else:
        design_tools = _design_tools_on_wire(payload, responses=responses)
        preview = (DesignPreviewStream(design_tools, lambda value: pending.append(ProviderEvent(
            "design_preview", {"design_preview": value}))) if design_tools else None)
        assembly = assembly_type(
            item_added=lambda index, data: pending.append(ProviderEvent("item_added", {"index": index, **data})),
            emit=lambda items: pending.append(ProviderEvent("delta", {"items": {str(i): dict(item) for i, item in items.items()}})),
            observe_tool_arguments=preview.feed if preview is not None else None,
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
