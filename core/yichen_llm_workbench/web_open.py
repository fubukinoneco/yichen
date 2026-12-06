from __future__ import annotations

import base64
import email.utils
import hashlib
import http.client
import math
import multiprocessing
import socket
import ssl
import threading
import time
import urllib.robotparser
import weakref
import zlib
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from typing import Any, Protocol
from urllib.parse import urljoin

from core.browser_security.tls import create_public_https_context

from .web_policy import (
    DirectReadLimitation,
    DnsResolver,
    DnsResolverCallable,
    PublicWebTarget,
    WebFailureStage,
    WebOpenDisposition,
    WebOpenLimits,
    WebPolicyError,
    WebWorkerOutcomeUnknownError,
    classify_http_response,
    derive_same_origin_robots_target,
    normalize_public_url,
    resolve_public_target,
)
from .web_readers import (
    ManagedWebReaderPort,
    ParsedWebDocument,
    WebReaderRegistry,
    decode_http_preview,
)


def _build_v2_web_open_service_broker():
    lock = threading.RLock()
    active = threading.local()
    claims: weakref.WeakKeyDictionary[object, weakref.ReferenceType] = (
        weakref.WeakKeyDictionary()
    )
    active_calls: weakref.WeakKeyDictionary[object, int] = (
        weakref.WeakKeyDictionary()
    )

    def claim(service: object, authority: object) -> None:
        from .v2.tools.web import _web_runtime_authority_can_claim_service

        if not _web_runtime_authority_can_claim_service(
            authority,
            service=service,
            kind="open",
        ):
            raise RuntimeError("llm.web_open.v2_owner_invalid")
        with lock:
            if service in claims:
                raise RuntimeError("llm.web_open.v2_owner_conflict")
            claims[service] = weakref.ref(authority)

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
                or active_calls.get(service, 0) != 0
                or not _web_runtime_authority_can_invoke_service(
                    authority,
                    service=service,
                    backend=backend,
                    dispatch_capability=dispatch_capability,
                    kind="open",
                )
            ):
                raise RuntimeError("llm.web_open.v2_dispatch_unauthorized")
            active.call = (service, authority)
            active_calls[service] = 1
        try:
            return service.open(request, **kwargs)
        finally:
            with lock:
                active_calls.pop(service, None)
                del active.call

    def release(service: object, authority: object) -> None:
        with lock:
            owner_ref = claims.get(service)
            owner = owner_ref() if owner_ref is not None else None
            supervisor = getattr(service, "_supervisor", None)
            if (
                owner is not authority
                or getattr(active, "call", None) is not None
                or active_calls.get(service, 0) != 0
                or type(supervisor) is not ManagedProcessWebSupervisor
                or supervisor.active_worker_count != 0
            ):
                raise RuntimeError("llm.web_open.v2_owner_release_invalid")
            claims.pop(service, None)
            active_calls.pop(service, None)

    def owner_is_releasable(service: object, authority: object) -> bool:
        """Prove an exact idle service claim without mutating broker state."""

        with lock:
            owner_ref = claims.get(service)
            owner = owner_ref() if owner_ref is not None else None
            supervisor = getattr(service, "_supervisor", None)
            return bool(
                owner is authority
                and getattr(active, "call", None) is None
                and active_calls.get(service, 0) == 0
                and type(supervisor) is ManagedProcessWebSupervisor
                and supervisor.active_worker_count == 0
            )

    return claim, call_allowed, invoke, release, owner_is_releasable


(
    _claim_v2_web_open_service,
    _v2_web_open_call_allowed,
    _invoke_v2_web_open_service,
    _release_v2_web_open_service,
    _v2_web_open_service_owner_is_releasable,
) = _build_v2_web_open_service_broker()
del _build_v2_web_open_service_broker


WEB_OPEN_SCHEMA_VERSION = "1.0"
_REDIRECT_STATUSES = frozenset({301, 302, 303, 307, 308})
_ALLOWED_RESPONSE_HEADERS = frozenset(
    {"content-encoding", "content-length", "content-type", "location", "retry-after"}
)


@dataclass(frozen=True, slots=True)
class WebOpenRequest:
    url: str


class WebOpenMeasurementRecorder(Protocol):
    """B12 callback that durably brackets every redirect-chain GET."""

    def begin_dns_resolution(self, hostname: str, port: int) -> str: ...

    def begin_robots_policy(self, normalized_url: str) -> str: ...

    def complete_open_policy_call(
        self,
        subcall_ref: str,
        *,
        elapsed_ms: int,
        success: bool,
        error_code: str | None,
        transfer_payload_bytes: int | None = None,
        decompressed_bytes: int | None = None,
    ) -> None: ...

    def begin_page_get(
        self,
        source_identity_ref: str,
        *,
        redirect_index: int,
    ) -> str: ...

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
class WebFetchBudget:
    """Remaining chain payload budgets available to one HTTP response."""

    transfer_payload_bytes: int
    decompressed_bytes: int

    def __post_init__(self) -> None:
        if (
            isinstance(self.transfer_payload_bytes, bool)
            or isinstance(self.decompressed_bytes, bool)
            or self.transfer_payload_bytes <= 0
            or self.decompressed_bytes <= 0
        ):
            raise ValueError("web fetch remaining budgets must be positive")


@dataclass(frozen=True, slots=True)
class WebHttpResponse:
    status_code: int
    headers: Mapping[str, str]
    compressed_body: bytes
    decoded_body: bytes
    transfer_payload_bytes: int
    decompressed_bytes: int


@dataclass(frozen=True, slots=True)
class ManagedRobotsPolicyResult:
    """Typed result for one pinned robots GET executed by a managed worker."""

    allowed: bool
    transfer_payload_bytes: int
    decompressed_bytes: int

    def __post_init__(self) -> None:
        if (
            type(self.allowed) is not bool
            or isinstance(self.transfer_payload_bytes, bool)
            or isinstance(self.decompressed_bytes, bool)
            or self.transfer_payload_bytes < 0
            or self.decompressed_bytes < 0
        ):
            raise ValueError("managed robots measurement is invalid")


class PinnedWebTransport(Protocol):
    """Transport must connect to ``target.approved_ip``, never re-resolve host."""

    def fetch(
        self,
        target: PublicWebTarget,
        *,
        limits: WebOpenLimits,
        deadline: float,
        budget: WebFetchBudget,
    ) -> WebHttpResponse: ...


class RobotsPolicyPort(Protocol):
    bounded_execution: bool
    policy_ref: str

    def allowed_target(
        self,
        page_target: PublicWebTarget,
        robots_target: PublicWebTarget,
        *,
        deadline: float,
    ) -> ManagedRobotsPolicyResult: ...


class ManagedWebOperationSupervisor(Protocol):
    supervisor_ref: str

    def call(
        self,
        *,
        operation: str,
        component: object,
        arguments: tuple[object, ...],
        keywords: Mapping[str, object],
        deadline: float,
        timeout_stage: WebFailureStage,
        execution_control: object | None,
    ) -> object: ...


class ManagedProcessWebSupervisor:
    """One-operation workers that are forcibly reaped at the absolute deadline."""

    supervisor_ref = "workbench.web.process-supervisor.v1"
    _OPERATIONS = frozenset({"resolve", "robots_pinned", "fetch", "parse"})

    def __init__(self, *, teardown_grace_seconds: float = 0.25) -> None:
        if (
            isinstance(teardown_grace_seconds, bool)
            or not math.isfinite(teardown_grace_seconds)
            or not 0.05 <= teardown_grace_seconds <= 2.0
        ):
            raise ValueError("web worker teardown grace is invalid")
        self._context = multiprocessing.get_context("spawn")
        self._teardown_grace_seconds = teardown_grace_seconds
        self._active_processes: dict[int, multiprocessing.Process] = {}
        self._unreaped_tokens: set[int] = set()
        self._lock = threading.RLock()

    @property
    def active_worker_count(self) -> int:
        with self._lock:
            return len(self._active_processes)

    def reconcile_unreaped_workers(self) -> bool:
        """Boundedly settle only workers whose earlier reap proof was lost."""

        with self._lock:
            pending = tuple(
                (token, self._active_processes[token])
                for token in self._unreaped_tokens
                if token in self._active_processes
            )
        for token, process in pending:
            try:
                _reap_web_worker(process, self._teardown_grace_seconds)
            except WebWorkerOutcomeUnknownError:
                continue
            with self._lock:
                if self._active_processes.get(token) is process:
                    self._active_processes.pop(token, None)
                    self._unreaped_tokens.discard(token)
        return self.active_worker_count == 0

    def call(
        self,
        *,
        operation: str,
        component: object,
        arguments: tuple[object, ...],
        keywords: Mapping[str, object],
        deadline: float,
        timeout_stage: WebFailureStage,
        execution_control: object | None = None,
    ) -> object:
        if operation not in self._OPERATIONS:
            raise ValueError("unknown managed web operation")
        execution_control = _validated_v2_execution_control(execution_control)
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise _supervised_timeout(timeout_stage)
        receive_connection, send_connection = self._context.Pipe(duplex=False)
        process = self._context.Process(
            target=_managed_web_worker,
            args=(
                send_connection,
                operation,
                component,
                arguments,
                dict(keywords),
            ),
            name=f"yichen-web-{operation}",
            daemon=True,
        )
        started = False
        process_token: int | None = None
        try:
            try:
                process.start()
                started = True
                process_token = process.pid if process.pid is not None else id(process)
                with self._lock:
                    self._active_processes[process_token] = process
            except Exception as error:
                raise WebPolicyError(
                    "llm.web_open.worker_start_failed",
                    stage=timeout_stage,
                    disposition=WebOpenDisposition.UNSUPPORTED_MEDIA,
                ) from error
            finally:
                send_connection.close()
            while True:
                if execution_control is not None:
                    _raise_if_v2_execution_cancelled(
                        execution_control,
                        stage=timeout_stage,
                    )
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise _supervised_timeout(timeout_stage)
                if receive_connection.poll(min(0.05, remaining)):
                    break
            try:
                receipt = receive_connection.recv()
            except (EOFError, OSError) as error:
                raise WebPolicyError(
                    "llm.web_open.worker_result_missing",
                    stage=timeout_stage,
                    disposition=WebOpenDisposition.NETWORK_FAILED,
                    retryable=True,
                ) from error
            return _decode_worker_receipt(receipt, timeout_stage=timeout_stage)
        finally:
            cleanup_error: BaseException | None = None
            try:
                receive_connection.close()
            except BaseException as error:
                cleanup_error = error
            if started:
                assert process_token is not None
                try:
                    _reap_web_worker(process, self._teardown_grace_seconds)
                except BaseException as error:
                    cleanup_error = cleanup_error or error
                if cleanup_error is None:
                    with self._lock:
                        self._active_processes.pop(process_token, None)
                        self._unreaped_tokens.discard(process_token)
                else:
                    with self._lock:
                        self._unreaped_tokens.add(process_token)
            if cleanup_error is not None:
                if isinstance(cleanup_error, WebWorkerOutcomeUnknownError):
                    raise cleanup_error
                raise WebWorkerOutcomeUnknownError() from cleanup_error


def _managed_web_worker(
    connection: Any,
    operation: str,
    component: object,
    arguments: tuple[object, ...],
    keywords: dict[str, object],
) -> None:
    try:
        method_name = (
            "allowed_target" if operation == "robots_pinned" else operation
        )
        method = getattr(component, method_name, None)
        if not callable(method):
            connection.send({"kind": "component_unavailable"})
            return
        result = method(*arguments, **keywords)
        if operation == "resolve":
            result = tuple(result)
        connection.send({"kind": "ok", "result": result})
    except WebPolicyError as error:
        connection.send(
            {
                "kind": "policy_error",
                "code": error.code,
                "stage": error.stage.value,
                "disposition": error.disposition.value,
                "retryable": error.retryable,
                "retry_after_unix_ms": error.retry_after_unix_ms,
            }
        )
    except BaseException:
        connection.send({"kind": "component_failed"})
    finally:
        connection.close()


def _decode_worker_receipt(
    receipt: object,
    *,
    timeout_stage: WebFailureStage,
) -> object:
    if not isinstance(receipt, dict):
        raise WebPolicyError(
            "llm.web_open.worker_receipt_invalid",
            stage=timeout_stage,
            disposition=WebOpenDisposition.NETWORK_FAILED,
            retryable=True,
        )
    kind = receipt.get("kind")
    if kind == "ok" and set(receipt) == {"kind", "result"}:
        return receipt["result"]
    if kind == "policy_error":
        try:
            code = str(receipt["code"])
            if not code.startswith("llm.web_open.") or len(code) > 192:
                raise ValueError("invalid worker error code")
            raise WebPolicyError(
                code,
                stage=WebFailureStage(str(receipt["stage"])),
                disposition=WebOpenDisposition(str(receipt["disposition"])),
                retryable=receipt.get("retryable") is True,
                retry_after_unix_ms=(
                    receipt.get("retry_after_unix_ms")
                    if isinstance(receipt.get("retry_after_unix_ms"), int)
                    else None
                ),
            )
        except (KeyError, TypeError, ValueError) as error:
            raise WebPolicyError(
                "llm.web_open.worker_receipt_invalid",
                stage=timeout_stage,
                disposition=WebOpenDisposition.NETWORK_FAILED,
                retryable=True,
            ) from error
    code = (
        "llm.web_open.component_unavailable"
        if kind == "component_unavailable"
        else "llm.web_open.component_failed"
    )
    raise WebPolicyError(
        code,
        stage=timeout_stage,
        disposition=(
            WebOpenDisposition.UNSUPPORTED_MEDIA
            if kind == "component_unavailable"
            else WebOpenDisposition.NETWORK_FAILED
        ),
        retryable=kind != "component_unavailable",
    )


def _supervised_timeout(stage: WebFailureStage) -> WebPolicyError:
    return WebPolicyError(
        "llm.web_open.total_timeout",
        stage=stage,
        disposition=(
            WebOpenDisposition.CONTENT_INCOMPLETE
            if stage is WebFailureStage.PARSER
            else WebOpenDisposition.NETWORK_FAILED
        ),
        retryable=stage is not WebFailureStage.PARSER,
    )


def _reap_web_worker(
    process: multiprocessing.Process,
    grace_seconds: float,
) -> None:
    try:
        process.join(grace_seconds)
        if process.is_alive():
            process.terminate()
            process.join(grace_seconds)
        if process.is_alive():
            process.kill()
            process.join(grace_seconds)
        if process.is_alive():
            raise WebWorkerOutcomeUnknownError()
        process.close()
    except WebWorkerOutcomeUnknownError:
        raise
    except BaseException as error:
        raise WebWorkerOutcomeUnknownError() from error


@dataclass(frozen=True, slots=True)
class WebOpenResult:
    schema_version: str
    disposition: WebOpenDisposition
    requested_url_sha256: str
    final_url: str | None
    source_identity_ref: str | None
    http_status: int | None
    retrieved_at_unix_ms: int
    elapsed_ms: int
    redirect_count: int
    content_sha256: str | None
    raw_media_type: str | None
    normalized_media_type: str | None
    charset: str | None
    parser_ref: str | None
    parser_version: int | None
    title: str | None
    headings: tuple[str, ...]
    normalized_text: str
    raw_body: bytes
    transfer_payload_bytes: int
    decompressed_bytes: int
    redirect_body_bytes: int
    parser_input_bytes: int
    parser_input_truncated: bool
    body_coverage: float
    failure_stage: WebFailureStage | None
    failure_code: str | None
    retryable: bool
    retry_after_unix_ms: int | None
    direct_read_limitation: DirectReadLimitation | None
    direct_read_baseline: bool

    def canonical_payload(self) -> dict[str, object]:
        """Lossless artifact payload. Only B07 may derive smaller projections."""

        return {
            "schema_version": self.schema_version,
            "kind": "web_open_result",
            "disposition": self.disposition.value,
            "requested_url_sha256": self.requested_url_sha256,
            "final_url": self.final_url,
            "source_identity_ref": self.source_identity_ref,
            "http_status": self.http_status,
            "retrieved_at_unix_ms": self.retrieved_at_unix_ms,
            "elapsed_ms": self.elapsed_ms,
            "redirect_count": self.redirect_count,
            "content_sha256": self.content_sha256,
            "raw_media_type": self.raw_media_type,
            "normalized_media_type": self.normalized_media_type,
            "charset": self.charset,
            "parser_ref": self.parser_ref,
            "parser_version": self.parser_version,
            "title": self.title,
            "headings": list(self.headings),
            "normalized_text": self.normalized_text,
            "raw_body_base64": base64.b64encode(self.raw_body).decode("ascii"),
            "transfer_payload_bytes": self.transfer_payload_bytes,
            "decompressed_bytes": self.decompressed_bytes,
            "redirect_body_bytes": self.redirect_body_bytes,
            "parser_input_bytes": self.parser_input_bytes,
            "parser_input_truncated": self.parser_input_truncated,
            "body_coverage": self.body_coverage,
            "failure_stage": self.failure_stage.value if self.failure_stage else None,
            "failure_code": self.failure_code,
            "retryable": self.retryable,
            "retry_after_unix_ms": self.retry_after_unix_ms,
            "direct_read_limitation": (
                self.direct_read_limitation.value
                if self.direct_read_limitation
                else None
            ),
            "direct_read_baseline": self.direct_read_baseline,
        }

    def bounded_projection(self, *, max_bytes: int) -> dict[str, object]:
        if isinstance(max_bytes, bool) or max_bytes < 512:
            raise ValueError("web.open model projection budget is too small")
        fixed = {
            "kind": "web_open_projection",
            "disposition": self.disposition.value,
            "final_url": self.final_url,
            "source_identity_ref": self.source_identity_ref,
            "content_sha256": self.content_sha256,
            "title": self.title,
            "parser_ref": self.parser_ref,
            "parser_version": self.parser_version,
            "body_coverage": self.body_coverage,
            "failure_stage": self.failure_stage.value if self.failure_stage else None,
            "failure_code": self.failure_code,
            "direct_read_limitation": (
                self.direct_read_limitation.value
                if self.direct_read_limitation
                else None
            ),
            "direct_read_baseline": self.direct_read_baseline,
        }
        # ASCII JSON expansion can be up to six bytes per source character.
        excerpt_limit = max(0, (max_bytes - 2048) // 6)
        fixed["body_excerpt"] = self.normalized_text[:excerpt_limit]
        fixed["body_truncated"] = len(self.normalized_text) > excerpt_limit
        return fixed


class _PinnedHTTPConnection(http.client.HTTPConnection):
    def __init__(self, target: PublicWebTarget, timeout: float) -> None:
        super().__init__(target.hostname, target.port, timeout=timeout)
        self._approved_ip = target.approved_ip

    def connect(self) -> None:
        self.sock = socket.create_connection(
            (self._approved_ip, self.port),
            self.timeout,
            self.source_address,
        )


class _PinnedHTTPSConnection(http.client.HTTPSConnection):
    def __init__(
        self,
        target: PublicWebTarget,
        timeout: float,
        context: ssl.SSLContext,
    ) -> None:
        super().__init__(
            target.hostname,
            target.port,
            timeout=timeout,
            context=context,
        )
        self._approved_ip = target.approved_ip

    def connect(self) -> None:
        raw_socket = socket.create_connection(
            (self._approved_ip, self.port),
            self.timeout,
            self.source_address,
        )
        try:
            self.sock = self._context.wrap_socket(
                raw_socket,
                server_hostname=self.host,
            )
        except Exception:
            raw_socket.close()
            raise


class StdlibPinnedWebTransport:
    """Proxy-free transport with explicit DNS pinning and bounded streaming."""

    bounded_execution = True
    transport_ref = "workbench.web.transport.stdlib-pinned.v1"

    def __init__(self, *, ssl_context: ssl.SSLContext | None = None) -> None:
        self._uses_default_ssl_context = ssl_context is None
        self._ssl_context = (
            ssl_context if ssl_context is not None else create_public_https_context()
        )

    def __getstate__(self) -> dict[str, bool]:
        if not self._uses_default_ssl_context:
            raise TypeError("custom TLS context is not a managed worker asset")
        return {"uses_default_ssl_context": True}

    def __setstate__(self, state: Mapping[str, object]) -> None:
        if state != {"uses_default_ssl_context": True}:
            raise ValueError("managed TLS transport state is invalid")
        self._uses_default_ssl_context = True
        self._ssl_context = create_public_https_context()

    def fetch(
        self,
        target: PublicWebTarget,
        *,
        limits: WebOpenLimits,
        deadline: float,
        budget: WebFetchBudget,
    ) -> WebHttpResponse:
        # Recheck immediately before a transport starts; cached targets do not
        # bypass the shared hard destination policy.
        normalize_public_url(target.normalized_url)
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise WebPolicyError(
                "llm.web_open.total_timeout",
                stage=WebFailureStage.CONNECT,
                disposition=WebOpenDisposition.NETWORK_FAILED,
                retryable=True,
            )
        connect_timeout = min(limits.connect_timeout_seconds, remaining)
        if target.scheme == "https":
            connection: http.client.HTTPConnection = _PinnedHTTPSConnection(
                target,
                connect_timeout,
                self._ssl_context,
            )
        else:
            connection = _PinnedHTTPConnection(target, connect_timeout)
        try:
            connection.putrequest(
                "GET",
                target.request_target,
                skip_host=True,
                skip_accept_encoding=True,
            )
            host = target.hostname
            if ":" in host:
                host = f"[{host}]"
            default_port = 443 if target.scheme == "https" else 80
            if target.port != default_port:
                host = f"{host}:{target.port}"
            connection.putheader("Host", host)
            connection.putheader("User-Agent", "YiChen-LLM-Workbench/1.0")
            connection.putheader(
                "Accept",
                "text/html,text/plain,application/xhtml+xml,application/pdf,application/json;q=0.9,*/*;q=0.1",
            )
            connection.putheader("Accept-Encoding", "gzip, deflate, identity")
            connection.putheader("Connection", "close")
            connection.endheaders()
            _require_network_deadline(deadline, stage=WebFailureStage.CONNECT)
            if connection.sock is not None:
                connection.sock.settimeout(
                    min(limits.read_timeout_seconds, _remaining(deadline))
                )
            response = connection.getresponse()
            _require_network_deadline(deadline, stage=WebFailureStage.RESPONSE_HEADERS)
            headers = _bounded_response_headers(response, limits.max_response_header_bytes)
            _require_network_deadline(deadline, stage=WebFailureStage.RESPONSE_HEADERS)
            content_length = _content_length(headers)
            maximum_content_length = min(
                limits.max_content_length_bytes,
                budget.transfer_payload_bytes,
            )
            if content_length is not None and content_length > maximum_content_length:
                raise WebPolicyError(
                    "llm.web_open.content_length_exceeded",
                    stage=WebFailureStage.RESPONSE_HEADERS,
                    disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
                )
            encoding = headers.get("content-encoding", "identity").strip().lower()
            decompressor = _decompressor(encoding)
            compressed = bytearray()
            decoded = bytearray()
            while True:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise WebPolicyError(
                        "llm.web_open.total_timeout",
                        stage=WebFailureStage.TRANSFER,
                        disposition=WebOpenDisposition.NETWORK_FAILED,
                        retryable=True,
                    )
                if connection.sock is not None:
                    connection.sock.settimeout(
                        min(limits.read_timeout_seconds, remaining)
                    )
                chunk = response.read(64 * 1024)
                _require_network_deadline(deadline, stage=WebFailureStage.TRANSFER)
                if not chunk:
                    break
                compressed.extend(chunk)
                if len(compressed) > budget.transfer_payload_bytes:
                    raise WebPolicyError(
                        "llm.web_open.transfer_limit_exceeded",
                        stage=WebFailureStage.TRANSFER,
                        disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
                    )
                remaining_output = budget.decompressed_bytes - len(decoded)
                expanded = (
                    chunk
                    if decompressor is None
                    else decompressor.decompress(chunk, remaining_output + 1)
                )
                decoded.extend(expanded)
                if (
                    len(decoded) > budget.decompressed_bytes
                    or (
                        decompressor is not None
                        and bool(decompressor.unconsumed_tail)
                    )
                ):
                    raise WebPolicyError(
                        "llm.web_open.decompressed_limit_exceeded",
                        stage=WebFailureStage.DECOMPRESSION,
                        disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
                    )
            if decompressor is not None:
                if not decompressor.eof:
                    raise WebPolicyError(
                        "llm.web_open.decompression_incomplete",
                        stage=WebFailureStage.DECOMPRESSION,
                        disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
                    )
                if decompressor.unused_data:
                    raise WebPolicyError(
                        "llm.web_open.decompression_trailing_data",
                        stage=WebFailureStage.DECOMPRESSION,
                        disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
                    )
                if decompressor.unconsumed_tail:
                    raise WebPolicyError(
                        "llm.web_open.decompressed_limit_exceeded",
                        stage=WebFailureStage.DECOMPRESSION,
                        disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
                    )
                remaining_output = budget.decompressed_bytes - len(decoded)
                decoded.extend(decompressor.flush(remaining_output + 1))
            if len(decoded) > budget.decompressed_bytes:
                raise WebPolicyError(
                    "llm.web_open.decompressed_limit_exceeded",
                    stage=WebFailureStage.DECOMPRESSION,
                    disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
                )
            if content_length is not None and len(compressed) != content_length:
                raise WebPolicyError(
                    "llm.web_open.content_length_mismatch",
                    stage=WebFailureStage.TRANSFER,
                    disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
                )
            _require_network_deadline(deadline, stage=WebFailureStage.TRANSFER)
            return WebHttpResponse(
                status_code=response.status,
                headers=headers,
                compressed_body=bytes(compressed),
                decoded_body=bytes(decoded),
                transfer_payload_bytes=len(compressed),
                decompressed_bytes=len(decoded),
            )
        except WebPolicyError:
            raise
        except zlib.error as error:
            raise WebPolicyError(
                "llm.web_open.decompression_failed",
                stage=WebFailureStage.DECOMPRESSION,
                disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
            ) from error
        except socket.timeout as error:
            raise WebPolicyError(
                "llm.web_open.network_timeout",
                stage=WebFailureStage.TRANSFER,
                disposition=WebOpenDisposition.NETWORK_FAILED,
                retryable=True,
            ) from error
        except (OSError, ssl.SSLError, http.client.HTTPException) as error:
            raise WebPolicyError(
                "llm.web_open.network_failed",
                stage=WebFailureStage.CONNECT,
                disposition=WebOpenDisposition.NETWORK_FAILED,
                retryable=True,
            ) from error
        finally:
            connection.close()


@dataclass(frozen=True, slots=True)
class _SupervisedResolver:
    supervisor: ManagedWebOperationSupervisor
    component: object
    execution_control: object | None = None
    measurement_recorder: WebOpenMeasurementRecorder | None = None
    resolver_ref: str = "workbench.web.supervised-resolver.v1"

    def resolve(
        self,
        hostname: str,
        port: int,
        *,
        deadline: float,
    ) -> tuple[str, ...]:
        subcall_ref = (
            self.measurement_recorder.begin_dns_resolution(hostname, port)
            if self.measurement_recorder is not None
            else None
        )
        started = time.monotonic()
        try:
            resolved = self.supervisor.call(
                operation="resolve",
                component=self.component,
                arguments=(hostname, port),
                keywords={"deadline": deadline},
                deadline=deadline,
                timeout_stage=WebFailureStage.DNS_POLICY,
                execution_control=self.execution_control,
            )
        except WebWorkerOutcomeUnknownError:
            raise
        except WebPolicyError as error:
            if self.measurement_recorder is not None and subcall_ref is not None:
                self.measurement_recorder.complete_open_policy_call(
                    subcall_ref,
                    elapsed_ms=_elapsed_ms(started, time.monotonic()),
                    success=False,
                    error_code=error.code,
                )
            raise
        except Exception:
            if self.measurement_recorder is not None and subcall_ref is not None:
                self.measurement_recorder.complete_open_policy_call(
                    subcall_ref,
                    elapsed_ms=_elapsed_ms(started, time.monotonic()),
                    success=False,
                    error_code="llm.web_open.operation_failed",
                )
            raise
        if self.measurement_recorder is not None and subcall_ref is not None:
            self.measurement_recorder.complete_open_policy_call(
                subcall_ref,
                elapsed_ms=_elapsed_ms(started, time.monotonic()),
                success=True,
                error_code=None,
            )
        if not isinstance(resolved, tuple) or not all(
            isinstance(item, str) for item in resolved
        ):
            raise WebPolicyError(
                "llm.web_open.dns_response_invalid",
                stage=WebFailureStage.DNS_POLICY,
            )
        return resolved


class ManagedDenyRobotsPolicy:
    """Managed fail-closed policy until a durable robots cache is composed."""

    __slots__ = ()
    bounded_execution = True
    policy_ref = "workbench.web-robots.fail-closed-spawn.v1"

    def allowed_target(
        self,
        page_target: PublicWebTarget,
        robots_target: PublicWebTarget,
        *,
        deadline: float,
    ) -> ManagedRobotsPolicyResult:
        if robots_target != derive_same_origin_robots_target(page_target):
            raise WebPolicyError(
                "llm.web_open.target_authority_invalid",
                stage=WebFailureStage.ROBOTS_POLICY,
            )
        if time.monotonic() >= deadline:
            raise WebPolicyError(
                "llm.web_open.robots_timeout",
                stage=WebFailureStage.ROBOTS_POLICY,
                disposition=WebOpenDisposition.POLICY_REJECTED,
            )
        return ManagedRobotsPolicyResult(
            allowed=False,
            transfer_payload_bytes=0,
            decompressed_bytes=0,
        )


class ManagedRobotsPolicy:
    """Small fail-closed robots reader executed inside the managed worker."""

    __slots__ = ()
    bounded_execution = True
    policy_ref = "workbench.web-robots.pinned-spawn.v1"
    _USER_AGENT = "YiChen-LLM-Workbench"
    _ROBOTS_BYTES = 512 * 1024

    def allowed_target(
        self,
        page_target: PublicWebTarget,
        robots_target: PublicWebTarget,
        *,
        deadline: float,
    ) -> ManagedRobotsPolicyResult:
        expected_target = derive_same_origin_robots_target(page_target)
        if robots_target != expected_target:
            raise WebPolicyError(
                "llm.web_open.target_authority_invalid",
                stage=WebFailureStage.ROBOTS_POLICY,
            )
        if time.monotonic() >= deadline:
            raise WebPolicyError(
                "llm.web_open.robots_timeout",
                stage=WebFailureStage.ROBOTS_POLICY,
                disposition=WebOpenDisposition.POLICY_REJECTED,
            )
        limits = WebOpenLimits(
            max_redirects=1,
            connect_timeout_seconds=4.0,
            read_timeout_seconds=4.0,
            per_request_timeout_seconds=8.0,
            total_timeout_seconds=8.0,
            max_content_length_bytes=self._ROBOTS_BYTES,
            max_transfer_payload_bytes=self._ROBOTS_BYTES,
            max_decompressed_bytes=self._ROBOTS_BYTES,
            max_redirect_body_bytes=self._ROBOTS_BYTES,
            max_parser_bytes=self._ROBOTS_BYTES,
            max_model_projection_bytes=1,
            max_response_header_bytes=32 * 1024,
        )
        response = StdlibPinnedWebTransport().fetch(
            robots_target,
            limits=limits,
            deadline=deadline,
            budget=WebFetchBudget(
                transfer_payload_bytes=self._ROBOTS_BYTES,
                decompressed_bytes=self._ROBOTS_BYTES,
            ),
        )
        if response.status_code in {404, 410}:
            allowed = True
        elif response.status_code < 200 or response.status_code >= 300:
            allowed = False
        else:
            parser = urllib.robotparser.RobotFileParser()
            parser.set_url(robots_target.normalized_url)
            parser.parse(
                response.decoded_body.decode(
                    "utf-8-sig",
                    errors="replace",
                ).splitlines()
            )
            allowed = parser.can_fetch(
                self._USER_AGENT,
                page_target.normalized_url,
            )
        return ManagedRobotsPolicyResult(
            allowed=allowed,
            transfer_payload_bytes=response.transfer_payload_bytes,
            decompressed_bytes=response.decompressed_bytes,
        )


class WebOpenService:
    def __init__(
        self,
        *,
        limits: WebOpenLimits | None = None,
        transport: PinnedWebTransport | None = None,
        resolver: DnsResolver | DnsResolverCallable | None = None,
        readers: ManagedWebReaderPort | WebReaderRegistry | None = None,
        robots_policy: RobotsPolicyPort | None = None,
        supervisor: ManagedWebOperationSupervisor | None = None,
        allow_unbounded_test_components: bool = False,
        monotonic_clock: Callable[[], float] = time.monotonic,
        wall_clock_ms: Callable[[], int] | None = None,
    ) -> None:
        self._limits = limits or WebOpenLimits()
        self._transport = transport or StdlibPinnedWebTransport()
        self._resolver = resolver
        self._readers = readers or WebReaderRegistry()
        self._robots_policy = robots_policy
        self._supervisor = supervisor
        self._allow_unbounded_test_components = allow_unbounded_test_components
        self._monotonic_clock = monotonic_clock
        self._uses_system_monotonic = monotonic_clock is time.monotonic
        self._wall_clock_ms = wall_clock_ms or (lambda: time.time_ns() // 1_000_000)
        self._lock = threading.RLock()

    @property
    def production_ready(self) -> bool:
        return (
            not self._allow_unbounded_test_components
            and self._uses_system_monotonic
            and isinstance(self._supervisor, ManagedProcessWebSupervisor)
            and all(
                _managed_component_shape(component, reference_field)
                for component, reference_field in (
                    (self._transport, "transport_ref"),
                    (self._resolver, "resolver_ref"),
                    (self._readers, "parser_execution_ref"),
                    (self._robots_policy, "policy_ref"),
                )
            )
        )

    def management_readiness_facts(self) -> dict[str, object]:
        if not self.production_ready:
            raise ValueError("web.open bounded runtime composition is incomplete")
        assert self._resolver is not None
        assert self._robots_policy is not None
        return {
            "schema_version": "1.0",
            "supervisor_ref": str(self._supervisor.supervisor_ref),
            "transport_ref": str(self._transport.transport_ref),
            "resolver_ref": str(self._resolver.resolver_ref),
            "parser_execution_ref": str(self._readers.parser_execution_ref),
            "robots_policy_ref": str(self._robots_policy.policy_ref),
            "limits": {
                field: getattr(self._limits, field)
                for field in self._limits.__dataclass_fields__
            },
            "transport_default_tls_context": getattr(
                self._transport,
                "_uses_default_ssl_context",
                None,
            ),
        }

    def reconcile_managed_workers(self) -> bool:
        supervisor = self._supervisor
        if type(supervisor) is not ManagedProcessWebSupervisor:
            return self._allow_unbounded_test_components
        return supervisor.reconcile_unreaped_workers()

    def open(
        self,
        request: WebOpenRequest,
        *,
        execution_control: object | None = None,
        measurement_recorder: WebOpenMeasurementRecorder | None = None,
    ) -> WebOpenResult:
        if not _v2_web_open_call_allowed(self):
            raise WebPolicyError(
                "llm.web_open.v2_gateway_required",
                stage=WebFailureStage.INTERNAL,
            )
        control = _validated_v2_execution_control(execution_control)
        if control is not None:
            _raise_if_v2_execution_cancelled(
                control,
                stage=WebFailureStage.URL_POLICY,
            )
        started = self._monotonic_clock()
        retrieved_at = self._wall_clock_ms()
        requested_digest = hashlib.sha256(request.url.encode("utf-8")).hexdigest()
        deadline = started + self._limits.total_timeout_seconds
        if control is not None:
            deadline = min(
                deadline,
                started + control.remaining_timeout_ms() / 1_000,
            )
        current_url = request.url
        visited: set[str] = set()
        redirect_count = 0
        total_transfer_payload_bytes = 0
        total_decompressed_bytes = 0
        total_redirect_body_bytes = 0
        last_target: PublicWebTarget | None = None
        last_response: WebHttpResponse | None = None
        try:
            while True:
                if control is not None:
                    _raise_if_v2_execution_cancelled(
                        control,
                        stage=WebFailureStage.URL_POLICY,
                    )
                now = self._monotonic_clock()
                _require_service_deadline(
                    deadline,
                    now,
                    stage=WebFailureStage.URL_POLICY,
                )
                request_deadline = min(
                    deadline,
                    now + self._limits.per_request_timeout_seconds,
                )
                resolver = self._resolver
                if not self._component_callable(resolver, "resolver_ref"):
                    resolver = None
                elif not self._allow_unbounded_test_components:
                    assert self._supervisor is not None
                    resolver = _SupervisedResolver(
                        supervisor=self._supervisor,
                        component=resolver,
                        execution_control=control,
                        measurement_recorder=measurement_recorder,
                    )
                target = resolve_public_target(
                    current_url,
                    resolver=resolver,
                    deadline=request_deadline,
                    monotonic_clock=self._monotonic_clock,
                    allow_unbounded_test_resolver=(
                        self._allow_unbounded_test_components
                    ),
                )
                last_target = target
                if target.normalized_url in visited:
                    raise WebPolicyError(
                        "llm.web_open.redirect_loop",
                        stage=WebFailureStage.REDIRECT,
                    )
                visited.add(target.normalized_url)
                robots_policy = self._robots_policy
                if not self._component_callable(robots_policy, "policy_ref"):
                    raise WebPolicyError(
                        "llm.web_open.robots_policy_unavailable",
                        stage=WebFailureStage.ROBOTS_POLICY,
                        disposition=WebOpenDisposition.UNSUPPORTED_MEDIA,
                    )
                if control is not None:
                    _raise_if_v2_execution_cancelled(
                        control,
                        stage=WebFailureStage.ROBOTS_POLICY,
                    )
                robots_target = derive_same_origin_robots_target(target)
                if not callable(getattr(robots_policy, "allowed_target", None)):
                    raise WebPolicyError(
                        "llm.web_open.robots_policy_unavailable",
                        stage=WebFailureStage.ROBOTS_POLICY,
                        disposition=WebOpenDisposition.UNSUPPORTED_MEDIA,
                    )
                robots_subcall_ref = (
                    measurement_recorder.begin_robots_policy(
                        robots_target.normalized_url
                    )
                    if measurement_recorder is not None
                    else None
                )
                robots_started = self._monotonic_clock()
                robots_transfer_payload_bytes = None
                robots_decompressed_bytes = None
                try:
                    robots_result = self._call_component(
                        operation="robots_pinned",
                        component=robots_policy,
                        arguments=(target, robots_target),
                        keywords={"deadline": request_deadline},
                        deadline=request_deadline,
                        timeout_stage=WebFailureStage.ROBOTS_POLICY,
                        execution_control=control,
                    )
                    if isinstance(robots_result, ManagedRobotsPolicyResult):
                        robots_transfer_payload_bytes = (
                            robots_result.transfer_payload_bytes
                        )
                        robots_decompressed_bytes = (
                            robots_result.decompressed_bytes
                        )
                        robots_allowed = robots_result.allowed
                    else:
                        raise WebPolicyError(
                            "llm.web_open.robots_response_invalid",
                            stage=WebFailureStage.ROBOTS_POLICY,
                            disposition=WebOpenDisposition.NETWORK_FAILED,
                        )
                except WebWorkerOutcomeUnknownError:
                    raise
                except WebPolicyError as error:
                    if (
                        measurement_recorder is not None
                        and robots_subcall_ref is not None
                    ):
                        measurement_recorder.complete_open_policy_call(
                            robots_subcall_ref,
                            elapsed_ms=_elapsed_ms(
                                robots_started,
                                self._monotonic_clock(),
                            ),
                            success=False,
                            error_code=error.code,
                            transfer_payload_bytes=(
                                robots_transfer_payload_bytes
                            ),
                            decompressed_bytes=robots_decompressed_bytes,
                        )
                    raise
                except Exception:
                    if (
                        measurement_recorder is not None
                        and robots_subcall_ref is not None
                    ):
                        measurement_recorder.complete_open_policy_call(
                            robots_subcall_ref,
                            elapsed_ms=_elapsed_ms(
                                robots_started,
                                self._monotonic_clock(),
                            ),
                            success=False,
                            error_code="llm.web_open.operation_failed",
                            transfer_payload_bytes=(
                                robots_transfer_payload_bytes
                            ),
                            decompressed_bytes=robots_decompressed_bytes,
                        )
                    raise
                if (
                    measurement_recorder is not None
                    and robots_subcall_ref is not None
                ):
                    measurement_recorder.complete_open_policy_call(
                        robots_subcall_ref,
                        elapsed_ms=_elapsed_ms(
                            robots_started,
                            self._monotonic_clock(),
                        ),
                        success=robots_allowed is True,
                        error_code=(
                            None
                            if robots_allowed is True
                            else "llm.web_open.robots_disallowed"
                        ),
                        transfer_payload_bytes=robots_transfer_payload_bytes,
                        decompressed_bytes=robots_decompressed_bytes,
                    )
                if robots_allowed is not True:
                    raise WebPolicyError(
                        "llm.web_open.robots_disallowed",
                        stage=WebFailureStage.ROBOTS_POLICY,
                    )
                _require_service_deadline(
                    request_deadline,
                    self._monotonic_clock(),
                    stage=WebFailureStage.ROBOTS_POLICY,
                    per_request=True,
                )
                if not self._component_callable(self._transport, "transport_ref"):
                    raise WebPolicyError(
                        "llm.web_open.transport_unavailable",
                        stage=WebFailureStage.CONNECT,
                        disposition=WebOpenDisposition.UNSUPPORTED_MEDIA,
                    )
                transfer_remaining = (
                    self._limits.max_transfer_payload_bytes
                    - total_transfer_payload_bytes
                )
                decompressed_remaining = (
                    self._limits.max_decompressed_bytes - total_decompressed_bytes
                )
                if transfer_remaining <= 0:
                    raise WebPolicyError(
                        "llm.web_open.transfer_limit_exceeded",
                        stage=WebFailureStage.TRANSFER,
                        disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
                    )
                if decompressed_remaining <= 0:
                    raise WebPolicyError(
                        "llm.web_open.decompressed_limit_exceeded",
                        stage=WebFailureStage.DECOMPRESSION,
                        disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
                    )
                last_response = None
                subcall_ref = (
                    measurement_recorder.begin_page_get(
                        target.source_identity_ref,
                        redirect_index=redirect_count,
                    )
                    if measurement_recorder is not None
                    else None
                )
                fetch_started = self._monotonic_clock()
                try:
                    response = self._call_component(
                        operation="fetch",
                        component=self._transport,
                        arguments=(target,),
                        keywords={
                            "limits": self._limits,
                            "deadline": request_deadline,
                            "budget": WebFetchBudget(
                                transfer_payload_bytes=transfer_remaining,
                                decompressed_bytes=decompressed_remaining,
                            ),
                        },
                        deadline=request_deadline,
                        timeout_stage=WebFailureStage.TRANSFER,
                        execution_control=control,
                    )
                    if not isinstance(response, WebHttpResponse):
                        raise WebPolicyError(
                            "llm.web_open.transport_receipt_invalid",
                            stage=WebFailureStage.TRANSFER,
                            disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
                        )
                    _validate_transport_response(response)
                except WebWorkerOutcomeUnknownError:
                    raise
                except WebPolicyError as error:
                    if measurement_recorder is not None and subcall_ref is not None:
                        measurement_recorder.complete_page_get(
                            subcall_ref,
                            elapsed_ms=_elapsed_ms(
                                fetch_started,
                                self._monotonic_clock(),
                            ),
                            success=False,
                            error_code=error.code,
                            transfer_payload_bytes=None,
                            decompressed_bytes=None,
                        )
                    raise
                except Exception:
                    if measurement_recorder is not None and subcall_ref is not None:
                        measurement_recorder.complete_page_get(
                            subcall_ref,
                            elapsed_ms=_elapsed_ms(
                                fetch_started,
                                self._monotonic_clock(),
                            ),
                            success=False,
                            error_code="llm.web_open.operation_failed",
                            transfer_payload_bytes=None,
                            decompressed_bytes=None,
                        )
                    raise
                if measurement_recorder is not None and subcall_ref is not None:
                    measurement_recorder.complete_page_get(
                        subcall_ref,
                        elapsed_ms=_elapsed_ms(
                            fetch_started,
                            self._monotonic_clock(),
                        ),
                        success=True,
                        error_code=None,
                        transfer_payload_bytes=response.transfer_payload_bytes,
                        decompressed_bytes=response.decompressed_bytes,
                    )
                total_transfer_payload_bytes += response.transfer_payload_bytes
                total_decompressed_bytes += response.decompressed_bytes
                last_response = response
                _require_service_deadline(
                    request_deadline,
                    self._monotonic_clock(),
                    stage=WebFailureStage.TRANSFER,
                    per_request=True,
                )
                if (
                    total_transfer_payload_bytes
                    > self._limits.max_transfer_payload_bytes
                ):
                    raise WebPolicyError(
                        "llm.web_open.transfer_limit_exceeded",
                        stage=WebFailureStage.TRANSFER,
                        disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
                    )
                if total_decompressed_bytes > self._limits.max_decompressed_bytes:
                    raise WebPolicyError(
                        "llm.web_open.decompressed_limit_exceeded",
                        stage=WebFailureStage.DECOMPRESSION,
                        disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
                    )
                if response.status_code not in _REDIRECT_STATUSES:
                    break
                total_redirect_body_bytes += response.decompressed_bytes
                if total_redirect_body_bytes > self._limits.max_redirect_body_bytes:
                    raise WebPolicyError(
                        "llm.web_open.redirect_body_limit_exceeded",
                        stage=WebFailureStage.REDIRECT,
                        disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
                    )
                location = response.headers.get("location")
                if not location:
                    raise WebPolicyError(
                        "llm.web_open.redirect_missing_location",
                        stage=WebFailureStage.REDIRECT,
                    )
                if len(location) > 4096 or any(
                    ord(character) < 32 for character in location
                ):
                    raise WebPolicyError(
                        "llm.web_open.redirect_location_invalid",
                        stage=WebFailureStage.REDIRECT,
                    )
                redirect_count += 1
                if redirect_count > self._limits.max_redirects:
                    raise WebPolicyError(
                        "llm.web_open.redirect_limit_exceeded",
                        stage=WebFailureStage.REDIRECT,
                    )
                try:
                    current_url = urljoin(target.normalized_url, location)
                    # URL policy is checked now; DNS is checked before the next connect.
                    normalize_public_url(current_url)
                except (UnicodeError, ValueError) as error:
                    raise WebPolicyError(
                        "llm.web_open.redirect_location_invalid",
                        stage=WebFailureStage.REDIRECT,
                    ) from error
            if control is not None:
                _raise_if_v2_execution_cancelled(
                    control,
                    stage=WebFailureStage.PARSER,
                )
            raw_media_type = response.headers.get("content-type")
            preview = decode_http_preview(
                response.decoded_body,
                content_type=raw_media_type,
                max_bytes=8192,
            )
            disposition, failure_stage, failure_code = classify_http_response(
                response.status_code,
                preview,
            )
            if disposition is not None:
                retry_after = (
                    _retry_after_unix_ms(
                        response.headers.get("retry-after"),
                        retrieved_at,
                    )
                    if disposition is WebOpenDisposition.RATE_LIMITED
                    else None
                )
                return self._result(
                    requested_digest=requested_digest,
                    target=target,
                    response=response,
                    started=started,
                    retrieved_at=retrieved_at,
                    redirect_count=redirect_count,
                    disposition=disposition,
                    failure_stage=failure_stage,
                    failure_code=failure_code,
                    raw_media_type=raw_media_type,
                    retryable=disposition in {WebOpenDisposition.RATE_LIMITED, WebOpenDisposition.NETWORK_FAILED},
                    retry_after_unix_ms=retry_after,
                    transfer_payload_bytes=total_transfer_payload_bytes,
                    decompressed_bytes=total_decompressed_bytes,
                    redirect_body_bytes=total_redirect_body_bytes,
                )
            parser_input = response.decoded_body[: self._limits.max_parser_bytes]
            if not self._component_callable(self._readers, "parser_execution_ref"):
                raise WebPolicyError(
                    "llm.web_open.parser_execution_unavailable",
                    stage=WebFailureStage.PARSER,
                    disposition=WebOpenDisposition.UNSUPPORTED_MEDIA,
                )
            parsed = self._call_component(
                operation="parse",
                component=self._readers,
                arguments=(parser_input,),
                keywords={
                    "content_type": raw_media_type,
                    "parser_input_truncated": (
                        len(response.decoded_body) > len(parser_input)
                    ),
                    "max_characters": self._limits.max_parser_bytes,
                    "deadline": deadline,
                },
                deadline=deadline,
                timeout_stage=WebFailureStage.PARSER,
                execution_control=control,
            )
            if not isinstance(parsed, ParsedWebDocument):
                raise WebPolicyError(
                    "llm.web_open.parser_receipt_invalid",
                    stage=WebFailureStage.PARSER,
                    disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
                )
            _require_service_deadline(
                deadline,
                self._monotonic_clock(),
                stage=WebFailureStage.PARSER,
            )
            return self._parsed_result(
                requested_digest=requested_digest,
                target=target,
                response=response,
                parsed=parsed,
                started=started,
                retrieved_at=retrieved_at,
                redirect_count=redirect_count,
                raw_media_type=raw_media_type,
                parser_input_bytes=len(parser_input),
                transfer_payload_bytes=total_transfer_payload_bytes,
                decompressed_bytes=total_decompressed_bytes,
                redirect_body_bytes=total_redirect_body_bytes,
            )
        except WebWorkerOutcomeUnknownError:
            raise
        except WebPolicyError as error:
            return self._result(
                requested_digest=requested_digest,
                target=last_target,
                response=last_response,
                started=started,
                retrieved_at=retrieved_at,
                redirect_count=redirect_count,
                disposition=error.disposition,
                failure_stage=error.stage,
                failure_code=error.code,
                raw_media_type=None,
                retryable=error.retryable,
                retry_after_unix_ms=error.retry_after_unix_ms,
                transfer_payload_bytes=total_transfer_payload_bytes,
                decompressed_bytes=total_decompressed_bytes,
                redirect_body_bytes=total_redirect_body_bytes,
            )
        except Exception:
            return self._result(
                requested_digest=requested_digest,
                target=last_target,
                response=last_response,
                started=started,
                retrieved_at=retrieved_at,
                redirect_count=redirect_count,
                disposition=WebOpenDisposition.NETWORK_FAILED,
                failure_stage=WebFailureStage.INTERNAL,
                failure_code="llm.web_open.operation_failed",
                raw_media_type=None,
                retryable=False,
                retry_after_unix_ms=None,
                transfer_payload_bytes=total_transfer_payload_bytes,
                decompressed_bytes=total_decompressed_bytes,
                redirect_body_bytes=total_redirect_body_bytes,
            )

    def _component_callable(
        self,
        component: object | None,
        reference_field: str,
    ) -> bool:
        return component is not None and (
            self._allow_unbounded_test_components
            or (
                isinstance(self._supervisor, ManagedProcessWebSupervisor)
                and _managed_component_shape(component, reference_field)
            )
        )

    def _call_component(
        self,
        *,
        operation: str,
        component: object,
        arguments: tuple[object, ...],
        keywords: Mapping[str, object],
        deadline: float,
        timeout_stage: WebFailureStage,
        execution_control: object | None,
    ) -> object:
        if self._allow_unbounded_test_components:
            if execution_control is not None:
                _raise_if_v2_execution_cancelled(
                    execution_control,
                    stage=timeout_stage,
                )
            method_name = (
                "allowed_target" if operation == "robots_pinned" else operation
            )
            method = getattr(component, method_name)
            result = method(*arguments, **keywords)
            if execution_control is not None:
                _raise_if_v2_execution_cancelled(
                    execution_control,
                    stage=timeout_stage,
                )
            return result
        supervisor = self._supervisor
        if not isinstance(supervisor, ManagedProcessWebSupervisor):
            raise WebPolicyError(
                "llm.web_open.worker_supervisor_unavailable",
                stage=timeout_stage,
                disposition=WebOpenDisposition.UNSUPPORTED_MEDIA,
            )
        return supervisor.call(
            operation=operation,
            component=component,
            arguments=arguments,
            keywords=keywords,
            deadline=deadline,
            timeout_stage=timeout_stage,
            execution_control=execution_control,
        )

    def _parsed_result(
        self,
        *,
        requested_digest: str,
        target: PublicWebTarget,
        response: WebHttpResponse,
        parsed: ParsedWebDocument,
        started: float,
        retrieved_at: int,
        redirect_count: int,
        raw_media_type: str | None,
        parser_input_bytes: int,
        transfer_payload_bytes: int,
        decompressed_bytes: int,
        redirect_body_bytes: int,
    ) -> WebOpenResult:
        return WebOpenResult(
            schema_version=WEB_OPEN_SCHEMA_VERSION,
            disposition=parsed.disposition,
            requested_url_sha256=requested_digest,
            final_url=target.normalized_url,
            source_identity_ref=target.source_identity_ref,
            http_status=response.status_code,
            retrieved_at_unix_ms=retrieved_at,
            elapsed_ms=_elapsed_ms(started, self._monotonic_clock()),
            redirect_count=redirect_count,
            content_sha256=hashlib.sha256(response.decoded_body).hexdigest(),
            raw_media_type=raw_media_type,
            normalized_media_type=parsed.media_type,
            charset=parsed.charset,
            parser_ref=parsed.parser_ref,
            parser_version=parsed.parser_version,
            title=parsed.title,
            headings=parsed.headings,
            normalized_text=parsed.normalized_text,
            raw_body=response.decoded_body,
            transfer_payload_bytes=transfer_payload_bytes,
            decompressed_bytes=decompressed_bytes,
            redirect_body_bytes=redirect_body_bytes,
            parser_input_bytes=parser_input_bytes,
            parser_input_truncated=parsed.parser_input_truncated,
            body_coverage=parsed.body_coverage,
            failure_stage=parsed.failure_stage,
            failure_code=parsed.failure_code,
            retryable=False,
            retry_after_unix_ms=None,
            direct_read_limitation=parsed.direct_read_limitation,
            direct_read_baseline=True,
        )

    def _result(
        self,
        *,
        requested_digest: str,
        target: PublicWebTarget | None,
        response: WebHttpResponse | None,
        started: float,
        retrieved_at: int,
        redirect_count: int,
        disposition: WebOpenDisposition,
        failure_stage: WebFailureStage | None,
        failure_code: str | None,
        raw_media_type: str | None,
        retryable: bool,
        retry_after_unix_ms: int | None,
        transfer_payload_bytes: int,
        decompressed_bytes: int,
        redirect_body_bytes: int,
    ) -> WebOpenResult:
        body = response.decoded_body if response else b""
        return WebOpenResult(
            schema_version=WEB_OPEN_SCHEMA_VERSION,
            disposition=disposition,
            requested_url_sha256=requested_digest,
            final_url=target.normalized_url if target else None,
            source_identity_ref=target.source_identity_ref if target else None,
            http_status=response.status_code if response else None,
            retrieved_at_unix_ms=retrieved_at,
            elapsed_ms=_elapsed_ms(started, self._monotonic_clock()),
            redirect_count=redirect_count,
            content_sha256=hashlib.sha256(body).hexdigest() if response else None,
            raw_media_type=raw_media_type,
            normalized_media_type=None,
            charset=None,
            parser_ref=None,
            parser_version=None,
            title=None,
            headings=(),
            normalized_text="",
            raw_body=body,
            transfer_payload_bytes=transfer_payload_bytes,
            decompressed_bytes=decompressed_bytes,
            redirect_body_bytes=redirect_body_bytes,
            parser_input_bytes=0,
            parser_input_truncated=False,
            body_coverage=0.0,
            failure_stage=failure_stage,
            failure_code=failure_code,
            retryable=retryable,
            retry_after_unix_ms=retry_after_unix_ms,
            direct_read_limitation=None,
            direct_read_baseline=True,
        )


def _validated_v2_execution_control(value: object | None):
    if value is None:
        return None
    from .v2.tools.execution_context import ToolExecutionControl

    if type(value) is not ToolExecutionControl:
        raise WebPolicyError(
            "llm.web_open.v2_dispatch_unauthorized",
            stage=WebFailureStage.INTERNAL,
        )
    return value


def _raise_if_v2_execution_cancelled(
    control: object,
    *,
    stage: WebFailureStage,
) -> None:
    from .v2.tools.execution_context import ToolExecutionCancelled

    try:
        control.raise_if_cancelled()
    except ToolExecutionCancelled as error:
        raise WebPolicyError(
            "llm.web_open.cancelled",
            stage=stage,
        ) from error


def _elapsed_ms(started: float, completed: float) -> int:
    elapsed = max(0.0, completed - started)
    if not math.isfinite(elapsed):
        return 0
    return int(elapsed * 1000)


def _managed_component_shape(component: object | None, reference_field: str) -> bool:
    if component is None:
        return False
    reference = getattr(component, reference_field, None)
    method_field = {
        "transport_ref": "fetch",
        "resolver_ref": "resolve",
        "parser_execution_ref": "parse",
        "policy_ref": "allowed_target",
    }.get(reference_field)
    return (
        isinstance(reference, str)
        and 0 < len(reference) <= 192
        and method_field is not None
        and callable(getattr(component, method_field, None))
    )


def _validate_transport_response(response: WebHttpResponse) -> None:
    if (
        isinstance(response.status_code, bool)
        or not 100 <= response.status_code <= 599
        or response.transfer_payload_bytes != len(response.compressed_body)
        or response.decompressed_bytes != len(response.decoded_body)
    ):
        raise WebPolicyError(
            "llm.web_open.transport_receipt_invalid",
            stage=WebFailureStage.TRANSFER,
            disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
        )


def _require_service_deadline(
    deadline: float,
    now: float,
    *,
    stage: WebFailureStage,
    per_request: bool = False,
) -> None:
    if now < deadline:
        return
    disposition = (
        WebOpenDisposition.CONTENT_INCOMPLETE
        if stage is WebFailureStage.PARSER
        else WebOpenDisposition.NETWORK_FAILED
    )
    raise WebPolicyError(
        "llm.web_open.request_timeout"
        if per_request
        else "llm.web_open.total_timeout",
        stage=stage,
        disposition=disposition,
        retryable=stage is not WebFailureStage.PARSER,
    )


def _require_network_deadline(deadline: float, *, stage: WebFailureStage) -> None:
    _require_service_deadline(deadline, time.monotonic(), stage=stage)


def _remaining(deadline: float) -> float:
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        _require_network_deadline(deadline, stage=WebFailureStage.TRANSFER)
    return remaining


def _bounded_response_headers(
    response: http.client.HTTPResponse,
    maximum_bytes: int,
) -> dict[str, str]:
    selected: dict[str, str] = {}
    total = 0
    for name, value in response.getheaders():
        total += len(name.encode("ascii", errors="ignore")) + len(
            value.encode("latin-1", errors="ignore")
        )
        if total > maximum_bytes:
            raise WebPolicyError(
                "llm.web_open.response_headers_too_large",
                stage=WebFailureStage.RESPONSE_HEADERS,
                disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
            )
        lowered = name.lower()
        if lowered in _ALLOWED_RESPONSE_HEADERS:
            if lowered in selected:
                raise WebPolicyError(
                    "llm.web_open.response_header_ambiguous",
                    stage=WebFailureStage.RESPONSE_HEADERS,
                    disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
                )
            selected[lowered] = value.strip()
    return selected


def _content_length(headers: Mapping[str, str]) -> int | None:
    value = headers.get("content-length")
    if value is None:
        return None
    if not value.isascii() or not value.isdigit():
        raise WebPolicyError(
            "llm.web_open.content_length_invalid",
            stage=WebFailureStage.RESPONSE_HEADERS,
            disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
        )
    try:
        parsed = int(value, 10)
    except ValueError as error:
        raise WebPolicyError(
            "llm.web_open.content_length_invalid",
            stage=WebFailureStage.RESPONSE_HEADERS,
            disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
        ) from error
    if parsed < 0:
        raise WebPolicyError(
            "llm.web_open.content_length_invalid",
            stage=WebFailureStage.RESPONSE_HEADERS,
            disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
        )
    return parsed


def _decompressor(encoding: str) -> zlib.decompressobj | None:
    if encoding in {"", "identity"}:
        return None
    if encoding == "gzip":
        return zlib.decompressobj(16 + zlib.MAX_WBITS)
    if encoding == "deflate":
        return zlib.decompressobj(zlib.MAX_WBITS)
    raise WebPolicyError(
        "llm.web_open.content_encoding_unsupported",
        stage=WebFailureStage.DECOMPRESSION,
        disposition=WebOpenDisposition.UNSUPPORTED_MEDIA,
    )


def _retry_after_unix_ms(value: str | None, now_unix_ms: int) -> int | None:
    if value is None:
        return None
    stripped = value.strip()
    try:
        seconds = int(stripped, 10)
    except ValueError:
        try:
            parsed = email.utils.parsedate_to_datetime(stripped)
        except (TypeError, ValueError):
            return None
        if parsed.tzinfo is None:
            return None
        return max(now_unix_ms, int(parsed.timestamp() * 1000))
    if not 0 <= seconds <= 86_400:
        return None
    return now_unix_ms + seconds * 1000


__all__ = [
    "ManagedDenyRobotsPolicy",
    "ManagedRobotsPolicy",
    "ManagedRobotsPolicyResult",
    "ManagedProcessWebSupervisor",
    "ManagedWebOperationSupervisor",
    "PinnedWebTransport",
    "RobotsPolicyPort",
    "StdlibPinnedWebTransport",
    "WebFetchBudget",
    "WEB_OPEN_SCHEMA_VERSION",
    "WebHttpResponse",
    "WebOpenRequest",
    "WebOpenResult",
    "WebOpenService",
]
