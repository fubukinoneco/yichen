from __future__ import annotations

import concurrent.futures
import hashlib
import json
import math
import re
import threading
import time
import weakref
from collections.abc import Callable, Iterable
from dataclasses import dataclass
from typing import Any, Protocol
from urllib.parse import parse_qsl, urlencode, urlsplit, urlunsplit

import httpx

from core.web_search import (
    SearchProviderError,
    normalize_search_results,
    search_web,
)
from core.llm_core.channel_permit import ChannelPermitUnavailable
from .v2.shared_channel_state import SharedChannelStateError

from .contracts import (
    WebSearchBackend,
    WebSearchProvider,
    WebSearchRequest,
    WebSearchResult,
    WebSearchResultItem,
    WebSearchSafeSearch,
    WebSearchSettingsConfig,
    WebSearchTimeRange,
)


def _build_v2_web_search_service_broker():
    lock = threading.RLock()
    active = threading.local()
    claims: weakref.WeakKeyDictionary[object, weakref.ReferenceType] = (
        weakref.WeakKeyDictionary()
    )
    executions: weakref.WeakKeyDictionary[object, dict[object, tuple[object, ...]]] = (
        weakref.WeakKeyDictionary()
    )

    def claim(service: object, authority: object) -> None:
        from .v2.tools.web import _web_runtime_authority_can_claim_service

        if not _web_runtime_authority_can_claim_service(
            authority,
            service=service,
            kind="search",
        ):
            raise RuntimeError("llm.web_search.v2_owner_invalid")
        with lock:
            if service in claims:
                raise RuntimeError("llm.web_search.v2_owner_conflict")
            claims[service] = weakref.ref(authority)
            executions[service] = {}

    def call_allowed(service: object) -> bool:
        with lock:
            owner_ref = claims.get(service)
            if owner_ref is None:
                return True
            owner = owner_ref()
            return owner is not None and getattr(active, "call", None) == (
                service,
                owner,
            )

    def invoke(
        service: object,
        authority: object,
        backend: object,
        dispatch_capability: object,
        request: object,
        **kwargs,
    ):
        from .v2.tools.web import _web_runtime_authority_can_invoke_service

        with lock:
            owner_ref = claims.get(service)
            owner = owner_ref() if owner_ref is not None else None
            if (
                owner is not authority
                or getattr(active, "call", None) is not None
                or not _web_runtime_authority_can_invoke_service(
                    authority,
                    service=service,
                    backend=backend,
                    dispatch_capability=dispatch_capability,
                    kind="search",
                )
            ):
                raise RuntimeError("llm.web_search.v2_dispatch_unauthorized")
            active.call = (service, authority)
        try:
            return service.search(request, **kwargs)
        finally:
            del active.call

    def release(service: object, authority: object) -> None:
        service_lock = getattr(service, "_lock", None)
        if service_lock is None:
            raise RuntimeError("llm.web_search.v2_owner_release_invalid")
        with service_lock:
            if getattr(service, "_active_futures", None):
                raise RuntimeError("llm.web_search.v2_owner_release_busy")
            with lock:
                owner_ref = claims.get(service)
                owner = owner_ref() if owner_ref is not None else None
                if (
                    owner is not authority
                    or getattr(active, "call", None) is not None
                ):
                    raise RuntimeError("llm.web_search.v2_owner_release_invalid")
                pending = executions.get(service)
                if pending:
                    raise RuntimeError("llm.web_search.v2_owner_release_busy")
                claims.pop(service, None)
                executions.pop(service, None)

    def owner_is_releasable(service: object, authority: object) -> bool:
        """Prove an exact idle service claim without mutating broker state."""

        service_lock = getattr(service, "_lock", None)
        if service_lock is None:
            return False
        with service_lock:
            if getattr(service, "_active_futures", None):
                return False
            with lock:
                owner_ref = claims.get(service)
                owner = owner_ref() if owner_ref is not None else None
                pending = executions.get(service)
                return bool(
                    owner is authority
                    and getattr(active, "call", None) is None
                    and isinstance(pending, dict)
                    and not pending
                )

    def register_execution(
        service: object,
        request: object,
        settings: object,
        cancelled: object,
        measurement_recorder: object,
    ) -> object | None:
        with lock:
            owner_ref = claims.get(service)
            if owner_ref is None:
                return None
            owner = owner_ref()
            if owner is None or getattr(active, "call", None) != (service, owner):
                raise RuntimeError("llm.web_search.v2_dispatch_unauthorized")
            pending = executions.get(service)
            if not isinstance(pending, dict):
                raise RuntimeError("llm.web_search.v2_dispatch_unauthorized")
            token = object()
            pending[token] = (request, settings, cancelled, measurement_recorder)
            return token

    def abandon_execution(service: object, token: object | None) -> None:
        if token is None:
            return
        with lock:
            pending = executions.get(service)
            if isinstance(pending, dict):
                pending.pop(token, None)

    def exact_execution_guard(method):
        if (
            getattr(method, "__module__", None) != __name__
            or getattr(method, "__qualname__", None) != "WebSearchService._execute"
        ):
            raise RuntimeError("llm.web_search.v2_execution_guard_invalid")

        def guarded(
            service: object,
            token: object | None,
            request: object,
            settings: object,
            cancelled: object,
            measurement_recorder: object,
        ):
            if token is not None:
                with lock:
                    pending = executions.get(service)
                    expected = (
                        pending.pop(token, None)
                        if isinstance(pending, dict)
                        else None
                    )
                if (
                    type(expected) is not tuple
                    or len(expected) != 4
                    or any(
                        current is not frozen
                        for current, frozen in zip(
                            (request, settings, cancelled, measurement_recorder),
                            expected,
                            strict=True,
                        )
                    )
                ):
                    raise WebSearchError(
                        "llm.web_search.v2_dispatch_unauthorized"
                    )
            elif service in claims:
                raise WebSearchError("llm.web_search.v2_dispatch_unauthorized")
            return method(
                service,
                request,
                settings,
                cancelled,
                measurement_recorder,
            )

        return guarded

    return (
        claim,
        call_allowed,
        invoke,
        release,
        owner_is_releasable,
        register_execution,
        abandon_execution,
        exact_execution_guard,
    )


(
    _claim_v2_web_search_service,
    _v2_web_search_call_allowed,
    _invoke_v2_web_search_service,
    _release_v2_web_search_service,
    _v2_web_search_service_owner_is_releasable,
    _register_v2_web_search_execution,
    _abandon_v2_web_search_execution,
    _v2_web_search_execution_guard,
) = _build_v2_web_search_service_broker()
del _build_v2_web_search_service_broker


WEB_SEARCH_QUERY_CLUSTER_LIMIT = 32


class WebSearchDeclarationError(ValueError):
    """A safe field and reason for a rejected discovery declaration."""

    def __init__(self, field: str, reason: str, message: str) -> None:
        super().__init__(message)
        self.field = field
        self.reason = reason


@dataclass(frozen=True, slots=True)
class WebSearchResearchIntent:
    """Controller-declared unknowns for one discovery-only search operation."""

    purpose: str
    unknowns: tuple[str, ...]

    def __post_init__(self) -> None:
        if not self.purpose.strip() or len(self.purpose) > 2048:
            raise WebSearchDeclarationError(
                "intent.purpose", "invalid_purpose", "web search research purpose is invalid"
            )
        if not self.unknowns or len(self.unknowns) > 32:
            raise WebSearchDeclarationError(
                "intent.unknowns", "invalid_unknowns", "web search research unknowns are invalid"
            )
        if any(not item.strip() or len(item) > 1024 for item in self.unknowns):
            raise WebSearchDeclarationError(
                "intent.unknowns", "invalid_unknowns", "web search research unknown is invalid"
            )


class WebSearchMeasurementRecorder(Protocol):
    """B12 callback that durably brackets every physical provider request."""

    def begin_provider_call(self, provider_ref: str) -> str: ...

    def complete_provider_call(
        self,
        subcall_ref: str,
        *,
        elapsed_ms: int,
        success: bool,
        error_code: str | None,
    ) -> None: ...

    def begin_search_page_get(
        self,
        source_identity_ref: str,
        request_index: int,
    ) -> str: ...

    def begin_page_get(self, source_identity_ref: str, redirect_index: int) -> str: ...

    def complete_page_get(
        self,
        subcall_ref: str,
        *,
        elapsed_ms: int,
        success: bool,
        error_code: str | None,
        transfer_payload_bytes: int | None,
        decompressed_bytes: int | None,
    ) -> None: ...


@dataclass(frozen=True, slots=True)
class ValidatedWebSearchResearchDeclaration:
    """Canonical controller declaration validated before provider I/O."""

    query: str
    intent: WebSearchResearchIntent
    query_cluster: tuple[str, ...]
    prior_source_identity_refs: tuple[str, ...]


def validate_research_search_declaration(
    *,
    query: str,
    intent: WebSearchResearchIntent,
    query_cluster: tuple[str, ...],
    prior_source_identity_refs: tuple[str, ...] = (),
) -> ValidatedWebSearchResearchDeclaration:
    """Validate and canonicalize all research-only search relationships."""

    normalized_query = _normalized_research_query(query, field="query")
    if not 1 <= len(query_cluster) <= WEB_SEARCH_QUERY_CLUSTER_LIMIT:
        raise WebSearchDeclarationError(
            "query_cluster", "cluster_size_invalid", "web search query cluster is invalid"
        )
    normalized_items = tuple(
        _normalized_research_query(item, field="query_cluster") for item in query_cluster
    )
    if len(set(normalized_items)) != len(normalized_items):
        raise WebSearchDeclarationError(
            "query_cluster", "duplicate_normalized_query", "web search query cluster must be unique"
        )
    normalized_cluster = tuple(sorted(normalized_items))
    if normalized_query not in normalized_cluster:
        raise WebSearchDeclarationError(
            "query_cluster", "query_not_in_cluster", "search query is outside its declared query cluster"
        )

    normalized_unknowns = tuple(item.strip() for item in intent.unknowns)
    if len(set(normalized_unknowns)) != len(normalized_unknowns):
        raise WebSearchDeclarationError(
            "intent.unknowns", "duplicate_unknown", "web search research unknowns must be unique"
        )
    normalized_intent = WebSearchResearchIntent(
        purpose=intent.purpose.strip(),
        unknowns=normalized_unknowns,
    )

    if len(prior_source_identity_refs) > 512:
        raise WebSearchDeclarationError(
            "prior_source_identity_refs", "invalid_prior_sources", "too many prior source identities"
        )
    if any(
        not isinstance(item, str)
        or not item
        or item != item.strip()
        or len(item) > 192
        for item in prior_source_identity_refs
    ):
        raise WebSearchDeclarationError(
            "prior_source_identity_refs", "invalid_prior_sources", "prior source identity is invalid"
        )
    if len(set(prior_source_identity_refs)) != len(prior_source_identity_refs):
        raise WebSearchDeclarationError(
            "prior_source_identity_refs", "invalid_prior_sources", "prior source identities must be unique"
        )
    return ValidatedWebSearchResearchDeclaration(
        query=normalized_query,
        intent=normalized_intent,
        query_cluster=normalized_cluster,
        prior_source_identity_refs=tuple(sorted(prior_source_identity_refs)),
    )


def build_research_search_snapshot(
    search_result: dict[str, Any],
    *,
    intent: WebSearchResearchIntent,
    query_cluster: tuple[str, ...],
    prior_source_identity_refs: tuple[str, ...] = (),
) -> dict[str, Any]:
    """Add research audit facts without treating provider snippets as evidence."""

    declaration = validate_research_search_declaration(
        query=str(search_result.get("query", "")),
        intent=intent,
        query_cluster=query_cluster,
        prior_source_identity_refs=prior_source_identity_refs,
    )
    result_query = declaration.query
    normalized_cluster = declaration.query_cluster
    cluster_sha256 = hashlib.sha256(
        json.dumps(
            normalized_cluster,
            ensure_ascii=False,
            separators=(",", ":"),
        ).encode("utf-8")
    ).hexdigest()
    prior = set(declaration.prior_source_identity_refs)
    sources: list[dict[str, Any]] = []
    new_refs: list[str] = []
    duplicate_refs: list[str] = []
    seen: set[str] = set()
    for item in search_result.get("results", []):
        if not isinstance(item, dict) or not isinstance(item.get("url"), str):
            continue
        normalized_url = _normalize_research_source_url(item["url"])
        identity_sha256 = hashlib.sha256(normalized_url.encode("utf-8")).hexdigest()
        identity_ref = f"web-source:{identity_sha256}"
        duplicate = identity_ref in prior or identity_ref in seen
        seen.add(identity_ref)
        (duplicate_refs if duplicate else new_refs).append(identity_ref)
        sources.append(
            {
                "rank": item.get("rank"),
                "title": item.get("title"),
                "url": normalized_url,
                "snippet": item.get("snippet", ""),
                "published_at": item.get("published_at"),
                "source_identity_ref": identity_ref,
                "novelty": "duplicate_candidate" if duplicate else "new_candidate",
                "evidence_status": "discovery_only",
            }
        )
    return {
        "schema_version": "1.0",
        "kind": "web_search_snapshot",
        "evidence_status": "discovery_only",
        "search_snapshot_is_page_body": False,
        "intent": {
            "purpose": declaration.intent.purpose,
            "unknowns": list(declaration.intent.unknowns),
        },
        "query": result_query,
        "query_cluster": list(normalized_cluster),
        "query_cluster_ref": f"web-query-cluster:{cluster_sha256}",
        "backend": search_result.get("backend"),
        "provider": search_result.get("provider"),
        "retrieved_at_unix_ms": search_result.get("retrieved_at_unix_ms"),
        "truncated": bool(search_result.get("truncated")),
        "sources": sources,
        "novelty": {
            "new_source_identity_refs": new_refs,
            "duplicate_source_identity_refs": duplicate_refs,
            "new_source_count": len(new_refs),
            "duplicate_source_count": len(duplicate_refs),
            "zero_gain": not new_refs,
        },
    }


def _normalized_research_query(value: str, *, field: str) -> str:
    normalized = re.sub(r"\s+", " ", value).strip()
    if not normalized or len(normalized) > 512:
        raise WebSearchDeclarationError(field, "invalid_query_text", "research query is invalid")
    return normalized


def _normalize_research_source_url(value: str) -> str:
    parsed = urlsplit(value.strip())
    if (
        parsed.scheme.lower() not in {"http", "https"}
        or not parsed.hostname
        or parsed.username is not None
        or parsed.password is not None
    ):
        raise ValueError("search source URL is not public-web shaped")
    hostname = parsed.hostname.encode("idna").decode("ascii").lower()
    authority = parsed.netloc.rsplit("@", 1)[-1]
    if authority.endswith(":"):
        raise ValueError("search source URL port is empty")
    port = parsed.port
    if port == 0:
        raise ValueError("search source URL port is zero")
    default_port = 443 if parsed.scheme.lower() == "https" else 80
    display_host = f"[{hostname}]" if ":" in hostname else hostname
    netloc = (
        display_host
        if port in {None, default_port}
        else f"{display_host}:{port}"
    )
    query = urlencode(
        sorted(
            (key, item)
            for key, item in parse_qsl(parsed.query, keep_blank_values=True)
            if key.casefold() not in _TRACKING_QUERY_KEYS
            and not key.casefold().startswith("utm_")
        ),
        doseq=True,
    )
    return urlunsplit(
        (parsed.scheme.lower(), netloc, parsed.path or "/", query, "")
    )


MAX_SEARCH_CONCURRENT = 2
MAX_WEB_SEARCH_RETRY_AFTER_MS = 3_600_000
LOCAL_PROVIDER_COOLDOWN_SECONDS = 15 * 60
LOCAL_PROVIDER_TRANSIENT_COOLDOWN_SECONDS = 5
LOCAL_NO_API_MIN_INTERVAL_SECONDS = 2.0
_TRACKING_QUERY_KEYS = frozenset({"fbclid", "gclid", "mc_cid", "mc_eid", "ref_src"})

So360Runner = Callable[
    [str, str, str, str | None, int, float],
    list[dict[str, Any]],
]


class WebSearchError(RuntimeError):
    """Stable, secret-free failure returned by the workbench search service."""

    def __init__(self, code: str, *, retry_after_ms: int | None = None) -> None:
        if not isinstance(code, str) or re.fullmatch(
            r"llm\.web_search\.[a-z0-9_]{1,160}", code
        ) is None:
            raise ValueError("web search error code is invalid")
        super().__init__(code)
        if retry_after_ms is not None and (
            isinstance(retry_after_ms, bool)
            or not 1 <= retry_after_ms <= MAX_WEB_SEARCH_RETRY_AFTER_MS
        ):
            raise ValueError("web search retry_after_ms is outside the supported range")
        self.code = code
        self.retry_after_ms = retry_after_ms


class WebSearchService:
    """Bounded web search execution independent from model provider features."""

    def __init__(
        self,
        settings: WebSearchSettingsConfig,
        *,
        http_transport: httpx.BaseTransport | None = None,
        so360_runner: So360Runner | None = None,
        monotonic_clock: Callable[[], float] = time.monotonic,
        local_no_api_min_interval_seconds: float = (LOCAL_NO_API_MIN_INTERVAL_SECONDS),
        shared_search_configuration=None,
    ) -> None:
        if (
            isinstance(local_no_api_min_interval_seconds, bool)
            or not math.isfinite(local_no_api_min_interval_seconds)
            or not 0 <= local_no_api_min_interval_seconds <= 60
        ):
            raise ValueError(
                "local no-API search interval is outside the supported range"
            )
        self._settings = settings.model_copy(deep=True)
        self._shared_search_configuration = shared_search_configuration
        self._http_transport = http_transport
        self._so360_runner = so360_runner
        self._monotonic_clock = monotonic_clock
        self._local_no_api_min_interval_seconds = local_no_api_min_interval_seconds
        self._local_no_api_active = False
        self._local_no_api_next_start_at = 0.0
        self._provider_cooldowns: dict[
            WebSearchProvider,
            tuple[float, str],
        ] = {}
        self._lock = threading.RLock()
        self._local_no_api_condition = threading.Condition(self._lock)
        self._closed = False
        self._management_configuration_frozen = False
        self._capacity = threading.BoundedSemaphore(MAX_SEARCH_CONCURRENT)
        self._executor = concurrent.futures.ThreadPoolExecutor(
            max_workers=MAX_SEARCH_CONCURRENT,
            thread_name_prefix="yichen-web-search",
        )
        self._active_futures: set[concurrent.futures.Future[dict[str, Any]]] = set()

    def start(self) -> None:
        """Reopen an idle service after an application lifecycle stop."""

        with self._lock:
            if not self._closed:
                return
            if self._active_futures:
                raise WebSearchError("llm.web_search.busy")
            try:
                self._executor.shutdown(wait=True, cancel_futures=True)
                executor = concurrent.futures.ThreadPoolExecutor(
                    max_workers=MAX_SEARCH_CONCURRENT,
                    thread_name_prefix="yichen-web-search",
                )
            except Exception as error:
                raise WebSearchError("llm.web_search.unavailable") from error
            self._executor = executor
            self._capacity = threading.BoundedSemaphore(MAX_SEARCH_CONCURRENT)
            self._local_no_api_active = False
            self._closed = False

    def update_settings(self, settings: WebSearchSettingsConfig) -> None:
        validated = WebSearchSettingsConfig.model_validate(
            settings.model_dump(mode="json")
        )
        with self._lock:
            if self._closed:
                raise WebSearchError("llm.web_search.unavailable")
            if self._management_configuration_frozen:
                raise WebSearchError("llm.web_search.configuration_frozen")
            self._settings = validated

    def freeze_management_configuration(self) -> dict[str, Any]:
        """Freeze one secret-free provider/settings snapshot for v2 composition."""

        with self._lock:
            if self._closed:
                raise WebSearchError("llm.web_search.unavailable")
            self._management_configuration_frozen = True
            return self._management_configuration_facts_locked()

    def management_configuration_facts(self) -> dict[str, Any]:
        with self._lock:
            if not self._management_configuration_frozen or self._closed:
                raise WebSearchError("llm.web_search.configuration_unfrozen")
            return self._management_configuration_facts_locked()

    def _management_configuration_facts_locked(self) -> dict[str, Any]:
        settings = self._settings
        return {
            "schema_version": "1.0",
            "backend": settings.backend.value,
            "credential_configured": bool(settings.api_key),
            "default_limit": settings.default_limit,
            "default_region": settings.default_region,
            "default_safesearch": settings.default_safesearch.value,
            "default_time_range": (
                settings.default_time_range.value
                if settings.default_time_range is not None
                else None
            ),
            "request_timeout_seconds": settings.request_timeout_seconds,
            "local_no_api_min_interval_seconds": (
                self._local_no_api_min_interval_seconds
            ),
            "provider_slots": {
                "so360": self._so360_runner is not None,
            },
        }

    @property
    def management_ready(self) -> bool:
        with self._lock:
            return not self._closed

    def search(
        self,
        request: WebSearchRequest,
        *,
        cancelled: Any = None,
        execution_control: object | None = None,
        measurement_recorder: WebSearchMeasurementRecorder | None = None,
    ) -> dict[str, Any]:
        if not _v2_web_search_call_allowed(self):
            raise WebSearchError("llm.web_search.v2_gateway_required")
        control = _validated_v2_execution_control(execution_control)
        if control is not None:
            _raise_if_v2_execution_cancelled(control)
            cancelled = control.cancellation
        if _cancelled(cancelled):
            raise WebSearchError("llm.web_search.cancelled")
        with self._lock:
            if self._closed:
                raise WebSearchError("llm.web_search.unavailable")
            capacity = self._capacity
        if not capacity.acquire(blocking=False):
            raise WebSearchError("llm.web_search.busy")
        with self._lock:
            if self._closed or capacity is not self._capacity:
                capacity.release()
                raise WebSearchError("llm.web_search.unavailable")
            try:
                settings = self._settings.model_copy(deep=True)
                shared = self._shared_search_configuration
                if shared is not None:
                    # The service's frozen construction facts are not the refreshed execution budget.
                    settings = settings.model_copy(update={"request_timeout_seconds": shared.request_timeout_seconds()})
                if control is not None:
                    settings = settings.model_copy(
                        update={
                            "request_timeout_seconds": max(
                                0.001,
                                min(
                                    settings.request_timeout_seconds,
                                    control.remaining_timeout_ms() / 1_000,
                                ),
                            )
                        }
                    )
                execution_token = _register_v2_web_search_execution(
                    self,
                    request,
                    settings,
                    cancelled,
                    measurement_recorder,
                )
                future = self._executor.submit(
                    self._execute,
                    execution_token,
                    request,
                    settings,
                    cancelled,
                    measurement_recorder,
                )
            except Exception:
                _abandon_v2_web_search_execution(
                    self,
                    locals().get("execution_token"),
                )
                capacity.release()
                raise
            self._active_futures.add(future)
        future.add_done_callback(
            lambda completed, gate=capacity, token=execution_token: self._search_finished(
                completed,
                gate,
                token,
            )
        )
        cancellation_observed = False
        while True:
            cancellation_observed = bool(
                cancellation_observed
                or control is not None and control.is_cancelled()
                or _cancelled(cancelled)
            )
            try:
                result = future.result(timeout=0.05)
            except concurrent.futures.TimeoutError:
                continue
            except WebSearchError as error:
                if cancellation_observed or _cancelled(cancelled):
                    raise WebSearchError("llm.web_search.cancelled") from error
                raise
            except Exception as error:
                if cancellation_observed or _cancelled(cancelled):
                    raise WebSearchError("llm.web_search.cancelled") from error
                raise WebSearchError("llm.web_search.operation_failed") from error
            if (
                cancellation_observed
                or control is not None and control.is_cancelled()
                or _cancelled(cancelled)
            ):
                raise WebSearchError("llm.web_search.cancelled")
            return result

    def close(self) -> None:
        with self._lock:
            if self._closed:
                return
            self._closed = True
            self._local_no_api_condition.notify_all()
            executor = self._executor
        executor.shutdown(wait=False, cancel_futures=True)

    def _search_finished(
        self,
        future: concurrent.futures.Future[dict[str, Any]],
        capacity: threading.BoundedSemaphore,
        execution_token: object | None,
    ) -> None:
        with self._lock:
            self._active_futures.discard(future)
            self._local_no_api_condition.notify_all()
        # The guarded worker consumes this token on start.  A Future cancelled
        # while queued never enters that guard, so completion must also abandon
        # the same token.  This is intentionally idempotent.
        _abandon_v2_web_search_execution(self, execution_token)
        capacity.release()

    @_v2_web_search_execution_guard
    def _execute(
        self,
        request: WebSearchRequest,
        settings: WebSearchSettingsConfig,
        cancelled: Any,
        measurement_recorder: WebSearchMeasurementRecorder | None,
    ) -> dict[str, Any]:
        shared = self._shared_search_configuration
        if shared is not None:
            started = self._monotonic_clock()
            try:
                with shared.execution_permit(cancelled=lambda: _cancelled(cancelled),
                                             timeout_seconds=settings.request_timeout_seconds) as registration:
                    remaining = settings.request_timeout_seconds - (self._monotonic_clock() - started)
                    if remaining <= 0:
                        raise WebSearchError("llm.web_search.timeout")
                    current = shared.service_settings(registration)
                    settings = current.model_copy(update={
                        "request_timeout_seconds": min(remaining, current.request_timeout_seconds),
                    })
                    return self._execute_registered(request, settings, cancelled, measurement_recorder)
            except ChannelPermitUnavailable as error:
                _raise_if_cancelled(cancelled)
                raise WebSearchError("llm.web_search.timeout") from error
            except SharedChannelStateError as error:
                _raise_if_cancelled(cancelled)
                raise WebSearchError(error.code) from error
        return self._execute_registered(request, settings, cancelled, measurement_recorder)

    def _execute_registered(self, request, settings, cancelled, measurement_recorder):
        _raise_if_cancelled(cancelled)
        limit = request.limit or settings.default_limit
        region = request.region or settings.default_region
        safesearch = request.safesearch or settings.default_safesearch
        time_range = (
            request.time_range
            if request.time_range is not None
            else settings.default_time_range
        )
        if settings.backend is WebSearchBackend.LOCAL_NO_API:
            local_deadline = self._acquire_local_no_api_slot(
                settings.request_timeout_seconds,
                cancelled,
            )
            try:
                remaining = local_deadline - self._monotonic_clock()
                if remaining <= 0:
                    raise WebSearchError("llm.web_search.timeout")
                rows, upstream_truncated, provider = self._search_local_no_api(
                    request.query,
                    limit,
                    region,
                    safesearch,
                    time_range,
                    remaining,
                    cancelled,
                    measurement_recorder,
                )
            finally:
                self._release_local_no_api_slot()
        elif settings.backend is WebSearchBackend.DEEPSEEK_API:
            if not settings.api_key:
                raise WebSearchError("llm.web_search.api_key_missing")
            if len(request.query) > 128:
                raise WebSearchError("llm.web_search.query_too_long")
            subcall_ref = (
                measurement_recorder.begin_provider_call(
                    WebSearchProvider.DEEPSEEK_API.value
                )
                if measurement_recorder is not None
                else None
            )
            provider_started = self._monotonic_clock()
            try:
                rows, upstream_truncated = self._search_deepseek(
                    request.query,
                    limit,
                    region,
                    safesearch,
                    time_range,
                    settings,
                    cancelled,
                )
            except WebSearchError as error:
                if measurement_recorder is not None and subcall_ref is not None:
                    measurement_recorder.complete_provider_call(
                        subcall_ref,
                        elapsed_ms=_duration_ms(
                            provider_started,
                            self._monotonic_clock(),
                        ),
                        success=False,
                        error_code=error.code,
                    )
                raise
            except Exception:
                if measurement_recorder is not None and subcall_ref is not None:
                    measurement_recorder.complete_provider_call(
                        subcall_ref,
                        elapsed_ms=_duration_ms(
                            provider_started,
                            self._monotonic_clock(),
                        ),
                        success=False,
                        error_code="llm.web_search.operation_failed",
                    )
                raise
            if measurement_recorder is not None and subcall_ref is not None:
                measurement_recorder.complete_provider_call(
                    subcall_ref,
                    elapsed_ms=_duration_ms(
                        provider_started,
                        self._monotonic_clock(),
                    ),
                    success=True,
                    error_code=None,
                )
            provider = WebSearchProvider.DEEPSEEK_API
        else:  # pragma: no cover - closed by the configuration contract
            raise WebSearchError("llm.web_search.backend_unsupported")
        results, normalization_truncated = _normalize_results(rows, limit)
        value = WebSearchResult(
            backend=settings.backend,
            provider=provider,
            query=request.query,
            results=results,
            retrieved_at_unix_ms=int(time.time() * 1000),
            truncated=upstream_truncated or normalization_truncated,
        )
        return value.model_dump(mode="json")

    def _acquire_local_no_api_slot(
        self,
        timeout_seconds: float,
        cancelled: Any,
    ) -> float:
        deadline = self._monotonic_clock() + timeout_seconds
        with self._local_no_api_condition:
            while True:
                _raise_if_cancelled(cancelled)
                if self._closed:
                    raise WebSearchError("llm.web_search.unavailable")
                now = self._monotonic_clock()
                remaining = deadline - now
                if remaining <= 0:
                    raise WebSearchError("llm.web_search.timeout")
                interval_remaining = self._local_no_api_next_start_at - now
                if not self._local_no_api_active and interval_remaining <= 0:
                    self._local_no_api_active = True
                    return deadline
                wait_seconds = min(0.05, remaining)
                if not self._local_no_api_active:
                    wait_seconds = min(wait_seconds, max(interval_remaining, 0.001))
                self._local_no_api_condition.wait(timeout=wait_seconds)

    def _release_local_no_api_slot(self) -> None:
        with self._local_no_api_condition:
            self._local_no_api_active = False
            self._local_no_api_next_start_at = max(
                self._local_no_api_next_start_at,
                self._monotonic_clock() + self._local_no_api_min_interval_seconds,
            )
            self._local_no_api_condition.notify_all()

    def _search_local_no_api(
        self,
        query: str,
        limit: int,
        region: str,
        safesearch: WebSearchSafeSearch,
        time_range: WebSearchTimeRange | None,
        timeout_seconds: float,
        cancelled: Any,
        measurement_recorder: WebSearchMeasurementRecorder | None,
    ) -> tuple[list[dict[str, Any]], bool, WebSearchProvider]:
        _raise_if_cancelled(cancelled)
        provider = WebSearchProvider.SO360_HTML
        cooling_error = self._provider_cooling_error(provider)
        if cooling_error is not None:
            raise cooling_error
        subcall_ref = (
            measurement_recorder.begin_provider_call(provider.value)
            if measurement_recorder is not None else None
        )
        started = self._monotonic_clock()
        try:
            rows, truncated = self._search_so360(
                query, limit, region, safesearch, time_range,
                timeout_seconds, cancelled,
            )
        except WebSearchError as error:
            if measurement_recorder is not None and subcall_ref is not None:
                measurement_recorder.complete_provider_call(
                    subcall_ref,
                    elapsed_ms=_duration_ms(started, self._monotonic_clock()),
                    success=False,
                    error_code=error.code,
                )
            _raise_if_cancelled(cancelled)
            raise self._mark_provider_failed(provider, error) from None
        except Exception:
            if measurement_recorder is not None and subcall_ref is not None:
                measurement_recorder.complete_provider_call(
                    subcall_ref,
                    elapsed_ms=_duration_ms(started, self._monotonic_clock()),
                    success=False,
                    error_code="llm.web_search.operation_failed",
                )
            raise
        if measurement_recorder is not None and subcall_ref is not None:
            measurement_recorder.complete_provider_call(
                subcall_ref,
                elapsed_ms=_duration_ms(started, self._monotonic_clock()),
                success=True,
                error_code=None,
            )
        _raise_if_cancelled(cancelled)
        self._clear_provider_cooldown(provider)
        return rows, truncated, provider

    def _search_so360(
        self,
        query: str,
        limit: int,
        region: str,
        safesearch: WebSearchSafeSearch,
        time_range: WebSearchTimeRange | None,
        timeout_seconds: float,
        cancelled: Any,
    ) -> tuple[list[dict[str, Any]], bool]:
        _raise_if_cancelled(cancelled)
        requested = min(max(limit * 3, limit + 1), 21)
        try:
            if self._so360_runner is None:
                result = search_web(
                    WebSearchBackend.LOCAL_NO_API.value,
                    query,
                    limit=limit,
                    timeout_seconds=timeout_seconds,
                    transport=self._http_transport,
                    cancelled=cancelled,
                    monotonic_clock=self._monotonic_clock,
                )
                return result.results, result.truncated
            rows = self._so360_runner(
                query, region, safesearch.value,
                time_range.value if time_range is not None else None,
                requested, timeout_seconds,
            )
            _raise_if_cancelled(cancelled)
        except SearchProviderError as error:
            raise _provider_error(error) from None
        except WebSearchError:
            raise
        except httpx.TimeoutException:
            raise WebSearchError("llm.web_search.timeout") from None
        except Exception:
            raise WebSearchError("llm.web_search.upstream_unavailable") from None
        if not isinstance(rows, list):
            raise WebSearchError("llm.web_search.response_invalid")
        bounded = rows[:requested]
        return bounded, len(bounded) > limit

    def _provider_cooling_error(
        self,
        provider: WebSearchProvider,
    ) -> WebSearchError | None:
        now = self._monotonic_clock()
        with self._lock:
            cooldown = self._provider_cooldowns.get(provider)
            if cooldown is None:
                return None
            deadline, code = cooldown
            if deadline > now:
                return WebSearchError(
                    code,
                    retry_after_ms=_bounded_retry_after_ms(deadline - now),
                )
            self._provider_cooldowns.pop(provider, None)
            return None

    def _mark_provider_failed(
        self,
        provider: WebSearchProvider,
        error: WebSearchError,
    ) -> WebSearchError:
        code = str(error)
        cooldown_seconds = (
            error.retry_after_ms / 1_000
            if error.retry_after_ms is not None
            else _local_provider_cooldown_seconds(code)
        )
        with self._lock:
            if cooldown_seconds <= 0:
                self._provider_cooldowns.pop(provider, None)
                return error
            self._provider_cooldowns[provider] = (
                self._monotonic_clock() + cooldown_seconds,
                code,
            )
        return WebSearchError(
            code,
            retry_after_ms=_bounded_retry_after_ms(cooldown_seconds),
        )

    def _clear_provider_cooldown(self, provider: WebSearchProvider) -> None:
        with self._lock:
            self._provider_cooldowns.pop(provider, None)

    def _search_deepseek(
        self,
        query: str,
        limit: int,
        _region: str,
        _safesearch: WebSearchSafeSearch,
        _time_range: WebSearchTimeRange | None,
        settings: WebSearchSettingsConfig,
        cancelled: Any,
    ) -> tuple[list[dict[str, Any]], bool]:
        try:
            result = search_web(
                WebSearchBackend.DEEPSEEK_API.value,
                query,
                limit=limit,
                api_key=settings.api_key,
                timeout_seconds=settings.request_timeout_seconds,
                transport=self._http_transport,
                cancelled=cancelled,
                monotonic_clock=self._monotonic_clock,
            )
        except SearchProviderError as error:
            raise _provider_error(error) from None
        return result.results, result.truncated


del _v2_web_search_execution_guard


def _provider_error(error: SearchProviderError) -> WebSearchError:
    return WebSearchError(
        f"llm.web_search.{error.code}",
        retry_after_ms=error.retry_after_ms,
    )


def _normalize_results(
    rows: Iterable[dict[str, Any]],
    limit: int,
) -> tuple[list[WebSearchResultItem], bool]:
    normalized, truncated = normalize_search_results(rows, limit)
    return [WebSearchResultItem.model_validate(row) for row in normalized], truncated


def _local_provider_cooldown_seconds(code: str) -> float:
    if code in {
        "llm.web_search.rate_limited",
        "llm.web_search.backend_unavailable",
    }:
        return float(LOCAL_PROVIDER_COOLDOWN_SECONDS)
    if code in {
        "llm.web_search.timeout",
        "llm.web_search.upstream_unavailable",
    }:
        return float(LOCAL_PROVIDER_TRANSIENT_COOLDOWN_SECONDS)
    return 0.0


def _bounded_retry_after_ms(seconds: float) -> int:
    return min(
        MAX_WEB_SEARCH_RETRY_AFTER_MS,
        max(1, math.ceil(seconds * 1_000)),
    )


def _duration_ms(started: float, completed: float) -> int:
    elapsed = max(0.0, completed - started)
    if not math.isfinite(elapsed):
        return 0
    return int(elapsed * 1000)


def _validated_v2_execution_control(value: object | None):
    if value is None:
        return None
    from .v2.tools.execution_context import ToolExecutionControl

    if type(value) is not ToolExecutionControl:
        raise WebSearchError("llm.web_search.v2_dispatch_unauthorized")
    return value


def _raise_if_v2_execution_cancelled(control: object) -> None:
    from .v2.tools.execution_context import ToolExecutionCancelled

    try:
        control.raise_if_cancelled()
    except ToolExecutionCancelled as error:
        raise WebSearchError("llm.web_search.cancelled") from error


def _cancelled(value: Any) -> bool:
    if value is None:
        return False
    is_set = getattr(value, "is_set", None)
    if callable(is_set):
        return bool(is_set())
    if callable(value):
        return bool(value())
    return bool(value)


def _raise_if_cancelled(value: Any) -> None:
    if _cancelled(value):
        raise WebSearchError("llm.web_search.cancelled")
