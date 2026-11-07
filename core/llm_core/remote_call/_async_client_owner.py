from __future__ import annotations

import asyncio
import threading
from concurrent.futures import Future
from typing import Awaitable, Callable, TypeVar

import httpx


_T = TypeVar("_T")


class ClientInitializationError(Exception):
    def __init__(self, error: Exception) -> None:
        super().__init__("HTTP client initialization failed")
        self.error = error


class AsyncClientOwner:
    """A generation's client and loop; its caller owns all request leases."""

    def __init__(self, factory: Callable[[], httpx.AsyncClient]) -> None:
        self._factory = factory
        self._lock = threading.Lock()
        self._ready = threading.Event()
        self._thread: threading.Thread | None = None
        self._loop: asyncio.AbstractEventLoop | None = None
        self._startup_error: BaseException | None = None
        self._client: httpx.AsyncClient | None = None
        self._initialization_error: Exception | None = None
        self._closed = False

    def run(
        self,
        operation: Callable[[httpx.AsyncClient], Awaitable[_T]],
        *,
        before_initialization: Callable[[], None],
    ) -> _T:
        try:
            self._ensure_started()
        except Exception as exc:
            raise ClientInitializationError(exc) from exc
        return self._submit(lambda: self._execute(operation, before_initialization))

    async def _execute(
        self,
        operation: Callable[[httpx.AsyncClient], Awaitable[_T]],
        before_initialization: Callable[[], None],
    ) -> _T:
        before_initialization()
        if self._initialization_error is not None:
            raise ClientInitializationError(self._initialization_error)
        if self._client is None:
            try:
                self._client = self._factory()
            except Exception as exc:
                self._initialization_error = exc
                raise ClientInitializationError(exc) from exc
        return await operation(self._client)

    def _ensure_started(self) -> None:
        with self._lock:
            if self._closed:
                raise RuntimeError("Async HTTP owner is closed")
            if self._thread is None:
                self._thread = threading.Thread(
                    target=self._run_loop, name="llm-http-owner", daemon=True
                )
                try:
                    self._thread.start()
                except BaseException:
                    self._thread = None
                    raise
        self._ready.wait()
        if self._startup_error is not None:
            raise self._startup_error

    def _run_loop(self) -> None:
        try:
            # Runner preserves the standard asyncio shutdown policy, but its
            # loop lives for the generation instead of a single exchange.
            with asyncio.Runner() as runner:
                self._loop = runner.get_loop()
                self._ready.set()
                self._loop.run_forever()
        except BaseException as exc:
            self._startup_error = exc
        finally:
            self._ready.set()

    def _submit(self, operation: Callable[[], Awaitable[_T]]) -> _T:
        if threading.current_thread() is self._thread:
            raise RuntimeError("Synchronous HTTP calls cannot reenter their owner loop")
        loop = self._loop
        if loop is None:
            raise RuntimeError("Async HTTP owner has no event loop")
        result: Future[_T] = Future()
        task: asyncio.Task[_T] | None = None

        def complete(done: asyncio.Task[_T]) -> None:
            try:
                result.set_result(done.result())
            except BaseException as exc:
                result.set_exception(exc)

        def start() -> None:
            nonlocal task
            try:
                task = loop.create_task(operation())
                task.add_done_callback(complete)
            except BaseException as exc:
                result.set_exception(exc)

        def cancel() -> None:
            if task is not None:
                task.cancel()

        # call_soon_threadsafe captures the submitting caller's ContextVars.
        loop.call_soon_threadsafe(start)
        try:
            return result.result()
        except BaseException:
            if not result.done():
                loop.call_soon_threadsafe(cancel)
                try:
                    result.result()
                except BaseException:
                    pass
            raise

    def close(self) -> None:
        if threading.current_thread() is self._thread:
            raise RuntimeError("Async HTTP owner cannot join its own thread")
        with self._lock:
            if self._closed:
                return
            self._closed = True
            thread = self._thread
        if thread is None:
            return
        self._ready.wait()
        loop = self._loop
        try:
            if loop is not None and thread.is_alive():
                self._submit(self._close_client)
        finally:
            if loop is not None and thread.is_alive():
                loop.call_soon_threadsafe(loop.stop)
            thread.join()

    async def _close_client(self) -> None:
        if self._client is not None:
            await self._client.aclose()
