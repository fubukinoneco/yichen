from __future__ import annotations

import threading
import time
import queue
from collections.abc import Callable
from dataclasses import dataclass

from .connectors.native import native_expression_reply_supported
from .contracts import HubResponse, HubResponseKind, ResponseTextItem
from .conversation_expression import native_expression_as_plain_text
from .prompting.ai_avatar import AiAvatarActionOutputFilter
from .run_repository import RunRecord, is_native_default_run


@dataclass(eq=False)
class _Waiter:
    key: tuple[str, str, str]
    barrier: int
    value: dict | None = None


class LiveConversationProjection:
    """Fresh publication only. Pending readers are the only ephemeral recipients."""

    def __init__(self, observer: Callable[[dict], None] | None = None) -> None:
        self._condition = threading.Condition()
        self._sequence = 0
        self._waiters: list[_Waiter] = []
        self._observer = observer
        self._outbound_sequences: dict[str, int] = {}

    def reserve_outbound(self, intent) -> None:
        if intent.connector_id not in {"native.interaction.main", "yichen.framework.main"}:
            return
        with self._condition:
            self._sequence += 1
            self._outbound_sequences[intent.intent_id] = self._sequence
            if len(self._outbound_sequences) > 128:
                del self._outbound_sequences[next(iter(self._outbound_sequences))]

    def settle_outbound(self, intent) -> None:
        with self._condition:
            sequence = self._outbound_sequences.pop(intent.intent_id, None)
        if sequence is None or intent.status.value != "acked":
            return
        target = intent.physical_target
        if intent.connector_id == "native.interaction.main":
            channel, conversation = "native", target.get("session_id")
        else:
            transport = target.get("transport")
            if transport not in {"personal", "server"}:
                return
            channel, conversation = f"{transport}_framework", target.get("conversation_id")
        workspace = target.get("workspace_id")
        if not isinstance(workspace, str) or not isinstance(conversation, str):
            return
        output_filter = AiAvatarActionOutputFilter(None, None)
        text = "".join(segment.value for segment in
                       (*output_filter.feed(intent.text), *output_filter.flush()) if segment.kind == "text")
        self.publish(channel, workspace, conversation, f"{intent.intent_id}:assistant", text,
                     "assistant", sequence=sequence)

    def barrier(self) -> int:
        with self._condition:
            return self._sequence

    def publish_response(self, record: RunRecord, response: HubResponse) -> None:
        if response.kind == HubResponseKind.ERROR:
            return
        target = response.reply_target
        source = record.root_event.source
        if target.adapter == "native_frontend" and is_native_default_run(record):
            scope = source.metadata.get("beichen_trusted_host_scope")
            if not isinstance(scope, dict):
                return
            workspace_id = scope.get("workspace_id")
            conversation_id = target.address.get("session_id")
            channel = "native"
        elif target.adapter == "yichen_framework" and source.adapter == "yichen_framework":
            transport = target.address.get("transport")
            if transport not in {"personal", "server"}:
                return
            workspace_id = target.address.get("workspace_id")
            conversation_id = target.address.get("conversation_id")
            channel = f"{transport}_framework"
        else:
            return
        if not isinstance(workspace_id, str) or not isinstance(conversation_id, str):
            return
        expressions = native_expression_reply_supported(record.root_event, target=target)
        raw_text = "\n".join(
            native_expression_as_plain_text(item.text) if expressions else item.text
            for item in response.items if isinstance(item, ResponseTextItem)
        )
        output_filter = AiAvatarActionOutputFilter(None, None)
        segments = (*output_filter.feed(raw_text), *output_filter.flush())
        text = "".join(segment.value for segment in segments if segment.kind == "text").strip()
        if not text:
            return
        self.publish(channel, workspace_id, conversation_id, response.response_id, text, "assistant")

    def publish(self, channel: str, workspace_id: str, conversation_id: str,
                message_id: str, text: str, role: str, author_id: str | None = None,
                *, sequence: int | None = None) -> None:
        if not text.strip():
            return
        with self._condition:
            if sequence is None:
                self._sequence += 1
                sequence = self._sequence
            event = {"sequence": sequence, "channel": channel,
                     "workspace_id": workspace_id, "conversation_id": conversation_id,
                     "message_id": message_id, "role": role,
                     "author_id": author_id or ("beichen" if role == "assistant" else conversation_id),
                     "text": text[:8192]}
            for waiter in self._waiters:
                if waiter.key == (channel, workspace_id, conversation_id) and sequence > waiter.barrier:
                    waiter.value = event
            self._condition.notify_all()
        if self._observer is not None:
            try:
                self._observer(event)
            except Exception:
                pass

    def poll(self, channel: str, workspace_id: str, conversation_id: str, epoch: str,
             timeout_seconds: float = 1) -> dict:
        with self._condition:
            waiter = _Waiter((channel, workspace_id, conversation_id), self._sequence)
            if len(self._waiters) >= 64:
                raise ValueError("framework.live_busy")
            self._waiters.append(waiter)
            self._condition.notify_all()
            deadline = time.monotonic() + timeout_seconds
            try:
                while waiter.value is None:
                    remaining = deadline - time.monotonic()
                    if remaining <= 0:
                        break
                    self._condition.wait(remaining)
                return {"epoch": epoch, "event": waiter.value}
            finally:
                self._waiters.remove(waiter)


class LiveBodyPublisher:
    def __init__(self, send: Callable[[dict], None]) -> None:
        self._send = send
        self._queue: queue.Queue[dict | None] = queue.Queue(maxsize=128)
        self._started = False
        self._stopped = threading.Event()

    def enqueue(self, event: dict) -> None:
        if not self._started or self._stopped.is_set() or event["channel"] != "native":
            return
        try:
            self._queue.put_nowait(dict(event))
        except queue.Full:
            pass

    def start(self) -> None:
        if self._started:
            return
        self._started = True
        self._thread = threading.Thread(target=self._run, name="beichen-live-body", daemon=True)
        self._thread.start()

    def stop(self) -> None:
        self._stopped.set()
        try:
            self._queue.put_nowait(None)
        except queue.Full:
            pass
        if self._started:
            self._thread.join(timeout=1)

    def _run(self) -> None:
        while not self._stopped.is_set():
            event = self._queue.get()
            if event is None:
                return
            try:
                self._send(event)
            except Exception:
                # Display hints are not receipts. Never retry or persist a lost bubble.
                pass
