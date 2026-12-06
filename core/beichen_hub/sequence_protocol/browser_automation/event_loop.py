"""Invocation-scoped background event loops for Playwright objects."""

from __future__ import annotations

import asyncio
import threading
from typing import Any, Coroutine


class PlaywrightLoop:
    """Own one loop/thread for one protocol invocation's Playwright objects."""

    def __init__(self) -> None:
        self._loop: asyncio.AbstractEventLoop | None = None
        self._thread: threading.Thread | None = None
        self._lock = threading.Lock()

    def _run_loop(self) -> None:
        asyncio.set_event_loop(self._loop)
        if self._loop is not None:
            self._loop.run_forever()

    def ensure_running(self) -> None:
        with self._lock:
            if self._loop is not None and not self._loop.is_closed():
                return
            self._loop = asyncio.new_event_loop()
            self._thread = threading.Thread(target=self._run_loop, daemon=True)
            self._thread.start()

    def run_coro(self, coro: Coroutine[Any, Any, Any]) -> Any:
        self.ensure_running()
        loop = self._loop
        if loop is None:
            raise RuntimeError("Playwright event loop did not start.")
        return asyncio.run_coroutine_threadsafe(coro, loop).result()

    def stop(self) -> None:
        with self._lock:
            loop = self._loop
            thread = self._thread
            if loop is not None and not loop.is_closed():
                loop.call_soon_threadsafe(loop.stop)
                if thread is not None:
                    thread.join(timeout=5)
                loop.close()
            self._loop = None
            self._thread = None


_loops_lock = threading.RLock()
_playwright_loops: dict[str, PlaywrightLoop] = {}


def _loop_for_scope(scope: str) -> PlaywrightLoop:
    with _loops_lock:
        return _playwright_loops.setdefault(scope, PlaywrightLoop())


def run_async(scope: str, coro: Coroutine[Any, Any, Any]) -> Any:
    """Run a coroutine only on its protocol invocation's Playwright loop."""

    return _loop_for_scope(scope).run_coro(coro)


def stop_scope(scope: str) -> None:
    """Stop one invocation loop without touching another invocation."""

    with _loops_lock:
        loop = _playwright_loops.pop(scope, None)
    if loop is not None:
        loop.stop()


def active_scopes() -> frozenset[str]:
    """Diagnostic snapshot used by isolation tests and health checks."""

    with _loops_lock:
        return frozenset(_playwright_loops)
