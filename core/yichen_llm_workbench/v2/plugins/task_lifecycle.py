"""A plugin plan captured by the authenticated component host, not Task JSON."""

from dataclasses import dataclass, field
from collections.abc import Callable
from queue import Empty, Full, Queue
from threading import Event, Lock, Thread
from time import monotonic

from .lifecycle import PluginTurnSnapshot, notice_metadata, project_material, vetoes


class TaskPluginNoticeQueue:
    """One bounded, non-authoritative worker for a native conversation owner."""

    def __init__(self):
        self._queue = Queue(maxsize=16)
        self._closed = Event()
        self._worker = None
        self._lock = Lock()

    def arm(self):
        with self._lock:
            if self._closed.is_set():
                return False
            if self._worker is None:
                self._worker = Thread(target=self._drain, name="workbench-plugin-notices", daemon=True)
                self._worker.start()
            return True

    def offer(self, deliver):
        try:
            if not self._closed.is_set() and self._worker is not None:
                self._queue.put_nowait((monotonic(), deliver))
        except Full:
            pass

    def _drain(self):
        while not self._closed.is_set():
            try:
                offered, deliver = self._queue.get(timeout=0.25)
            except Empty:
                continue
            try:
                if not self._closed.is_set() and monotonic() - offered < 3:
                    deliver()
            except Exception:
                # Observer failures cannot modify a Task result or receipt.
                pass
            finally:
                self._queue.task_done()

    def close(self):
        self._closed.set()
        while True:
            try:
                self._queue.get_nowait()
            except Empty:
                return
            self._queue.task_done()


@dataclass(frozen=True, slots=True)
class TrustedTaskPluginPlan:
    caller: object = field(repr=False)
    caller_key: str
    original: PluginTurnSnapshot = field(repr=False)
    live: Callable[[], PluginTurnSnapshot | None] = field(repr=False)
    offer: Callable[[Callable[[], None]], None] | None = field(default=None, repr=False)
    emit: Callable[[str, str, str, list], None] | None = field(default=None, repr=False)

    def validate(self, caller, request):
        if (caller != self.caller or request.caller_idempotency_key != self.caller_key
                or request.external_task_ref != self.caller_key):
            raise ValueError("plugin plan is not for this original submission")

    def current(self):
        try:
            return self.live()
        except (OSError, RuntimeError, ValueError):
            return None

    def project(self):
        return project_material(self.original, self.current())

    def veto(self, descriptor_ref):
        return vetoes(self.original, descriptor_ref)

    def notify(self, effect_id, phase, outcome, descriptor_ref=None):
        if self.offer is None or self.emit is None or not any(
            hook.phase == phase and hook.outcome in (None, outcome)
            for source in self.original.sources for hook in source.lifecycle
        ):
            return

        def deliver():
            notices = [{key: value for key, value in row.items() if key != "_activation"}
                       for row in notice_metadata(self.original, self.current(), phase=phase,
                                                  outcome=outcome, descriptor_ref=descriptor_ref)]
            if notices:
                self.emit(effect_id, phase, outcome, notices)
        self.offer(deliver)

