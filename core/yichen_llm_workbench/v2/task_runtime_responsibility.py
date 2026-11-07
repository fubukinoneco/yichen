"""Observe already-dispatched unknown tool effects; never create successor work."""
from dataclasses import dataclass
import threading
import time

from .task_runtime_state import RuntimeAttemptKind, RuntimeAttemptStatus
from .task_runtime_tools import tool_outcome_is_resolved


@dataclass
class _Observation:
    owner: object
    token: object
    on_result: object
    due: float
    delay: float
    result: object = None


class CurrentResponsibilityObserver:
    def __init__(self, tools, *, initial_delay=0.1, maximum_delay=30.0,
                 query_timeout_ms=2000, monotonic=None):
        if initial_delay <= 0 or maximum_delay < initial_delay:
            raise ValueError("Observation backoff must be positive and bounded")
        self.tools = tools
        self.initial_delay, self.maximum_delay = initial_delay, maximum_delay
        self.query_timeout_ms = max(1, min(2000, query_timeout_ms))
        self._clock = monotonic or time.monotonic
        self._condition = threading.Condition()
        self._stop = threading.Event()
        self._pending = {}
        self.last_error = None
        self._worker = threading.Thread(target=self._run, name="current-responsibility-observer", daemon=True)
        self._worker.start()

    def watch(self, *, owner, token, on_result):
        if (token.kind is not RuntimeAttemptKind.TOOL
                or owner.attempt(token).status is not RuntimeAttemptStatus.UNKNOWN
                or not self.tools.owns_responsibility(owner=owner, token=token)):
            raise ValueError("Observation requires an existing unknown tool responsibility")
        if not callable(on_result):
            raise TypeError("Observation requires an accounting callback")
        key = (token.execution_id, token.attempt_id)
        with self._condition:
            if self._stop.is_set():
                return False
            existing = self._pending.get(key)
            if existing is not None:
                if existing.owner is not owner or existing.token != token:
                    raise ValueError("Observation cannot change attempt ownership")
                return False
            self._pending[key] = _Observation(owner, token, on_result,
                self._clock() + self.initial_delay, self.initial_delay)
            self._condition.notify()
            return True

    def _run(self):
        while not self._stop.is_set():
            with self._condition:
                while not self._pending and not self._stop.is_set():
                    self._condition.wait()
                if self._stop.is_set():
                    return
                key, item = min(self._pending.items(), key=lambda pair: pair[1].due)
                remaining = item.due - self._clock()
                if remaining > 0:
                    self._condition.wait(remaining)
                    continue
            accepted = False
            try:
                if item.result is None:
                    result = self.tools.reconcile(owner=item.owner, token=item.token,
                        timeout_ms=self.query_timeout_ms, stop_event=self._stop)
                    outcome = result.outcome
                    if tool_outcome_is_resolved(outcome):
                        item.result = result
                if item.result is not None and not self._stop.is_set():
                    accepted = item.on_result(item.result) is True
            except Exception as error:
                # Physical evidence remains in the runtime until accounting ACK.
                self.last_error = type(error).__name__
            with self._condition:
                if accepted:
                    self._pending.pop(key, None)
                else:
                    item.delay = min(self.maximum_delay, item.delay * 2)
                    item.due = self._clock() + item.delay

    def stop(self):
        self._stop.set()
        with self._condition:
            self._condition.notify_all()

    def join(self, timeout=None):
        self._worker.join(timeout)
        return not self._worker.is_alive()
