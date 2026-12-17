"""Anonymous, in-memory public media transport. Callers own grants and delivery."""

from __future__ import annotations

import http.client
import io
import ipaddress
import queue
import re
import socket
import ssl
import threading
import time
import unicodedata
from collections.abc import Callable
from dataclasses import dataclass, field
from html.parser import HTMLParser
from urllib.parse import quote, unquote, urljoin, urlsplit, urlunsplit
from urllib.robotparser import RobotFileParser

import certifi
from PIL import Image, ImageOps

from core.browser_security.financial_policy import FinancialPolicyDenied, require_nonfinancial_url
from core.conversation_image_codec import MAX_EDGE, MAX_ORIGINAL_BYTES, MAX_STATIC_PIXELS


IMAGE_LIMIT = 8 * 1024 * 1024
VIDEO_LIMIT = 16 * 1024 * 1024
_HTML_LIMIT = 4 * 1024 * 1024
_ROBOTS_LIMIT = 512 * 1024
_HEADER_LIMIT = 64 * 1024
_WIRE_OVERHEAD = 256 * 1024
_TOTAL_TIMEOUT, _DNS_TIMEOUT, _CONNECT_TIMEOUT, _READ_TIMEOUT = 20.0, 4.0, 4.0, 6.0
_DNS_SLOTS = threading.BoundedSemaphore(4)
_AGENT = "YiChen-LLM-Workbench"  # Keep the existing direct-reader robots identity.
_IMAGE_TYPES = {"image/jpeg": "JPEG", "image/png": "PNG", "image/webp": "WEBP"}
_DOWNLOAD_TYPES = dict.fromkeys(_IMAGE_TYPES, MAX_ORIGINAL_BYTES) | {"video/mp4": VIDEO_LIMIT}
_HTML_TYPES = {"text/html": _HTML_LIMIT, "application/xhtml+xml": _HTML_LIMIT}
_ROBOTS_TYPES = {"text/plain": _ROBOTS_LIMIT}
_HOST_LABEL = re.compile(r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?")
_AUTHORITY = re.compile(r"([^:/@%\[\]]+)(?::443)?")
_PERCENT = re.compile(r"%[0-9a-fA-F]{2}")
_BAD_ESCAPE = re.compile(r"%(?![0-9a-fA-F]{2})")
_AUTH_PATH = re.compile(
    r"(?:^|[/;,&])(?:x-amz-[a-z0-9-]+|x-goog-[a-z0-9-]+|auth(?:key|token)?|"
    r"access[_-]?token|authorization|signature|token|sig|hmac|jwt|api[_-]?key|credential|expires)(?:[=/]|$)",
    re.IGNORECASE | re.ASCII,
)
_LOCAL_NAMES = ("localhost", "local", "internal", "home.arpa", "onion")
_IP4_EXCLUDED = tuple(map(ipaddress.IPv4Network, ("192.0.0.0/24", "192.88.99.0/24")))
_IP6_GLOBAL = ipaddress.IPv6Network("2000::/3")
_IP6_EXCLUDED = tuple(map(ipaddress.IPv6Network, ("2001::/23", "2002::/16", "3fff::/20")))
_IP = ipaddress.IPv4Address | ipaddress.IPv6Address


class PublicMediaError(ValueError):
    """A safe failure code; no URL, content, or underlying exception details."""

    def __init__(self, code: str) -> None:
        super().__init__(code)
        self.code = code


@dataclass(frozen=True, slots=True)
class PublicMedia:
    url: str
    mime_type: str
    name: str
    content: bytes = field(repr=False)


def _unsafe_text(value: str) -> bool:
    return any(char == "\ufffd" or unicodedata.category(char) in {"Cc", "Cf", "Cs"} for char in value)


def canonical_media_url(url: object) -> str:
    """Validate syntax and hard policy only. DNS happens at an authorized GET."""
    if (
        type(url) is not str or not 1 <= len(url) <= 4096
        or any(char.isspace() for char in url) or _unsafe_text(url)
        or any(char in url for char in "?#\\")
    ):
        raise PublicMediaError("url_invalid")
    try:
        parts = urlsplit(url)
        authority = _AUTHORITY.fullmatch(parts.netloc)
        if parts.scheme != "https" or authority is None:
            raise ValueError
        hostname = authority[1].encode("idna").decode("ascii").lower().removesuffix(".")
        labels = hostname.split(".")
        if (
            len(hostname) > 253 or len(labels) < 2 or not labels[-1] or not labels[-1][0].isalpha()
            or any(_HOST_LABEL.fullmatch(label) is None for label in labels)
            or any(hostname == name or hostname.endswith("." + name) for name in _LOCAL_NAMES)
        ):
            raise ValueError
        path = parts.path or "/"
        if not path.startswith("/") or _BAD_ESCAPE.search(path):
            raise ValueError
        decoded = path
        for _ in range(5):
            if (
                decoded.startswith("//") or "\\" in decoded or _unsafe_text(decoded)
                or any(segment in {".", ".."} for segment in decoded.split("/"))
                or _AUTH_PATH.search(decoded)
            ):
                raise ValueError
            if not _PERCENT.search(decoded):
                break
            decoded = unquote(decoded, errors="strict")
        else:
            raise ValueError
        path = _PERCENT.sub(lambda match: match[0].upper(), quote(path, safe="/%:@!$&'()*+,;="))
        result = urlunsplit(("https", hostname, path, "", ""))
        if len(result) > 4096:
            raise ValueError
    except (UnicodeError, ValueError):
        raise PublicMediaError("url_invalid") from None
    try:
        require_nonfinancial_url(result)
    except FinancialPolicyDenied:
        raise PublicMediaError("financial_policy_denied") from None
    return result


def _remaining(deadline: float, maximum: float) -> float:
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise PublicMediaError("timeout")
    return min(remaining, maximum)


def _public_address(address: _IP) -> bool:
    if not address.is_global or address.is_multicast or address.is_reserved or address.is_link_local:
        return False
    if isinstance(address, ipaddress.IPv4Address):
        return not any(address in network for network in _IP4_EXCLUDED)
    return (address.scope_id is None and address.ipv4_mapped is None and address in _IP6_GLOBAL
            and not any(address in network for network in _IP6_EXCLUDED))


def _resolve_public_address(hostname: str, deadline: float) -> _IP:
    deadline = min(deadline, time.monotonic() + _DNS_TIMEOUT)
    # System getaddrinfo has no portable cancellation. Bound the wait and the
    # number of outstanding DNS-only calls; abandoned work cannot open a socket.
    if not _DNS_SLOTS.acquire(blocking=False):
        raise PublicMediaError("dns_unavailable")
    result = queue.Queue(maxsize=1)

    def query() -> None:
        rows = None
        try:
            rows = socket.getaddrinfo(hostname + ".", 443, socket.AF_UNSPEC, socket.SOCK_STREAM, socket.IPPROTO_TCP)
        except Exception:
            pass
        finally:
            _DNS_SLOTS.release()
            result.put_nowait(rows)

    try:
        threading.Thread(target=query, name="public-media-dns", daemon=True).start()
    except RuntimeError:
        _DNS_SLOTS.release()
        raise PublicMediaError("dns_unavailable") from None
    try:
        rows = result.get(timeout=_remaining(deadline, _DNS_TIMEOUT))
    except queue.Empty:
        raise PublicMediaError("timeout") from None
    _remaining(deadline, _DNS_TIMEOUT)
    if not rows:
        raise PublicMediaError("dns_unavailable")
    addresses = []
    try:
        for family, _, _, _, sockaddr in rows:
            address = ipaddress.ip_address(sockaddr[0])
            if (
                family != (socket.AF_INET if address.version == 4 else socket.AF_INET6)
                or sockaddr[1] != 443 or (family == socket.AF_INET6 and sockaddr[3] != 0)
                or not _public_address(address)
            ):
                raise ValueError
            addresses.append(address)
    except (IndexError, TypeError, ValueError):
        raise PublicMediaError("dns_not_public") from None
    return min(addresses, key=lambda address: (address.version, int(address)))


def _tls_context() -> ssl.SSLContext:
    # Use the bundled roots but no environment CA overrides, client identity,
    # or SSLKEYLOGFILE (which create_default_context would honor).
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    context.load_verify_locations(cafile=certifi.where())
    return context


class _ResponseStream(io.RawIOBase):
    """Feed stdlib HTTP framing with an absolute deadline on each TLS read."""

    def __init__(self, stream: ssl.SSLSocket, deadline: float) -> None:
        self.stream = stream
        self.deadline = deadline
        self.wire_limit = _HEADER_LIMIT
        self.wire_bytes = 0

    def readable(self) -> bool:
        return True

    def makefile(self, mode: str) -> io.BufferedReader:
        return io.BufferedReader(self)

    def readinto(self, buffer) -> int:
        budget = self.wire_limit - self.wire_bytes
        if budget < 1:
            raise PublicMediaError("response_too_large")
        self.stream.settimeout(_remaining(self.deadline, _READ_TIMEOUT))
        size = self.stream.recv_into(memoryview(buffer)[:budget])
        self.wire_bytes += size
        return size


def _single_header(response: http.client.HTTPResponse, name: str) -> str | None:
    values = response.headers.get_all(name, [])
    if len(values) > 1:
        raise PublicMediaError("response_invalid")
    return values[0].strip() if values else None


def _read_response(
    stream: ssl.SSLSocket, deadline: float, accepted: dict[str, int], *, robots: bool,
) -> tuple[str, bytes] | None:
    reading = _ResponseStream(stream, deadline)
    with http.client.HTTPResponse(reading, method="GET") as response:
        response.begin()
        if response.headers.defects:
            raise PublicMediaError("response_invalid")
        if robots and response.status in {404, 410}:
            return None
        if robots and response.status != 200:
            code = "robots_denied" if response.status in {401, 403, 407, 451} else "robots_unavailable"
            raise PublicMediaError(code)
        if response.status != 200:
            if 300 <= response.status < 400:
                raise PublicMediaError("redirect_denied")
            if response.status in {401, 403, 407, 451}:
                raise PublicMediaError("access_denied")
            raise PublicMediaError("rate_limited" if response.status == 429 else "http_status")
        encoding = _single_header(response, "Content-Encoding")
        if (encoding is not None and encoding.lower() != "identity") or _single_header(response, "Content-Range") is not None:
            raise PublicMediaError("response_invalid")
        mime = (_single_header(response, "Content-Type") or "").partition(";")[0].strip().lower()
        if mime not in accepted:
            raise PublicMediaError("robots_unavailable" if robots else "unsupported_media_type")
        maximum = accepted[mime]
        length = _single_header(response, "Content-Length")
        transfer = _single_header(response, "Transfer-Encoding")
        if (
            transfer is not None and (transfer.lower() != "chunked" or not response.chunked or length is not None)
            or length is not None and not re.fullmatch(r"[0-9]{1,20}", length)
        ):
            raise PublicMediaError("response_invalid")
        expected = int(length) if length is not None else None
        if expected is not None and expected > maximum:
            raise PublicMediaError("response_too_large")
        reading.wire_limit = _HEADER_LIMIT + maximum + _WIRE_OVERHEAD
        body = bytearray()
        while len(body) <= maximum:
            chunk = response.read1(min(maximum + 1 - len(body), 65536))
            if not chunk:
                break
            body.extend(chunk)
        if len(body) > maximum:
            raise PublicMediaError("response_too_large")
        if expected is not None and len(body) != expected:
            raise PublicMediaError("response_invalid")
        return mime, bytes(body)


def _fetch(
    url: str, address: _IP, context: ssl.SSLContext, accepted: dict[str, int], *,
    check: Callable[[], None], deadline: float, robots: bool = False,
) -> tuple[str, bytes] | None:
    parts = urlsplit(url)
    check()
    connect_deadline = min(deadline, time.monotonic() + _CONNECT_TIMEOUT)
    family = socket.AF_INET if address.version == 4 else socket.AF_INET6
    try:
        tcp = socket.socket(family, socket.SOCK_STREAM, socket.IPPROTO_TCP)
    except OSError:
        raise PublicMediaError("network_failed") from None
    with tcp:
        try:
            tcp.settimeout(_remaining(connect_deadline, _CONNECT_TIMEOUT))
            tcp.connect((str(address), 443))
            peer = tcp.getpeername()
            if ipaddress.ip_address(peer[0]) != address or peer[1] != 443:
                raise PublicMediaError("network_failed")
            tcp.settimeout(_remaining(connect_deadline, _CONNECT_TIMEOUT))
            tls = context.wrap_socket(tcp, server_hostname=parts.hostname)
        except ssl.SSLCertVerificationError:
            raise PublicMediaError("tls_verification_failed") from None
        except TimeoutError:
            raise PublicMediaError("timeout") from None
        except OSError:
            raise PublicMediaError("network_failed") from None
        with tls:
            # A host may revoke the original grant during DNS or handshake.
            # Never turn its exception into a transport or HTTP error.
            check()
            request = (f"GET {parts.path} HTTP/1.1\r\nHost: {parts.netloc}\r\n"
                       f"User-Agent: {_AGENT}/1.0\r\nAccept: {', '.join(accepted)}\r\n"
                       "Accept-Encoding: identity\r\nConnection: close\r\n\r\n").encode("ascii")
            try:
                tls.settimeout(_remaining(deadline, _READ_TIMEOUT))
                tls.sendall(request)
                return _read_response(tls, deadline, accepted, robots=robots)
            except PublicMediaError:
                raise
            except TimeoutError:
                raise PublicMediaError("timeout") from None
            except (http.client.HTTPException, ValueError):
                raise PublicMediaError("response_invalid") from None
            except OSError:
                raise PublicMediaError("network_failed") from None


def _public_get(url: str, accepted: dict[str, int], check: Callable[[], None], deadline: float) -> tuple[str, bytes]:
    check()
    parts = urlsplit(url)
    address = _resolve_public_address(parts.netloc, deadline)
    try:
        context = _tls_context()
    except OSError:
        raise PublicMediaError("tls_verification_failed") from None
    robots_url = urlunsplit(("https", parts.netloc, "/robots.txt", "", ""))
    policy = _fetch(robots_url, address, context, _ROBOTS_TYPES, check=check, deadline=deadline, robots=True)
    if policy is not None:
        try:
            robots = RobotFileParser()
            robots.parse(policy[1].decode("utf-8-sig").splitlines())
            allowed = robots.can_fetch(_AGENT, url)
        except (UnicodeError, ValueError):
            raise PublicMediaError("robots_unavailable") from None
        if not allowed:
            raise PublicMediaError("robots_denied")
    response = _fetch(url, address, context, accepted, check=check, deadline=deadline)
    if response is None:
        raise PublicMediaError("response_invalid")
    return response


def _media_name(url: str, kind: str) -> str:
    suffix = ".png" if kind == "image" else ".mp4"
    name = unquote(urlsplit(url).path.rsplit("/", 1)[-1]).rsplit(".", 1)[0]
    name = "".join(char if char.isalnum() or char in "-_. ()" else "_" for char in name)[:96].strip(" ._")
    if not name or re.fullmatch(r"(?:con|prn|aux|nul|com[0-9\u00b9\u00b2\u00b3]|lpt[0-9\u00b9\u00b2\u00b3])",
                               name.partition(".")[0].strip().lower()):
        name = "public-" + kind
    return name + suffix


class _Candidates(HTMLParser):
    def __init__(self, url: str) -> None:
        super().__init__()
        self.url = url
        self.full_image = urlsplit(url).netloc == "commons.wikimedia.org" and unquote(urlsplit(url).path).startswith("/wiki/File:")
        self.full_image_depth = 0
        self.original: dict[str, str] | None = None
        self.rows: dict[str, dict[str, str]] = {}

    def _candidate(self, value: str, kind: str, title: str, *, original: bool = False) -> None:
        if (
            not value or len(value) > 4096 or _unsafe_text(value) or any(char in value for char in "?#\\")
            or (len(self.rows) >= 8 and not original)
        ):
            return
        try:
            # Do not let urljoin silently invent the authority of a malformed absolute reference.
            url = canonical_media_url(value if urlsplit(value).scheme else urljoin(self.url, value))
        except ValueError:
            return
        # Interactive site approval takes the resolved URL, not a relative link.
        if len(url.encode("utf-8")) > 2048:
            return
        path = urlsplit(url).path.lower()
        if original and (urlsplit(url).netloc != "upload.wikimedia.org" or not path.startswith("/wikipedia/commons/")):
            return
        if path.endswith((".gif", ".svg", ".avif", ".webm", ".ogg", ".ogv", ".mov", ".m3u8")):
            return
        title = " ".join(title.split())[:160]
        item = {"url": url, "kind": kind, "title": title if title and not _unsafe_text(title) else _media_name(url, kind)}
        if original and self.original is None:
            self.original = item
        elif len(self.rows) < 8:
            self.rows.setdefault(url, item)

    def handle_starttag(self, tag, attrs):
        values = {key: value or "" for key, value in attrs}
        title = values.get("alt") or values.get("title", "")
        if self.full_image and tag == "div" and (self.full_image_depth or "fullImageLink" in values.get("class", "").split()):
            self.full_image_depth += 1
        if tag == "a" and self.full_image_depth:
            self._candidate(values.get("href", ""), "image", title, original=True)
        if tag == "img":
            self._candidate(values.get("src", ""), "image", title)
        elif tag == "video":
            self._candidate(values.get("src", ""), "video", title)
        elif tag == "source":
            source = values.get("src", "")
            mime = values.get("type", "").partition(";")[0].strip().lower()
            if mime == "video/mp4" or (not mime and source.lower().endswith(".mp4")):
                self._candidate(source, "video", title)
            elif mime in _IMAGE_TYPES or (not mime and source.lower().endswith((".jpg", ".jpeg", ".png", ".webp"))):
                self._candidate(source, "image", title)
        elif tag == "meta":
            prop = values.get("property", "").lower()
            if prop in {"og:image", "og:image:url", "og:image:secure_url", "og:video", "og:video:url", "og:video:secure_url"}:
                self._candidate(values.get("content", ""), "image" if prop.startswith("og:image") else "video", title)

    def handle_endtag(self, tag):
        if tag == "div" and self.full_image_depth:
            self.full_image_depth -= 1

    def candidates(self) -> list[dict[str, str]]:
        if self.original is None:
            return list(self.rows.values())
        return [self.original, *(item for url, item in self.rows.items() if url != self.original["url"])][:8]


def _finished(check: Callable[[], None], deadline: float) -> None:
    check()
    _remaining(deadline, _TOTAL_TIMEOUT)


def discover_public_media(url: str, *, check: Callable[[], None]) -> list[dict[str, str]]:
    """Project candidates from approved public HTML without fetching any candidate."""
    deadline = time.monotonic() + _TOTAL_TIMEOUT
    url = canonical_media_url(url)
    _, html = _public_get(url, _HTML_TYPES, check, deadline)
    parser = _Candidates(url)
    try:
        parser.feed(html.decode("utf-8-sig", errors="replace"))
        parser.close()
        candidates = parser.candidates()
    except (AssertionError, ValueError):
        raise PublicMediaError("response_invalid") from None
    _finished(check, deadline)
    return candidates


class _LimitedPng(io.BytesIO):
    def write(self, data) -> int:
        if self.tell() + len(data) > IMAGE_LIMIT:
            raise PublicMediaError("response_too_large")
        return super().write(data)


def _as_png(body: bytes, image_type: str, deadline: float) -> bytes:
    try:
        with Image.open(io.BytesIO(body), formats=(image_type,)) as source:
            width, height = source.size
            if min(width, height) < 1 or max(width, height) > MAX_EDGE or width * height > MAX_STATIC_PIXELS:
                raise PublicMediaError("image_dimensions_exceeded")
            if getattr(source, "n_frames", 1) != 1:
                raise PublicMediaError("animated_image_unsupported")
            source.load()
            mode = "RGBA" if "A" in source.getbands() or "transparency" in source.info else "RGB"
            image = ImageOps.exif_transpose(source).convert(mode)
            image.info.clear()
        for edge in (2048, 1600, 1280):
            _remaining(deadline, _TOTAL_TIMEOUT)
            image.thumbnail((edge, edge), Image.Resampling.LANCZOS)
            try:
                with _LimitedPng() as output:
                    image.save(output, format="PNG")
                    return output.getvalue()
            except PublicMediaError as error:
                if error.code != "response_too_large":
                    raise
    except PublicMediaError:
        raise
    except (OSError, EOFError, ValueError, SyntaxError, Image.DecompressionBombError):
        raise PublicMediaError("media_invalid") from None
    raise PublicMediaError("response_too_large")


def has_mp4_signature(content: bytes) -> bool:
    """Same ftyp and brand check as local design video admission, not a codec probe."""
    header = content[:4096]
    size = int.from_bytes(header[:4], "big")
    return (16 <= size <= len(header) and size % 4 == 0 and header[4:8] == b"ftyp"
            and (header[8:12].startswith(b"mp4")
                 or any(header.startswith(b"mp4", offset) for offset in range(16, size, 4))))


def download_public_media(url: str, *, check: Callable[[], None]) -> PublicMedia:
    """Fetch exactly the canonical URL, verify the media, and return owned bytes."""
    deadline = time.monotonic() + _TOTAL_TIMEOUT
    url = canonical_media_url(url)
    mime, body = _public_get(url, _DOWNLOAD_TYPES, check, deadline)
    if mime == "video/mp4":
        if not has_mp4_signature(body):
            raise PublicMediaError("media_invalid")
        result = PublicMedia(url, mime, _media_name(url, "video"), body)
    else:
        result = PublicMedia(url, "image/png", _media_name(url, "image"), _as_png(body, _IMAGE_TYPES[mime], deadline))
    _finished(check, deadline)
    return result
