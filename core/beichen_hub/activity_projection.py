from __future__ import annotations

import threading
from collections.abc import Callable, Iterable

from .contracts import HubRunPhase, HubRunStatus
from .run_repository import RunRecord
from .vision_observer import is_vision_observer_event

_PHASE_PRIORITY = {"tool": 0, "thinking": 1, "responding": 2, "queued": 3, "waiting": 4}


def activity_channels(records: Iterable[RunRecord]) -> list[dict[str, str]]:
    """Only coarse labels leave the producer; no message, actor, target or CoT."""
    channels: dict[str, str] = {}
    for record in records:
        state = record.state
        if state.status not in {
            HubRunStatus.QUEUED, HubRunStatus.RUNNING,
            HubRunStatus.WAITING_FOR_INPUT, HubRunStatus.WAITING_FOR_CONFIRMATION,
        }:
            continue
        event = record.root_event
        if is_vision_observer_event(event):
            continue
        target = event.reply_target
        adapter = event.source.adapter
        channel = "other"
        if adapter == "native_frontend" and event.source.instance_id == "native-default":
            if target is not None and target.adapter == adapter and target.instance_id == "native-default":
                channel = "native"
        elif adapter == "yichen_framework" and target is not None and target.adapter == adapter:
            transport = target.address.get("transport")
            if transport in {"personal", "server"}:
                channel = f"{transport}_framework"
        elif adapter == "napcat.qq.main":
            channel = "qq"
        if channel == "qq":
            phase = "thinking"
        elif state.status == HubRunStatus.QUEUED:
            phase = "queued"
        elif state.status in {HubRunStatus.WAITING_FOR_INPUT, HubRunStatus.WAITING_FOR_CONFIRMATION}:
            phase = "waiting"
        elif state.phase in {HubRunPhase.EXECUTING_TOOL, HubRunPhase.PROCESSING_TOOL_RESULT}:
            phase = "tool"
        elif state.phase in {HubRunPhase.FINALIZING, HubRunPhase.PERSISTING}:
            phase = "responding"
        else:
            phase = "thinking"
        prior = channels.get(channel)
        if prior is None or _PHASE_PRIORITY[phase] < _PHASE_PRIORITY[prior]:
            channels[channel] = phase
    return [{"channel": channel, "phase": channels[channel]} for channel in sorted(channels)]


class CoalescedActivityPublisher:
    """One bounded dirty signal; host I/O never runs on a coordinator thread."""

    def __init__(self, snapshot: Callable[[], list[dict[str, str]]], send: Callable[[dict[str, object]], None]) -> None:
        self._snapshot = snapshot
        self._send = send
        self._condition = threading.Condition()
        self._dirty = True
        self._stopped = False
        self._thread: threading.Thread | None = None

    def notify(self, event: dict[str, object]) -> None:
        if event.get("event") not in {"run.activity_changed", "runtime.started", "runtime.stopped"}:
            return
        with self._condition:
            self._dirty = True
            self._condition.notify()

    def start(self) -> None:
        with self._condition:
            if self._thread is not None or self._stopped:
                return
            self._thread = threading.Thread(target=self._run, name="beichen-activity-projection", daemon=True)
            self._thread.start()

    def stop(self) -> None:
        with self._condition:
            self._stopped = True
            self._condition.notify_all()
        if self._thread is not None:
            self._thread.join(timeout=1)

    def _run(self) -> None:
        revision = 0
        previous: list[dict[str, str]] | None = None
        delivered = False
        while True:
            with self._condition:
                self._condition.wait_for(lambda: self._dirty or self._stopped)
                if self._stopped:
                    return
                self._dirty = False
            try:
                channels = self._snapshot()
                if channels != previous:
                    revision += 1
                    previous = channels
                    delivered = False
                if not delivered:
                    self._send({"revision": revision, "channels": channels})
                    delivered = True
            except Exception:
                with self._condition:
                    if self._stopped:
                        return
                    self._condition.wait(timeout=1)
                    self._dirty = True
