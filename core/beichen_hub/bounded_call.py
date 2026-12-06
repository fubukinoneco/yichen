from __future__ import annotations

import asyncio
import queue
import threading
from concurrent.futures import Future, TimeoutError as FutureTimeoutError
from collections.abc import Callable
from typing import Any, TypeVar


_T = TypeVar("_T")


class BlockingCallBusy(RuntimeError):
    """Raised when a bounded non-core worker is still occupied."""


class BlockingCallFailed(RuntimeError):
    """Keeps BaseException raised by extension code out of the caller thread."""

    def __init__(self, exception_type: str) -> None:
        super().__init__(f"bounded blocking call raised {exception_type}")
        self.exception_type = exception_type


class _WorkItem:
    __slots__ = ("call", "future", "token")

    def __init__(
        self,
        *,
        call: Callable[[], Any],
        future: Future[Any],
        token: object,
    ) -> None:
        self.call = call
        self.future = future
        self.token = token


class BoundedBlockingCall:
    """A fixed, single-thread fault boundary for optional blocking work.

    A timed-out callable is not replaceable or killable in CPython. Instead of
    rotating executors and leaking threads, this boundary leaves its sole daemon
    worker attached to that call and rejects later calls until it really exits.
    """

    def __init__(self, name: str) -> None:
        if not name.strip():
            raise ValueError("bounded blocking call name cannot be empty")
        self._name = name
        self._queue: queue.Queue[_WorkItem] = queue.Queue(maxsize=1)
        self._lock = threading.Lock()
        self._worker: threading.Thread | None = None
        self._active_token: object | None = None
        self._abandoned = False
        self._timeouts = 0
        self._busy_rejections = 0
        self._late_completions = 0

    def call(
        self,
        function: Callable[..., _T],
        *args: Any,
        timeout: float,
        **kwargs: Any,
    ) -> _T:
        if timeout <= 0:
            raise ValueError("bounded blocking call timeout must be positive")
        future, token = self._submit(function, args, kwargs)
        try:
            return future.result(timeout=timeout)
        except FutureTimeoutError as exc:
            self._mark_timeout(token)
            raise TimeoutError(f"{self._name} exceeded its deadline") from exc
        except (KeyboardInterrupt, SystemExit, GeneratorExit) as exc:
            raise BlockingCallFailed(type(exc).__name__) from exc

    def submit(self, function: Callable[..., _T], *args: Any, **kwargs: Any) -> Future[_T]:
        """Start bounded work without blocking an RPC; the callable owns its deadline."""
        future, _ = self._submit(function, args, kwargs)
        return future

    async def call_async(
        self,
        function: Callable[..., _T],
        *args: Any,
        timeout: float,
        **kwargs: Any,
    ) -> _T:
        if timeout <= 0:
            raise ValueError("bounded blocking call timeout must be positive")
        future, token = self._submit(function, args, kwargs)
        try:
            deadline = asyncio.get_running_loop().time() + timeout
            while not future.done():
                remaining = deadline - asyncio.get_running_loop().time()
                if remaining <= 0:
                    self._mark_timeout(token)
                    raise TimeoutError(f"{self._name} exceeded its deadline")
                await asyncio.sleep(min(0.01, remaining))
            return future.result()
        except asyncio.CancelledError:
            self._mark_timeout(token)
            raise
        except (KeyboardInterrupt, SystemExit, GeneratorExit) as exc:
            raise BlockingCallFailed(type(exc).__name__) from exc

    def health(self) -> dict[str, object]:
        with self._lock:
            running = self._active_token is not None
            abandoned = running and self._abandoned
            return {
                "status": "abandoned" if abandoned else "busy" if running else "ready",
                "running": running,
                "abandoned_running": abandoned,
                "timeouts": self._timeouts,
                "busy_rejections": self._busy_rejections,
                "late_completions": self._late_completions,
                "worker_limit": 1,
                "worker_started": self._worker is not None,
                "worker_daemon": True,
            }

    def _submit(
        self,
        function: Callable[..., _T],
        args: tuple[Any, ...],
        kwargs: dict[str, Any],
    ) -> tuple[Future[_T], object]:
        if not callable(function):
            raise TypeError("bounded blocking call target must be callable")
        token = object()
        future: Future[_T] = Future()
        with self._lock:
            if self._active_token is not None:
                self._busy_rejections += 1
                raise BlockingCallBusy(f"{self._name} worker is still occupied")
            self._active_token = token
            self._abandoned = False
            if self._worker is None:
                self._worker = threading.Thread(
                    target=self._run,
                    name=f"beichen-bounded-{self._name}",
                    daemon=True,
                )
                self._worker.start()
            self._queue.put_nowait(
                _WorkItem(
                    call=lambda: function(*args, **kwargs),
                    future=future,
                    token=token,
                )
            )
        return future, token

    def _mark_timeout(self, token: object) -> None:
        with self._lock:
            if self._active_token is token:
                self._abandoned = True
                self._timeouts += 1

    def _run(self) -> None:
        while True:
            item = self._queue.get()
            try:
                try:
                    value = item.call()
                except BaseException as exc:
                    outcome: tuple[bool, Any] = (False, exc)
                else:
                    outcome = (True, value)

                with self._lock:
                    if self._active_token is item.token:
                        if self._abandoned:
                            self._late_completions += 1
                        self._active_token = None
                        self._abandoned = False

                succeeded, value = outcome
                if succeeded:
                    item.future.set_result(value)
                elif isinstance(value, Exception):
                    item.future.set_exception(value)
                else:
                    item.future.set_exception(BlockingCallFailed(type(value).__name__))
            finally:
                self._queue.task_done()
