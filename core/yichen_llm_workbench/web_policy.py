from __future__ import annotations

import hashlib
import ipaddress
import math
import re
import socket
import time
from collections.abc import Callable, Iterable
from dataclasses import dataclass
from enum import StrEnum
from typing import Protocol
from urllib.parse import SplitResult, urlsplit, urlunsplit

from core.browser_security.financial_policy import FinancialPolicyDenied, require_nonfinancial_url


class WebOpenDisposition(StrEnum):
    SUCCEEDED = "succeeded"
    RESPONSE_TOO_LARGE_BUT_INDEXED = "response_too_large_but_indexed"
    DYNAMIC_RENDER_REQUIRED = "dynamic_render_required"
    CONTENT_INCOMPLETE = "content_incomplete"
    ACCESS_CHALLENGE = "access_challenge"
    AUTHENTICATION_REQUIRED = "authentication_required"
    UNSUPPORTED_MEDIA = "unsupported_media"
    RATE_LIMITED = "rate_limited"
    NETWORK_FAILED = "network_failed"
    POLICY_REJECTED = "policy_rejected"


class WebFailureStage(StrEnum):
    URL_POLICY = "url_policy"
    DNS_POLICY = "dns_policy"
    ROBOTS_POLICY = "robots_policy"
    CONNECT = "connect"
    RESPONSE_HEADERS = "response_headers"
    TRANSFER = "transfer"
    DECOMPRESSION = "decompression"
    MIME = "mime"
    CHARSET = "charset"
    PARSER = "parser"
    REDIRECT = "redirect"
    HTTP_STATUS = "http_status"
    INTERNAL = "internal"


class DirectReadLimitation(StrEnum):
    JAVASCRIPT_REQUIRED = "javascript_required"
    INTERACTION_REQUIRED = "interaction_required"


class WebPolicyError(RuntimeError):
    """Stable direct-reader rejection without authorizing another tool."""

    def __init__(
        self,
        code: str,
        *,
        stage: WebFailureStage,
        disposition: WebOpenDisposition = WebOpenDisposition.POLICY_REJECTED,
        retryable: bool = False,
        retry_after_unix_ms: int | None = None,
    ) -> None:
        super().__init__(code)
        self.code = code
        self.stage = stage
        self.disposition = disposition
        self.retryable = retryable
        self.retry_after_unix_ms = retry_after_unix_ms


class WebWorkerOutcomeUnknownError(RuntimeError):
    """The managed worker may still own physical work after supervision failed."""

    code = "llm.web_open.worker_outcome_unknown"

    def __init__(self) -> None:
        super().__init__(self.code)


@dataclass(frozen=True, slots=True)
class WebOpenLimits:
    max_redirects: int = 5
    connect_timeout_seconds: float = 4.0
    read_timeout_seconds: float = 8.0
    per_request_timeout_seconds: float = 12.0
    total_timeout_seconds: float = 20.0
    max_content_length_bytes: int = 4 * 1024 * 1024
    max_transfer_payload_bytes: int = 4 * 1024 * 1024
    max_decompressed_bytes: int = 12 * 1024 * 1024
    max_redirect_body_bytes: int = 512 * 1024
    max_parser_bytes: int = 4 * 1024 * 1024
    max_model_projection_bytes: int = 24 * 1024
    max_response_header_bytes: int = 64 * 1024

    def __post_init__(self) -> None:
        integer_limits = (
            self.max_redirects,
            self.max_content_length_bytes,
            self.max_transfer_payload_bytes,
            self.max_decompressed_bytes,
            self.max_redirect_body_bytes,
            self.max_parser_bytes,
            self.max_model_projection_bytes,
            self.max_response_header_bytes,
        )
        if any(isinstance(value, bool) or value <= 0 for value in integer_limits):
            raise ValueError("web.open byte and redirect limits must be positive")
        if self.max_redirects > 10:
            raise ValueError("web.open redirect limit is unreasonably high")
        if self.max_content_length_bytes > self.max_transfer_payload_bytes:
            raise ValueError("Content-Length limit cannot exceed transfer limit")
        if self.max_parser_bytes > self.max_decompressed_bytes:
            raise ValueError("parser limit cannot exceed decompression limit")
        for timeout in (
            self.connect_timeout_seconds,
            self.read_timeout_seconds,
            self.per_request_timeout_seconds,
            self.total_timeout_seconds,
        ):
            if isinstance(timeout, bool) or not math.isfinite(timeout) or timeout <= 0:
                raise ValueError("web.open timeouts must be finite and positive")
        if self.total_timeout_seconds < self.connect_timeout_seconds:
            raise ValueError("total timeout cannot be below connect timeout")
        if self.per_request_timeout_seconds < self.connect_timeout_seconds:
            raise ValueError("per-request timeout cannot be below connect timeout")


@dataclass(frozen=True, slots=True)
class PublicWebTarget:
    normalized_url: str
    scheme: str
    hostname: str
    port: int
    request_target: str
    approved_ip: str
    source_identity_ref: str


class DnsResolver(Protocol):
    """Managed DNS isolation boundary; implementations must enforce ``deadline``."""

    bounded_execution: bool
    resolver_ref: str

    def resolve(
        self,
        hostname: str,
        port: int,
        *,
        deadline: float,
    ) -> Iterable[str]: ...


DnsResolverCallable = Callable[[str, int], Iterable[str]]


_HOST_LABEL = re.compile(r"^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$", re.I)


def normalize_public_url(url: str) -> tuple[str, str, str, int, str]:
    if not isinstance(url, str) or url != url.strip() or not url:
        raise WebPolicyError("llm.web_open.url_invalid", stage=WebFailureStage.URL_POLICY)
    if len(url) > 4096 or any(ord(character) < 32 for character in url):
        raise WebPolicyError("llm.web_open.url_invalid", stage=WebFailureStage.URL_POLICY)
    try:
        parsed = urlsplit(url)
        scheme = parsed.scheme.lower()
        if scheme not in {"http", "https"}:
            raise ValueError("unsupported scheme")
        if parsed.username is not None or parsed.password is not None:
            raise WebPolicyError(
                "llm.web_open.userinfo_forbidden", stage=WebFailureStage.URL_POLICY
            )
        if not parsed.hostname:
            raise ValueError("missing hostname")
        hostname = parsed.hostname.encode("idna").decode("ascii").lower().rstrip(".")
        if not hostname or hostname == "localhost" or hostname.endswith(".localhost"):
            raise WebPolicyError(
                "llm.web_open.local_target_forbidden",
                stage=WebFailureStage.URL_POLICY,
            )
        try:
            literal = ipaddress.ip_address(hostname)
        except ValueError:
            if len(hostname) > 253 or any(
                not _HOST_LABEL.fullmatch(label) for label in hostname.split(".")
            ):
                raise ValueError("invalid hostname") from None
        else:
            _require_public_ip(literal)
        if _authority_has_empty_port(parsed.netloc):
            raise ValueError("empty port")
        explicit_port = parsed.port
        port = explicit_port if explicit_port is not None else (443 if scheme == "https" else 80)
        if not 1 <= port <= 65535:
            raise ValueError("invalid port")
    except WebPolicyError:
        raise
    except (UnicodeError, ValueError) as error:
        raise WebPolicyError(
            "llm.web_open.url_invalid", stage=WebFailureStage.URL_POLICY
        ) from error
    try:
        require_nonfinancial_url(url)
    except FinancialPolicyDenied as error:
        raise WebPolicyError(
            "llm.web_open.financial_policy_denied", stage=WebFailureStage.URL_POLICY
        ) from error
    path = parsed.path or "/"
    request_target = path + (f"?{parsed.query}" if parsed.query else "")
    display_host = f"[{hostname}]" if ":" in hostname else hostname
    default_port = 443 if scheme == "https" else 80
    netloc = display_host if port == default_port else f"{display_host}:{port}"
    normalized = urlunsplit(SplitResult(scheme, netloc, path, parsed.query, ""))
    return normalized, scheme, hostname, port, request_target


def resolve_public_target(
    url: str,
    *,
    resolver: DnsResolver | DnsResolverCallable | None = None,
    deadline: float | None = None,
    monotonic_clock: Callable[[], float] = time.monotonic,
    allow_unbounded_test_resolver: bool = False,
) -> PublicWebTarget:
    normalized, scheme, hostname, port, request_target = normalize_public_url(url)
    if resolver is None:
        raise WebPolicyError(
            "llm.web_open.dns_resolver_unavailable",
            stage=WebFailureStage.DNS_POLICY,
            disposition=WebOpenDisposition.UNSUPPORTED_MEDIA,
        )
    try:
        resolve_method = getattr(resolver, "resolve", None)
        if not callable(resolve_method) and not allow_unbounded_test_resolver:
            raise WebPolicyError(
                "llm.web_open.dns_resolver_unavailable",
                stage=WebFailureStage.DNS_POLICY,
                disposition=WebOpenDisposition.UNSUPPORTED_MEDIA,
            )
        values = (
            resolve_method(
                hostname,
                port,
                deadline=math.inf if deadline is None else deadline,
            )
            if callable(resolve_method)
            else resolver(hostname, port)
        )
        resolved = tuple(dict.fromkeys(str(value) for value in values))
    except (WebPolicyError, WebWorkerOutcomeUnknownError):
        raise
    except Exception as error:
        raise WebPolicyError(
            "llm.web_open.dns_failed",
            stage=WebFailureStage.DNS_POLICY,
            disposition=WebOpenDisposition.NETWORK_FAILED,
            retryable=True,
        ) from error
    if deadline is not None and monotonic_clock() >= deadline:
        raise WebPolicyError(
            "llm.web_open.request_timeout",
            stage=WebFailureStage.DNS_POLICY,
            disposition=WebOpenDisposition.NETWORK_FAILED,
            retryable=True,
        )
    if not resolved:
        raise WebPolicyError(
            "llm.web_open.dns_failed",
            stage=WebFailureStage.DNS_POLICY,
            disposition=WebOpenDisposition.NETWORK_FAILED,
            retryable=True,
        )
    approved: list[ipaddress.IPv4Address | ipaddress.IPv6Address] = []
    for value in resolved:
        try:
            address = ipaddress.ip_address(value)
        except ValueError as error:
            raise WebPolicyError(
                "llm.web_open.dns_response_invalid", stage=WebFailureStage.DNS_POLICY
            ) from error
        _require_public_ip(address, stage=WebFailureStage.DNS_POLICY)
        approved.append(address)
    approved.sort(key=lambda item: (item.version, int(item)))
    selected = str(approved[0])
    identity = hashlib.sha256(normalized.encode("utf-8")).hexdigest()
    return PublicWebTarget(
        normalized_url=normalized,
        scheme=scheme,
        hostname=hostname,
        port=port,
        request_target=request_target,
        approved_ip=selected,
        source_identity_ref=f"web-source:{identity}",
    )


def derive_same_origin_robots_target(page_target: PublicWebTarget) -> PublicWebTarget:
    """Derive ``/robots.txt`` from one already resolved and pinned page target."""

    if not isinstance(page_target, PublicWebTarget):
        raise TypeError("page target must be a PublicWebTarget")
    normalized, scheme, hostname, port, request_target = normalize_public_url(
        page_target.normalized_url
    )
    try:
        approved_address = ipaddress.ip_address(page_target.approved_ip)
    except ValueError as error:
        raise WebPolicyError(
            "llm.web_open.dns_response_invalid",
            stage=WebFailureStage.DNS_POLICY,
        ) from error
    _require_public_ip(approved_address, stage=WebFailureStage.DNS_POLICY)
    if (
        normalized != page_target.normalized_url
        or scheme != page_target.scheme
        or hostname != page_target.hostname
        or port != page_target.port
        or request_target != page_target.request_target
        or str(approved_address) != page_target.approved_ip
    ):
        raise WebPolicyError(
            "llm.web_open.target_authority_invalid",
            stage=WebFailureStage.DNS_POLICY,
        )
    parsed = urlsplit(normalized)
    robots_url = urlunsplit(
        SplitResult(scheme, parsed.netloc, "/robots.txt", "", "")
    )
    robots_normalized, _, _, _, robots_request_target = normalize_public_url(
        robots_url
    )
    identity = hashlib.sha256(robots_normalized.encode("utf-8")).hexdigest()
    return PublicWebTarget(
        normalized_url=robots_normalized,
        scheme=scheme,
        hostname=hostname,
        port=port,
        request_target=robots_request_target,
        approved_ip=page_target.approved_ip,
        source_identity_ref=f"web-source:{identity}",
    )


def _require_public_ip(
    address: ipaddress.IPv4Address | ipaddress.IPv6Address,
    *,
    stage: WebFailureStage = WebFailureStage.URL_POLICY,
) -> None:
    mapped = address.ipv4_mapped if isinstance(address, ipaddress.IPv6Address) else None
    if mapped is not None:
        _require_public_ip(mapped, stage=stage)
        raise WebPolicyError("llm.web_open.ipv4_mapped_forbidden", stage=stage)
    shared = isinstance(address, ipaddress.IPv4Address) and address in ipaddress.ip_network(
        "100.64.0.0/10"
    )
    if shared or not address.is_global:
        raise WebPolicyError("llm.web_open.non_public_target", stage=stage)


def _system_resolver(hostname: str, port: int) -> tuple[str, ...]:
    """Unbounded stdlib primitive retained only for a future isolated worker."""

    return tuple(
        row[4][0]
        for row in socket.getaddrinfo(
            hostname,
            port,
            family=socket.AF_UNSPEC,
            type=socket.SOCK_STREAM,
            proto=socket.IPPROTO_TCP,
        )
    )


class ManagedSystemDnsResolver:
    """Picklable DNS component whose hard deadline is the process supervisor."""

    __slots__ = ()
    bounded_execution = True
    resolver_ref = "workbench.web-dns.system-spawn.v1"

    def resolve(
        self,
        hostname: str,
        port: int,
        *,
        deadline: float,
    ) -> tuple[str, ...]:
        if time.monotonic() >= deadline:
            raise WebPolicyError(
                "llm.web_open.dns_timeout",
                stage=WebFailureStage.DNS_POLICY,
                disposition=WebOpenDisposition.NETWORK_FAILED,
                retryable=True,
            )
        resolved = _system_resolver(hostname, port)
        if time.monotonic() >= deadline:
            raise WebPolicyError(
                "llm.web_open.dns_timeout",
                stage=WebFailureStage.DNS_POLICY,
                disposition=WebOpenDisposition.NETWORK_FAILED,
                retryable=True,
            )
        return resolved


def _authority_has_empty_port(netloc: str) -> bool:
    authority = netloc.rsplit("@", 1)[-1]
    if authority.startswith("["):
        closing = authority.find("]")
        return closing >= 0 and authority[closing + 1 :] == ":"
    return authority.endswith(":")


_CHALLENGE_MARKERS = (
    "captcha",
    "verify you are human",
    "checking your browser",
    "access denied",
    "security challenge",
    "\u9a8c\u8bc1\u7801",
    "\u4eba\u673a\u9a8c\u8bc1",
    "\u8bf7\u5b8c\u6210\u9a8c\u8bc1",
    "\u5b89\u5168\u9a8c\u8bc1",
    "\u8bbf\u95ee\u88ab\u62d2\u7edd",
    "\u30ed\u30dc\u30c3\u30c8\u3067\u306f\u3042\u308a\u307e\u305b\u3093",
    "\u30a2\u30af\u30bb\u30b9\u304c\u62d2\u5426\u3055\u308c\u307e\u3057\u305f",
    "\ub85c\ubd07\uc774 \uc544\ub2d9\ub2c8\ub2e4",
    "\uc811\uadfc\uc774 \uac70\ubd80\ub418\uc5c8\uc2b5\ub2c8\ub2e4",
)


def classify_http_response(
    status_code: int,
    body_preview: str,
) -> tuple[WebOpenDisposition | None, WebFailureStage | None, str | None]:
    preview = body_preview.casefold()
    if status_code in {401, 407}:
        return (
            WebOpenDisposition.AUTHENTICATION_REQUIRED,
            WebFailureStage.HTTP_STATUS,
            "llm.web_open.authentication_required",
        )
    if status_code == 429:
        return (
            WebOpenDisposition.RATE_LIMITED,
            WebFailureStage.HTTP_STATUS,
            "llm.web_open.rate_limited",
        )
    if status_code in {403, 451}:
        if any(marker in preview for marker in _CHALLENGE_MARKERS):
            return (
                WebOpenDisposition.ACCESS_CHALLENGE,
                WebFailureStage.HTTP_STATUS,
                "llm.web_open.access_challenge",
            )
        return (
            WebOpenDisposition.POLICY_REJECTED,
            WebFailureStage.HTTP_STATUS,
            "llm.web_open.access_forbidden",
        )
    if 400 <= status_code:
        return (
            WebOpenDisposition.NETWORK_FAILED,
            WebFailureStage.HTTP_STATUS,
            "llm.web_open.http_failed",
        )
    if any(marker in preview for marker in _CHALLENGE_MARKERS):
        return (
            WebOpenDisposition.ACCESS_CHALLENGE,
            WebFailureStage.HTTP_STATUS,
            "llm.web_open.access_challenge",
        )
    return None, None, None


__all__ = [
    "DirectReadLimitation",
    "DnsResolver",
    "DnsResolverCallable",
    "ManagedSystemDnsResolver",
    "PublicWebTarget",
    "WebFailureStage",
    "WebOpenDisposition",
    "WebOpenLimits",
    "WebPolicyError",
    "classify_http_response",
    "normalize_public_url",
    "resolve_public_target",
]
