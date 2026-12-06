from __future__ import annotations

import threading
from typing import Protocol

from ..bounded_call import BlockingCallBusy, BlockingCallFailed, BoundedBlockingCall
from ..contracts import (
    ContextFragment,
    ContextProviderObservation,
    ContextQuery,
    ContextRetrievalResult,
    SelectedContextFragment,
)


class ContextProvider(Protocol):
    @property
    def provider_id(self) -> str:
        ...

    def query(self, query: ContextQuery) -> list[ContextFragment]:
        ...


class ContextRetriever(Protocol):
    def retrieve(self, query: ContextQuery) -> ContextRetrievalResult:
        ...


class EmptyContextProvider:
    provider_id = "empty"

    def query(self, query: ContextQuery) -> list[ContextFragment]:
        del query
        return []


class CompositeContextProvider:
    def __init__(
        self,
        providers: tuple[ContextProvider, ...] = (),
        *,
        max_fragments: int = 20,
        max_characters: int = 32768,
        provider_timeout_seconds: float = 2.0,
    ) -> None:
        if max_fragments < 0 or max_characters < 0:
            raise ValueError("context limits cannot be negative")
        if provider_timeout_seconds <= 0:
            raise ValueError("context provider timeout must be positive")
        self._providers = providers or (EmptyContextProvider(),)
        self._max_fragments = max_fragments
        self._max_characters = max_characters
        self._provider_timeout_seconds = provider_timeout_seconds
        self._provider_calls = tuple(
            BoundedBlockingCall(f"context-{provider_order}")
            for provider_order, _ in enumerate(self._providers)
        )
        self._provider_ids = tuple(
            self._safe_provider_id(provider, provider_order)
            for provider_order, provider in enumerate(self._providers)
        )
        self._provider_failures: dict[str, str] = {}
        self._provider_health_lock = threading.Lock()

    @property
    def provider_ids(self) -> tuple[str, ...]:
        with self._provider_health_lock:
            return self._provider_ids

    def retrieve(self, query: ContextQuery) -> ContextRetrievalResult:
        candidates: list[tuple[int, int, ContextFragment]] = []
        provider_observations: list[ContextProviderObservation] = []
        for provider_order, provider in enumerate(self._providers):
            provider_id = self._provider_ids[provider_order]
            try:
                provider_id, fragments = self._provider_calls[provider_order].call(
                    self._query_provider,
                    provider,
                    query,
                    provider_id,
                    timeout=self._provider_timeout_seconds,
                )
            except _ContextProviderFailure as exc:
                provider_id = exc.provider_id
                failure = exc.exception_type
            except BlockingCallBusy:
                failure = "provider_worker_busy"
            except TimeoutError:
                failure = "provider_timeout"
            except BlockingCallFailed as exc:
                failure = exc.exception_type
            except Exception as exc:
                failure = type(exc).__name__
            else:
                with self._provider_health_lock:
                    old_provider_id = self._provider_ids[provider_order]
                    self._provider_ids = tuple(
                        provider_id if index == provider_order else value
                        for index, value in enumerate(self._provider_ids)
                    )
                    self._provider_failures.pop(old_provider_id, None)
                    self._provider_failures.pop(provider_id, None)
                for original_order, fragment in enumerate(fragments):
                    candidates.append((provider_order, original_order, fragment))
                provider_observations.append(
                    ContextProviderObservation(
                        provider_order=provider_order,
                        provider_id=provider_id,
                        status="ready",
                    )
                )
                continue

            # Context is supplementary. Each provider owns one non-rotating
            # worker slot, so a corrupt or permanently blocked provider cannot
            # hold the conversation worker or cause unbounded thread turnover.
            with self._provider_health_lock:
                self._provider_ids = tuple(
                    provider_id if index == provider_order else value
                    for index, value in enumerate(self._provider_ids)
                )
                self._provider_failures[provider_id] = failure
            provider_observations.append(
                ContextProviderObservation(
                    provider_order=provider_order,
                    provider_id=provider_id,
                    status="degraded",
                    failure_code=failure,
                )
            )

        candidates.sort(
            key=lambda item: (
                -item[2].priority,
                -item[2].relevance,
                item[0],
                item[1],
                item[2].fragment_id,
            )
        )
        selected: list[SelectedContextFragment] = []
        used_characters = 0
        fragment_limit_reached = False
        character_limit_reached = False
        for provider_order, original_order, fragment in candidates:
            if len(selected) >= self._max_fragments:
                fragment_limit_reached = True
                break
            remaining = self._max_characters - used_characters
            if remaining <= 0:
                character_limit_reached = True
                break

            content = fragment.content
            if len(content) > remaining:
                character_limit_reached = True
                continue
            selected.append(
                SelectedContextFragment(
                    fragment=fragment,
                    provider_order=provider_order,
                    original_order=original_order,
                    truncated=False,
                )
            )
            used_characters += len(content)

        return ContextRetrievalResult(
            query=query,
            providers=provider_observations,
            selected=selected,
            omitted_count=max(0, len(candidates) - len(selected)),
            total_characters=used_characters,
            fragment_limit_reached=fragment_limit_reached,
            character_limit_reached=character_limit_reached,
        )

    def health(self) -> dict[str, object]:
        with self._provider_health_lock:
            failures = dict(sorted(self._provider_failures.items()))
        return {
            "status": "degraded" if failures else "ready",
            "provider_failures": failures,
            "fail_open_for_conversation": True,
        }

    @staticmethod
    def _query_provider(
        provider: ContextProvider,
        query: ContextQuery,
        fallback_provider_id: str,
    ) -> tuple[str, tuple[ContextFragment, ...]]:
        provider_id = fallback_provider_id
        try:
            raw_provider_id = getattr(provider, "provider_id", provider_id)
            if not isinstance(raw_provider_id, str) or not raw_provider_id:
                raise TypeError("context provider identifier is invalid")
            provider_id = raw_provider_id
            fragments = tuple(provider.query(query))
            if not all(isinstance(fragment, ContextFragment) for fragment in fragments):
                raise TypeError("context provider returned an invalid fragment")
            return provider_id, fragments
        except BaseException as exc:
            raise _ContextProviderFailure(provider_id, type(exc).__name__) from exc

    @staticmethod
    def _safe_provider_id(provider: ContextProvider, provider_order: int) -> str:
        fallback = f"provider:{provider_order}"
        try:
            value = getattr(provider, "provider_id", fallback)
        except BaseException:
            return fallback
        return value if isinstance(value, str) and value else fallback


class _ContextProviderFailure(RuntimeError):
    def __init__(self, provider_id: str, exception_type: str) -> None:
        super().__init__(f"context provider {provider_id} raised {exception_type}")
        self.provider_id = provider_id
        self.exception_type = exception_type
