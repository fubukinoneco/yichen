"""Run one safe slice of a turn at a time, without threads for parked turns."""

from __future__ import annotations

from collections import OrderedDict, deque
from collections.abc import Callable, Hashable
from concurrent.futures import Future, ThreadPoolExecutor
from contextvars import Context
from dataclasses import dataclass, field
from threading import Condition, RLock, Thread
from types import GeneratorType
from typing import Any


@dataclass(eq=False, slots=True)
class _Turn:
    run: Callable[..., Any]
    args: tuple[Any, ...]
    owner_key: Hashable
    serial_key: Hashable | None
    lane: TurnLane | None
    completion: Future = field(default_factory=Future)
    continuation: GeneratorType | None = None
    parked_on: Future | None = None


class TurnLane:
    """A concurrency lease, not a worker pool. Parking does not return a lease."""

    def __init__(self, scheduler: ReadyTurnScheduler, *, maximum_active: int,
                 owner_key: Callable[[Any], Hashable]) -> None:
        if type(maximum_active) is not int or maximum_active < 1:
            raise ValueError("turn lane capacity must be positive")
        self._scheduler = scheduler
        self._maximum_active = maximum_active
        self._owner_key = owner_key
        self._pending: deque[_Turn] = deque()
        self._active = 0
        self._closed = False

    def submit(self, run, first_arg, *args) -> Future:
        return self._scheduler._submit(run, (first_arg, *args), self._owner_key(first_arg), None, self)

    def _promote_locked(self) -> None:
        while self._pending and self._active < self._maximum_active:
            self._active += 1
            self._scheduler._enqueue_locked(self._pending.popleft())

    def shutdown(self, *, wait: bool = True) -> None:
        with self._scheduler._changed:
            self._closed = True
            if wait:
                self._scheduler._changed.wait_for(lambda: not self._active and not self._pending)


class ReadyTurnScheduler:
    """One fair ready queue and a bounded pool for physically blocking tools.

    A turn yields a Future to park until a real event, or None to give other
    ready turns a chance. State-machine code never runs under the queue lock.
    A yielded Future carries no dispatch permission and is not consumed here.
    """

    def __init__(self, *, workers: int = 4, tool_workers: int = 16,
                 capacity: int = 4096) -> None:
        if any(type(value) is not int or value < 1 for value in (workers, tool_workers, capacity)):
            raise ValueError("scheduler capacities must be positive")
        lock = RLock()
        self._changed = Condition(lock)
        self._ready_changed = Condition(lock)
        self._ready: OrderedDict[Hashable, deque[_Turn]] = OrderedDict()
        self._turns: set[_Turn] = set()
        self._serial_keys: set[Hashable] = set()
        self._workers, self._capacity = workers, capacity
        self._tool_pending = 0
        self._accepting = self._effects_open = True
        self._stop_ready = False
        self._ready_threads: list[Thread] = []
        self._tools = ThreadPoolExecutor(max_workers=tool_workers, thread_name_prefix="llm-tool")

    def lane(self, *, maximum_active: int, owner_key: Callable[[Any], Hashable]) -> TurnLane:
        return TurnLane(self, maximum_active=maximum_active, owner_key=owner_key)

    def submit(self, run, *args, owner_key: Hashable, serial_key: Hashable | None = None) -> Future:
        return self._submit(run, args, owner_key, serial_key, None)

    def _submit(self, run, args, owner_key, serial_key, lane) -> Future:
        hash(owner_key)
        if serial_key is not None:
            hash(serial_key)
        turn = _Turn(run, args, owner_key, serial_key, lane)
        # Cancellation must run through the driver's attempt owner, not Future.cancel().
        turn.completion.set_running_or_notify_cancel()
        with self._changed:
            if not self._accepting or lane is not None and lane._closed:
                raise RuntimeError("turn scheduler is not accepting work")
            if len(self._turns) >= self._capacity:
                raise RuntimeError("turn scheduler capacity is exhausted")
            if serial_key is not None and serial_key in self._serial_keys:
                raise RuntimeError("turn already active for this agent")
            self._start_ready_locked()
            self._turns.add(turn)
            if serial_key is not None:
                self._serial_keys.add(serial_key)
            if lane is None:
                self._enqueue_locked(turn)
            else:
                lane._pending.append(turn)
                lane._promote_locked()
        return turn.completion

    def run_tool(self, run, *args, **kwargs) -> Future:
        """Run an already authorized synchronous effect adapter off the ready pool."""
        admitted = False

        def execute():
            # ThreadPoolExecutor can queue a callback before thread startup fails.
            with self._changed:
                if not admitted:
                    return None
            return run(*args, **kwargs)

        with self._changed:
            if not self._effects_open or self._tool_pending >= self._capacity:
                raise RuntimeError("physical tool capacity is unavailable")
            self._tool_pending += 1
            try:
                future = self._tools.submit(execute)
            except BaseException:
                self._tool_pending -= 1
                raise
            admitted = True
        future.add_done_callback(self._tool_finished)
        return future

    def _tool_finished(self, _future: Future) -> None:
        with self._changed:
            self._tool_pending -= 1

    def _enqueue_locked(self, turn: _Turn) -> None:
        self._ready.setdefault(turn.owner_key, deque()).append(turn)
        self._ready_changed.notify()

    def _start_ready_locked(self) -> None:
        if self._ready_threads:
            return
        try:
            for index in range(self._workers):
                thread = Thread(target=Context().run, args=(self._work,),
                    name=f"llm-ready-{index}", daemon=True)
                thread.start()
                self._ready_threads.append(thread)
        except BaseException:
            # First admission is still unpublished; no rejected turn can run.
            self._accepting = False
            self._stop_ready = True
            self._ready_changed.notify_all()
            raise

    def _work(self) -> None:
        while True:
            with self._ready_changed:
                self._ready_changed.wait_for(lambda: self._ready or self._stop_ready)
                if self._stop_ready:
                    return
                owner_key, queue = self._ready.popitem(last=False)
                turn = queue.popleft()
                if queue:
                    self._ready[owner_key] = queue
            self._advance(turn)

    def _advance(self, turn: _Turn) -> None:
        try:
            if turn.continuation is None:
                result = turn.run(*turn.args)
                if not isinstance(result, GeneratorType):
                    self._complete(turn, result=result)
                    return
                turn.continuation = result
            parked_on = next(turn.continuation)
            if parked_on is not None and not isinstance(parked_on, Future):
                raise TypeError("a turn may only yield a Future or None")
        except StopIteration as finished:
            self._complete(turn, result=finished.value)
            return
        except BaseException as error:
            self._complete(turn, error=error)
            return
        with self._changed:
            turn.parked_on = parked_on
            if parked_on is None:
                self._enqueue_locked(turn)
        if parked_on is not None:
            parked_on.add_done_callback(lambda future: self._wake(turn, future))

    def _wake(self, turn: _Turn, future: Future) -> None:
        with self._changed:
            if turn.parked_on is not future:
                return
            turn.parked_on = None
            self._enqueue_locked(turn)

    def _complete(self, turn: _Turn, *, result=None, error=None) -> None:
        turn.continuation = None
        with self._changed:
            self._turns.remove(turn)
            if turn.serial_key is not None:
                self._serial_keys.remove(turn.serial_key)
            if turn.lane is not None:
                turn.lane._active -= 1
                turn.lane._promote_locked()
            self._changed.notify_all()
        if error is None:
            turn.completion.set_result(result)
        else:
            turn.completion.set_exception(error)

    def shutdown(self) -> None:
        """The owner stops accepting work and resolves in-flight effects first."""
        with self._changed:
            self._accepting = False
            self._changed.wait_for(lambda: not self._turns)
            self._effects_open = False
            self._stop_ready = True
            self._ready_changed.notify_all()
        for thread in self._ready_threads:
            thread.join()
        self._tools.shutdown(wait=True)
