from __future__ import annotations

import threading
import time
from concurrent.futures import Future, TimeoutError as FutureTimeoutError
from contextlib import contextmanager
from typing import Callable, TypeVar


_T = TypeVar("_T")


class _ObservedContenderLock:
    """Signal the exact acquire boundary, then delegate to the real lock."""

    def __init__(self, gate: "PhaseGate", delegate: object) -> None:
        self._gate = gate
        self._delegate = delegate

    def acquire(self, *args: object, **kwargs: object):
        if getattr(self._gate._worker_role, "value", None) == "contender":
            self._gate._mark_contender_reached()
        return self._delegate.acquire(*args, **kwargs)

    def release(self) -> None:
        self._delegate.release()

    def __enter__(self):
        self.acquire()
        return self

    def __exit__(self, exc_type, exc_value, traceback) -> None:
        del exc_type, exc_value, traceback
        self.release()

    def __getattr__(self, attribute: str):
        return getattr(self._delegate, attribute)


class PhaseGate:
    """Test-only phase evidence for deterministic concurrency assertions."""

    def __init__(self, name: str) -> None:
        self.name = name
        self._condition = threading.Condition()
        self._entered = False
        self._entry_evidence: object | None = None
        self._contender_reached = False
        self._released = False
        self._worker_failures: dict[str, BaseException] = {}
        self._worker_role = threading.local()

    def run_worker(
        self,
        role: str,
        operation: Callable[..., _T],
        *args: object,
        **kwargs: object,
    ) -> _T:
        previous = getattr(self._worker_role, "value", None)
        self._worker_role.value = role
        try:
            return operation(*args, **kwargs)
        except BaseException as exc:
            with self._condition:
                self._worker_failures.setdefault(role, exc)
                self._condition.notify_all()
            raise
        finally:
            self._worker_role.value = previous

    def enter(self, evidence: object | None = None) -> None:
        with self._condition:
            if self._entered:
                raise AssertionError(f"{self.name} was entered more than once")
            self._entry_evidence = evidence
            self._entered = True
            self._condition.notify_all()

    def wait_until_entered(self, *, timeout: float) -> object | None:
        self._wait_for(lambda: self._entered, "entry", timeout)
        return self._entry_evidence

    def wait_for_release(self, *, timeout: float) -> None:
        self._wait_for(lambda: self._released, "release", timeout)

    def release(self) -> None:
        with self._condition:
            self._released = True
            self._condition.notify_all()

    def install_contender_lock_factory_observer(
        self,
        monkeypatch,
        owner: object,
        attribute: str,
        *,
        matches: Callable[..., bool],
    ) -> None:
        """Wrap only the contender's real lock returned by a product factory."""

        original_factory = getattr(owner, attribute)

        def observed_factory(*args: object, **kwargs: object):
            lock = original_factory(*args, **kwargs)
            if (
                getattr(self._worker_role, "value", None) == "contender"
                and matches(*args, **kwargs)
            ):
                return _ObservedContenderLock(self, lock)
            return lock

        monkeypatch.setattr(owner, attribute, observed_factory)

    def install_contender_lock_observer(
        self,
        monkeypatch,
        owner: object,
        attribute: str,
    ) -> None:
        """Observe contender acquisition of one already-created product lock."""

        monkeypatch.setattr(
            owner,
            attribute,
            _ObservedContenderLock(self, getattr(owner, attribute)),
        )

    def install_contender_context_observer(
        self,
        monkeypatch,
        owner: object,
        attribute: str,
    ) -> None:
        original_context = getattr(owner, attribute)

        @contextmanager
        def observed_context(*args: object, **kwargs: object):
            if getattr(self._worker_role, "value", None) == "contender":
                with self._condition:
                    self._contender_reached = True
                    self._condition.notify_all()
            with original_context(*args, **kwargs) as value:
                yield value

        monkeypatch.setattr(owner, attribute, observed_context)

    def install_contender_context_type_observer(
        self,
        monkeypatch,
        context_type: type,
        *,
        matches: Callable[[object], bool],
    ) -> None:
        original_enter = context_type.__enter__

        def observed_enter(context):
            if (
                getattr(self._worker_role, "value", None) == "contender"
                and matches(context)
            ):
                with self._condition:
                    self._contender_reached = True
                    self._condition.notify_all()
            return original_enter(context)

        monkeypatch.setattr(context_type, "__enter__", observed_enter)

    def assert_contender_waiting(
        self,
        future: Future[object],
        *,
        timeout: float,
    ) -> None:
        self._wait_for(
            lambda: self._contender_reached,
            "contender lock boundary",
            timeout,
        )
        if future.done():
            result = self.join(future, timeout=0)
            raise AssertionError(
                f"{self.name} contender completed before release: {result!r}"
            )

    def _mark_contender_reached(self) -> None:
        with self._condition:
            self._contender_reached = True
            self._condition.notify_all()

    def join(self, future: Future[_T], *, timeout: float) -> _T:
        try:
            return future.result(timeout=timeout)
        except FutureTimeoutError as exc:
            failures = self._failure_summary()
            raise AssertionError(
                f"{self.name} worker did not join within {timeout}s{failures}"
            ) from exc

    def _wait_for(
        self,
        predicate: Callable[[], bool],
        phase: str,
        timeout: float,
    ) -> None:
        deadline = time.monotonic() + timeout
        with self._condition:
            while not predicate():
                if self._worker_failures:
                    role, failure = next(iter(self._worker_failures.items()))
                    raise AssertionError(
                        f"{self.name} worker {role!r} failed before {phase}"
                    ) from failure
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise AssertionError(
                        f"{self.name} did not reach {phase} within {timeout}s"
                    )
                self._condition.wait(timeout=remaining)

    def _failure_summary(self) -> str:
        with self._condition:
            if not self._worker_failures:
                return ""
            details = ", ".join(
                f"{role}={type(failure).__name__}: {failure}"
                for role, failure in self._worker_failures.items()
            )
        return f"; observed failures: {details}"
