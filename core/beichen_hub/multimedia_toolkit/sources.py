"""Resolve source authority before materializing bytes in the private cache."""

from __future__ import annotations

import base64
import ipaddress
import json
import os
from pathlib import Path
import socket
import stat
import time
from contextlib import ExitStack, contextmanager
from urllib.parse import urljoin, urlparse

import httpx

from ..capabilities.engineering.scope import EngineeringScopeResolver
from ..capabilities.provider import ToolExecutionContext
from ..contracts import AttachmentContentPart, AttachmentLocatorKind, AttachmentMediaType
from .runtime import MediaRuntime, MediaToolError, check_cancelled, sha256_file
from .subtitles import parse_subtitles


MAX_MEDIA_BYTES = 512 * 1024 * 1024
MAX_SUBTITLE_BYTES = 8 * 1024 * 1024
MAX_PLATFORM_MEDIA_CANDIDATES = 32
_MEDIA_EXTENSIONS = {".mp4", ".m4v", ".mov", ".mkv", ".webm", ".avi", ".wav", ".mp3", ".m4a", ".ogg", ".flac", ".aac"}
_PLATFORM_HOSTS = {"youtube.com", "youtu.be", "bilibili.com", "b23.tv"}
_PUBLIC_URL_REQUIRED = "Media source must be a resolvable public HTTP(S) URL, not a local or private-network address."


def _public_address(address: ipaddress.IPv4Address | ipaddress.IPv6Address) -> bool:
    if isinstance(address, ipaddress.IPv6Address):
        if address.scope_id is not None:
            return False
        if address.ipv4_mapped is not None:
            address = address.ipv4_mapped
    return address.is_global and not address.is_multicast and not address.is_reserved


def _validate_static_public_url(value: str) -> None:
    """Reject only URL failures identifiable without DNS or HTTP requests."""
    try:
        parsed = urlparse(value)
        if (parsed.username is not None or parsed.password is not None
                or any(ord(character) < 32 for character in value)):
            raise MediaToolError("source_url_denied", "Media URLs cannot contain credentials or control characters.")
        # Reading port validates its syntax without resolving the hostname.
        _ = parsed.port
        hostname = (parsed.hostname or "").lower().rstrip(".")
        if (parsed.scheme not in {"http", "https"} or not hostname
                or hostname == "localhost" or hostname.endswith(".localhost")):
            raise ValueError("not a public HTTP(S) URL")
        try:
            address = ipaddress.ip_address(hostname)
        except ValueError:
            return
        if not _public_address(address):
            raise ValueError("non-public literal address")
    except ValueError as exc:
        raise MediaToolError("source_url_denied", _PUBLIC_URL_REQUIRED) from exc


def _resolve_public_url(value: str) -> tuple[httpx.URL, tuple[str, ...]]:
    _validate_static_public_url(value)
    try:
        url = httpx.URL(value)
        host = url.raw_host.decode("ascii")
        normalized = host.lower().rstrip(".")
        if (url.scheme not in {"http", "https"} or url.userinfo or not normalized
                or normalized == "localhost" or normalized.endswith(".localhost")):
            raise ValueError("not a public HTTP(S) URL")
        try:
            addresses = (ipaddress.ip_address(host),)
        except ValueError:
            port = url.port if url.port is not None else (443 if url.scheme == "https" else 80)
            addresses = tuple(ipaddress.ip_address(item[4][0]) for item in
                              socket.getaddrinfo(host, port, type=socket.SOCK_STREAM))
        if not addresses or any(not _public_address(address) for address in addresses):
            raise ValueError("non-public address in DNS answer")
        return url, tuple(dict.fromkeys(str(address) for address in addresses))
    except (httpx.InvalidURL, OSError, ValueError) as exc:
        raise MediaToolError("source_url_denied", _PUBLIC_URL_REQUIRED) from exc


def validate_public_url(value: str) -> None:
    _resolve_public_url(value)


def _public_headers(headers: dict | None) -> dict[str, str]:
    allowed = {"user-agent", "referer", "accept", "accept-language"}
    result = {}
    for key, value in (headers or {}).items():
        if (not isinstance(key, str) or key.lower() not in allowed or not isinstance(value, str)
                or len(value) > 8192 or any(ord(character) < 32 or ord(character) > 126 for character in value)):
            continue
        if key.lower() == "referer":
            try:
                validate_public_url(value)
            except MediaToolError:
                continue
        result[key.lower()] = value
    return result


@contextmanager
def _stream_public_hop(value: str, headers: dict[str, str], *, cancelled, deadline: float):
    url, addresses = _resolve_public_url(value)
    # Isolate pools and cookies by hop: a different origin may share the same IP.
    with httpx.Client(trust_env=False, timeout=20.0, follow_redirects=False) as client:
        for index, address in enumerate(addresses):
            check_cancelled(cancelled)
            timeout = _download_time_remaining(deadline)
            literal = f"[{address}]" if ":" in address else address
            with ExitStack() as stack:
                try:
                    # The socket sees only a validated IP; HTTP and TLS still see
                    # the original authority (including certificate hostname checks).
                    response = stack.enter_context(client.stream(
                        "GET", url.copy_with(host=literal),
                        headers={**headers, "host": url.netloc.decode("ascii")},
                        extensions={"sni_hostname": url.raw_host.decode("ascii")},
                        timeout=min(20.0, timeout),
                    ))
                except (httpx.ConnectError, httpx.ConnectTimeout):
                    if index == len(addresses) - 1:
                        raise
                    continue
                yield response
                return


def _download_time_remaining(deadline: float) -> float:
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise MediaToolError("source_deadline", "Media download exceeded its time bound.")
    return remaining


def download_public(
    value: str,
    destination: Path,
    *,
    cancelled,
    maximum: int,
    headers: dict | None = None,
    deadline: float | None = None,
    identity_only: bool = False,
    allowed_hosts: frozenset[str] | None = None,
    expected_bytes: int | None = None,
) -> None:
    current = value
    deadline = min(deadline, time.monotonic() + 180) if deadline is not None else time.monotonic() + 180
    owned = False
    request_headers = _public_headers(headers)
    if identity_only:
        request_headers["accept-encoding"] = "identity"
    try:
        for _ in range(6):
            check_cancelled(cancelled)
            _download_time_remaining(deadline)
            if allowed_hosts is not None:
                _validate_static_public_url(current)
                parsed = urlparse(current)
                if parsed.scheme != "https" or parsed.port not in {None, 443} or parsed.hostname not in allowed_hosts:
                    raise MediaToolError("source_url_denied", "Media URL is outside the permitted HTTPS hosts.")
            with _stream_public_hop(current, request_headers, cancelled=cancelled, deadline=deadline) as response:
                check_cancelled(cancelled)
                _download_time_remaining(deadline)
                if response.status_code in {301, 302, 303, 307, 308}:
                    location = response.headers.get("location")
                    if not location:
                        raise MediaToolError("source_unavailable", "Media redirect has no destination.")
                    current = urljoin(current, location)
                    continue
                if response.status_code in {401, 403}:
                    raise MediaToolError("source_access_denied", f"The media server rejected this request (HTTP {response.status_code}); this response alone does not establish that login is required. Browser credentials are not used.")
                response.raise_for_status()
                if identity_only and (response.status_code != 200
                        or response.headers.get("content-encoding", "identity").strip().lower() != "identity"):
                    raise MediaToolError("source_unavailable", "Expected a complete, unencoded media response.")
                length = response.headers.get("content-length")
                if length is not None and (
                    not length.isascii() or not length.isdecimal()
                    or len(length) > 20 or int(length) > maximum
                ):
                    raise MediaToolError("source_size_limit", "Media exceeds the bounded input size.")
                if length is not None and expected_bytes is not None and int(length) != expected_bytes:
                    raise MediaToolError("source_changed", "Media length differs from its expected size.")
                written = 0
                with destination.open("xb") as stream:
                    owned = True
                    # Iterate raw socket chunks so a compressed body cannot inflate,
                    # and a trickle cannot postpone the deadline until a buffer fills.
                    chunks = response.iter_raw() if identity_only else response.iter_bytes(65536)
                    for chunk in chunks:
                        check_cancelled(cancelled)
                        _download_time_remaining(deadline)
                        written += len(chunk)
                        if written > maximum:
                            raise MediaToolError("source_size_limit", "Media download exceeded its input size bound.")
                        if expected_bytes is not None and written > expected_bytes:
                            raise MediaToolError("source_changed", "Media length differs from its expected size.")
                        stream.write(chunk)
                check_cancelled(cancelled)
                _download_time_remaining(deadline)
                if (expected_bytes is not None and written != expected_bytes
                        or identity_only and length is not None and written != int(length)):
                    raise MediaToolError("source_changed", "Media length differs from its expected size.")
                return
        raise MediaToolError("source_redirect_limit", "Too many media redirects.")
    except httpx.HTTPError as exc:
        if owned:
            destination.unlink(missing_ok=True)
        raise MediaToolError("source_unavailable", "The permitted public media source could not be downloaded.") from exc
    except BaseException:
        if owned:
            destination.unlink(missing_ok=True)
        raise


class MediaSources:
    def __init__(self, resolver: EngineeringScopeResolver, runtime: MediaRuntime, project_root: Path) -> None:
        self.resolver, self.runtime, self.project_root = resolver, runtime, project_root
        self._node_cache: list[str] | None = None

    def _copy(self, source: Path, destination: Path, *, cancelled, maximum: int) -> None:
        source = source.absolute()
        EngineeringScopeResolver._validate_existing_chain(source, Path(source.anchor))
        before = source.stat(follow_symlinks=False)
        if not stat.S_ISREG(before.st_mode) or before.st_size > maximum:
            raise MediaToolError("source_size_limit", "Source is not a regular bounded media file.")
        with source.open("rb") as reader, destination.open("xb") as writer:
            opened = os.fstat(reader.fileno())
            if (before.st_dev, before.st_ino) != (opened.st_dev, opened.st_ino):
                raise MediaToolError("source_changed", "The source changed while establishing its read authority.")
            total = 0
            for chunk in iter(lambda: reader.read(65536), b""):
                check_cancelled(cancelled)
                total += len(chunk)
                if total > maximum:
                    raise MediaToolError("source_size_limit", "Media exceeds the bounded input size.")
                writer.write(chunk)
            after = os.fstat(reader.fileno())
            if (opened.st_size, opened.st_mtime_ns) != (after.st_size, after.st_mtime_ns) or total != opened.st_size:
                raise MediaToolError("source_changed", "Source bytes changed while they were copied.")

    def _attachment(self, reference: str, context: ToolExecutionContext):
        event = context.trigger_event or context.root_event
        if (event is None or event.source != context.source or event.actor != context.actor
                or event.session != context.session
                or context.trigger_event is None and event.event_id != context.event_id):
            raise MediaToolError("attachment_scope_denied", "Attachment input requires the trusted current conversation event.")
        matches = [part.attachment for part in event.payload.content
                   if isinstance(part, AttachmentContentPart) and part.attachment.attachment_id == reference]
        if len(matches) != 1 or matches[0].media_type not in {AttachmentMediaType.AUDIO, AttachmentMediaType.VIDEO, AttachmentMediaType.FILE}:
            raise MediaToolError("attachment_unavailable", "Use the exact audio, video or file attachment_id from the current conversation.")
        if matches[0].media_type == AttachmentMediaType.VIDEO:
            # Import lazily: the connector exporter uses this module's HTTP transport.
            from ..connectors.napcat_video import VIDEO_UNVERIFIED, qq_attachment_proof

            _, videos = qq_attachment_proof(event, event.payload.content)
            if videos.get(reference) == VIDEO_UNVERIFIED:
                raise MediaToolError("attachment_unavailable", "QQ video has no verified source attachment.")
        return matches[0]

    def materialize(self, source: dict, destination: Path, context: ToolExecutionContext,
                    *, maximum: int = MAX_MEDIA_BYTES, platform: bool = True) -> dict:
        cancelled = context.is_cancelled
        if "path" in source:
            with self.resolver.operation(context) as use:
                target = self.resolver.resolve(source["path"], context.control_mode)
                self._copy(target.path, destination, cancelled=cancelled, maximum=maximum)
                self.resolver.directory_access.finish_use(use, successful=True)
            return {"kind": "authorized_file", "display_name": target.path.name}
        if "attachment_id" in source:
            attachment = self._attachment(source["attachment_id"], context)
            if attachment.size_bytes is not None and attachment.size_bytes > maximum:
                raise MediaToolError("source_size_limit", "Attachment exceeds the bounded input size.")
            locators = [item for item in attachment.locators if item.kind in {
                AttachmentLocatorKind.LOCAL_PATH, AttachmentLocatorKind.BASE64, AttachmentLocatorKind.URL}]
            if len(locators) != 1:
                raise MediaToolError("attachment_locator_unsupported", "Attachment needs exactly one materialized local, inline, or public URL source; provider references are not paths.")
            locator = locators[0]
            if locator.kind == AttachmentLocatorKind.LOCAL_PATH:
                self._copy(Path(locator.value), destination, cancelled=cancelled, maximum=maximum)
            elif locator.kind == AttachmentLocatorKind.BASE64:
                data = base64.b64decode(locator.value, validate=True)
                if len(data) > maximum:
                    raise MediaToolError("source_size_limit", "Inline media exceeds the bounded input size.")
                destination.write_bytes(data)
            else:
                download_public(locator.value, destination, cancelled=cancelled, maximum=maximum)
            if attachment.size_bytes is not None and destination.stat().st_size != attachment.size_bytes:
                raise MediaToolError("source_changed", "Attachment length differs from its trusted reference.")
            return {"kind": "attachment", "attachment_id": attachment.attachment_id,
                    "display_name": attachment.filename or "media attachment"}
        value = source["url"]
        _validate_static_public_url(value)
        host = (urlparse(value).hostname or "").lower().rstrip(".")
        if platform and any(host == item or host.endswith("." + item) for item in _PLATFORM_HOSTS):
            validate_public_url(value)
            return self._platform(value, context)
        if platform and Path(urlparse(value).path).suffix.lower() not in _MEDIA_EXTENSIONS:
            validate_public_url(value)
            raise MediaToolError("source_platform_unsupported", "Use a direct public media URL or a supported public YouTube/Bilibili page; arbitrary web pages and playlists are not media.")
        download_public(value, destination, cancelled=cancelled, maximum=maximum)
        return {"kind": "public_url", "display_name": Path(urlparse(value).path).name or "public media"}

    def _node_arguments(self) -> list[str]:
        if self._node_cache is not None:
            return list(self._node_cache)
        published_pin = self.project_root / "dependency-sources" / "node-windows-x86_64.json"
        pin_path = published_pin if published_pin.is_file() else self.project_root / "third_party" / "node" / "windows-x86_64.json"
        try:
            pin = json.loads(pin_path.read_text(encoding="utf-8"))
            for key in ("release_directory", "source_directory"):
                relative = Path(pin[key])
                if relative.is_absolute() or ".." in relative.parts:
                    continue
                node = self.project_root / relative / "node.exe"
                expected = next(item["sha256"] for item in pin["files"] if item["path"] == "node.exe")
                EngineeringScopeResolver._validate_existing_chain(node, self.project_root)
                if node.is_file() and sha256_file(node) == expected:
                    self._node_cache = ["--js-runtimes", f"node:{node}"]
                    return list(self._node_cache)
        except (OSError, ValueError, KeyError, TypeError, StopIteration):
            pass
        self._node_cache = []
        return []

    def _platform(self, url: str, context: ToolExecutionContext) -> dict:
        arguments = ["--ignore-config", "--no-config-locations", "--no-plugin-dirs", "--no-cache-dir",
            "--no-update", "--no-remote-components", "--no-js-runtimes", *self._node_arguments(),
            "--no-playlist", "--no-mark-watched", "--no-exec", "--no-sponsorblock",
            "--proxy", "", "--xff", "never", "--socket-timeout", "15", "--retries", "0",
            "--extractor-retries", "0", "--skip-download", "--dump-single-json", "--", url]
        try:
            metadata = json.loads(self.runtime.run("yt_dlp", arguments, cancelled=context.is_cancelled, timeout=90))
        except (ValueError, TypeError) as exc:
            raise MediaToolError("platform_metadata_invalid", "Platform returned invalid bounded media metadata.") from exc
        if metadata.get("_type", "video") != "video" or metadata.get("is_live") or metadata.get("live_status") in {"is_live", "is_upcoming"}:
            raise MediaToolError("platform_source_unsupported", "Live, upcoming and multi-item platform sources are not fixed reading materials.")
        if metadata.get("availability") not in {None, "public", "unlisted"}:
            raise MediaToolError("source_access_denied", "Platform media is not available without authentication.")
        return {"kind": "public_platform", "display_name": str(metadata.get("title") or "public platform media")[:256],
                "platform_metadata": metadata, "javascript_runtime_available": bool(self._node_arguments())}

    def platform_caption(self, metadata: dict, language: str, destination: Path, context) -> list[dict] | None:
        last_error = None
        for key, origin in (("subtitles", "platform_subtitle"), ("automatic_captions", "platform_automatic_caption")):
            catalog = metadata.get(key, {})
            if not isinstance(catalog, dict):
                continue
            preferred = sorted(catalog, key=lambda item: (not (item == language or item.startswith(language + "-")), item))
            for tag in preferred:
                choices = sorted(catalog[tag], key=lambda item: {"vtt": 0, "srt": 1, "json3": 2, "json": 3}.get(item.get("ext"), 9))
                for item in choices:
                    if item.get("ext") not in {"vtt", "srt", "json3", "json"} or not isinstance(item.get("url"), str):
                        continue
                    try:
                        download_public(item["url"], destination, cancelled=context.is_cancelled, maximum=MAX_SUBTITLE_BYTES,
                                        headers={**metadata.get("http_headers", {}), **item.get("http_headers", {})})
                        segments = parse_subtitles(destination.read_bytes(), origin=origin)
                        if segments:
                            for segment in segments:
                                segment["subtitle_language"] = tag
                            return segments
                    except MediaToolError as exc:
                        if exc.code == "cancelled":
                            raise
                        last_error = exc
                    finally:
                        destination.unlink(missing_ok=True)
        if last_error is not None:
            raise last_error
        return None

    def platform_media(self, metadata: dict, destination: Path, context, *, video: bool = False) -> None:
        check_cancelled(context.is_cancelled)
        formats = [item for item in metadata.get("formats", []) if isinstance(item, dict) and item.get("protocol") in {"https", "http"}
                   and isinstance(item.get("url"), str) and not item.get("has_drm")
                   and item.get("vcodec" if video else "acodec") not in {None, "none"}]
        if not formats:
            raise MediaToolError("platform_stream_unavailable", "No permitted direct public media stream is available; segmented, DRM and login-only streams are not bypassed.")

        def preference(item):
            if video:
                height = item.get("height") or 0
                return (0, -height) if 0 < height <= 720 else (1, height or float("inf"))
            return (item.get("vcodec") not in {None, "none"}, item.get("abr") or item.get("tbr") or float("inf"))

        rejected = 0
        for selected in sorted(formats, key=preference)[:MAX_PLATFORM_MEDIA_CANDIDATES]:
            check_cancelled(context.is_cancelled)
            # Only the no-I/O check may advance; DNS and download failures remain final.
            try:
                _validate_static_public_url(selected["url"])
            except MediaToolError as exc:
                if exc.code != "source_url_denied":
                    raise
                rejected += 1
                continue
            download_public(selected["url"], destination, cancelled=context.is_cancelled, maximum=MAX_MEDIA_BYTES,
                            headers={**metadata.get("http_headers", {}), **selected.get("http_headers", {})})
            return
        check_cancelled(context.is_cancelled)
        raise MediaToolError("source_url_denied", f"No permitted public media URL among {rejected} inspected platform stream candidates (limit {MAX_PLATFORM_MEDIA_CANDIDATES}); each inspected URL failed static validation.")
