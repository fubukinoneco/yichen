from __future__ import annotations

import gzip
import ipaddress
import socket
import ssl
from types import SimpleNamespace

import httpx
import pytest

from core.beichen_hub.multimedia_toolkit import sources
from core.beichen_hub.multimedia_toolkit.runtime import MediaToolError
from core.beichen_hub.multimedia_toolkit.service import MultimediaService


def offline_client(monkeypatch, handler):
    original_client = httpx.Client

    def client(**options):
        assert options["trust_env"] is False
        assert options["follow_redirects"] is False
        return original_client(**options, transport=httpx.MockTransport(handler))

    monkeypatch.setattr(sources.httpx, "Client", client)
    monkeypatch.setattr(socket, "getaddrinfo", lambda host, port, **kwargs: [
        (socket.AF_INET, socket.SOCK_STREAM, socket.IPPROTO_TCP, "", ("93.184.216.34", port)),
    ])


@pytest.fixture
def offline_sockets(monkeypatch):
    # Load the default transport's optional backends before replacing socket.socket.
    httpx.HTTPTransport(trust_env=False).close()
    replies = []
    answers = {}
    name_lookups = []
    connected = []
    requests = []
    tls_hosts = []

    def resolve(host, port, *args, **kwargs):
        try:
            address = ipaddress.ip_address(host)
        except ValueError:
            name_lookups.append((host, port))
            address = ipaddress.ip_address(answers[host].pop(0))
        if address.version == 6:
            return [(socket.AF_INET6, socket.SOCK_STREAM, socket.IPPROTO_TCP, "", (str(address), port, 0, 0))]
        return [(socket.AF_INET, socket.SOCK_STREAM, socket.IPPROTO_TCP, "", (str(address), port))]

    class OfflineSocket:
        def __init__(self, *args):
            pass

        def connect(self, sockaddr):
            connected.append(sockaddr[:2])
            self.reply = replies.pop(0)
            self.request = bytearray()
            requests.append(self.request)

        def settimeout(self, timeout):
            pass

        def setsockopt(self, *args):
            pass

        def send(self, data):
            self.request.extend(data)
            return len(data)

        def recv(self, maximum):
            chunk, self.reply = self.reply[:maximum], self.reply[maximum:]
            return chunk

        def fileno(self):
            return -1

        def close(self):
            pass

    def start_tls(context, sock, *, server_hostname):
        assert context.check_hostname and context.verify_mode == ssl.CERT_REQUIRED
        tls_hosts.append(server_hostname)
        return sock

    monkeypatch.setattr(socket, "getaddrinfo", resolve)
    monkeypatch.setattr(socket, "socket", OfflineSocket)
    monkeypatch.setattr(ssl.SSLContext, "wrap_socket", start_tls)
    return SimpleNamespace(replies=replies, answers=answers, name_lookups=name_lookups,
                           connected=connected, requests=requests, tls_hosts=tls_hosts)


def test_media_dns_rebinding_cannot_change_the_tcp_peer(offline_sockets, tmp_path):
    network = offline_sockets
    network.answers["rebind.test"] = ["93.184.216.34", "127.0.0.1"]
    network.replies.append(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ndata")
    destination = tmp_path / "public.media"

    sources.download_public("https://rebind.test:8443/clip?x=1", destination,
                            cancelled=lambda: False, maximum=100)

    assert network.name_lookups == [("rebind.test", 8443)]
    assert network.connected == [("93.184.216.34", 8443)]
    assert network.tls_hosts == ["rebind.test"]
    assert b"GET /clip?x=1 HTTP/1.1\r\n" in network.requests[0]
    assert b"\r\nhost: rebind.test:8443\r\n" in network.requests[0].lower()
    assert destination.read_bytes() == b"data"


def test_media_rechecks_dns_for_relative_redirect_before_another_connect(offline_sockets, tmp_path):
    network = offline_sockets
    network.answers["rebind.test"] = ["93.184.216.34", "127.0.0.1"]
    network.replies.append(b"HTTP/1.1 302 Found\r\nLocation: /private\r\nContent-Length: 0\r\n\r\n")
    destination = tmp_path / "redirect.media"

    with pytest.raises(MediaToolError) as failure:
        sources.download_public("https://rebind.test/media", destination,
                                cancelled=lambda: False, maximum=100)

    assert failure.value.code == "source_url_denied"
    assert network.name_lookups == [("rebind.test", 443)] * 2
    assert network.connected == [("93.184.216.34", 443)]
    assert not destination.exists()


def test_media_redirects_keep_original_tls_hosts_and_never_forward_cookies(offline_sockets, tmp_path):
    network = offline_sockets
    shared_address = "2606:4700:4700::1111"
    network.answers.update({"first.test": [shared_address], "second.test": [shared_address]})
    network.replies.extend([
        b"HTTP/1.1 302 Found\r\nLocation: https://second.test/clip\r\n"
        b"Set-Cookie: internal=value; Path=/\r\nContent-Length: 0\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ndata",
    ])
    destination = tmp_path / "public.media"

    sources.download_public("https://first.test/clip", destination, cancelled=lambda: False,
                            maximum=100, headers={"Host": "override.test", "Cookie": "private=value"})

    assert network.name_lookups == [("first.test", 443), ("second.test", 443)]
    assert network.connected == [(shared_address, 443)] * 2
    assert network.tls_hosts == ["first.test", "second.test"]
    assert b"\r\nhost: first.test\r\n" in network.requests[0].lower()
    assert b"\r\nhost: second.test\r\n" in network.requests[1].lower()
    assert all(b"\r\ncookie:" not in request.lower() for request in network.requests)
    assert destination.read_bytes() == b"data"


def test_media_connect_fallback_only_uses_addresses_from_the_validated_answer(monkeypatch, tmp_path):
    connected = []
    name_lookups = []
    addresses = ["93.184.216.34", "93.184.216.35"]

    def handler(request):
        connected.append(request.url.host)
        assert request.headers["host"] == "public.test"
        if len(connected) == 1:
            raise httpx.ConnectError("first public peer unavailable", request=request)
        return httpx.Response(200, content=b"data")

    def resolve(host, port, **kwargs):
        name_lookups.append((host, port))
        return [(socket.AF_INET, socket.SOCK_STREAM, socket.IPPROTO_TCP, "", (address, port))
                for address in addresses]

    offline_client(monkeypatch, handler)
    monkeypatch.setattr(socket, "getaddrinfo", resolve)
    destination = tmp_path / "fallback.media"
    sources.download_public("https://public.test/media", destination, cancelled=lambda: False, maximum=100)
    assert name_lookups == [("public.test", 443)]
    assert connected == addresses
    assert destination.read_bytes() == b"data"


def test_public_header_case_aliases_produce_one_wire_value_without_mutating_inputs(monkeypatch):
    monkeypatch.setattr(sources, "validate_public_url", lambda url: None)
    metadata = {"User-Agent": "metadata-agent", "Referer": "https://public.test/page", "Accept-Language": "zh"}
    selected = {"user-agent": "format-agent", "referer": "https://public.test/format", "Cookie": "private", "Authorization": "Bearer private"}
    actual = sources._public_headers({**metadata, **selected})
    wire = httpx.Headers(actual)
    assert wire.get_list("user-agent") == ["format-agent"]
    assert wire.get_list("referer") == ["https://public.test/format"]
    assert wire["accept-language"] == "zh"
    assert "cookie" not in wire and "authorization" not in wire
    assert metadata["User-Agent"] == "metadata-agent"
    assert selected["user-agent"] == "format-agent"
    assert all(name == name.lower() for name in actual)


def test_selected_stream_inherits_public_metadata_headers_and_httpx_decodes_gzip(monkeypatch, tmp_path):
    seen = []
    payload = b"bounded public media fixture"

    def handler(request):
        seen.append(request)
        assert request.headers.get_list("user-agent") == ["format-agent"]
        assert request.headers.get_list("referer") == ["https://public.test/page"]
        assert "authorization" not in request.headers and "cookie" not in request.headers
        return httpx.Response(200, headers={"content-encoding": "gzip"}, content=gzip.compress(payload))

    offline_client(monkeypatch, handler)
    source = sources.MediaSources(None, None, tmp_path)
    destination = tmp_path / "stream.media"
    source.platform_media({
        "http_headers": {"User-Agent": "metadata-agent", "Referer": "https://public.test/page"},
        "formats": [{"protocol": "https", "url": "https://public.test/audio", "acodec": "aac", "vcodec": "none", "http_headers": {"user-agent": "format-agent"}}],
    }, destination, SimpleNamespace(is_cancelled=lambda: False))
    assert len(seen) == 1
    assert destination.read_bytes() == payload


def test_caption_headers_override_case_insensitively_without_losing_metadata_referer(monkeypatch, tmp_path):
    def handler(request):
        assert request.headers.get_list("user-agent") == ["caption-agent"]
        assert request.headers.get_list("referer") == ["https://public.test/page"]
        return httpx.Response(200, content=b"WEBVTT\n\n00:00:00.000 --> 00:00:01.000\nReal caption.\n")

    offline_client(monkeypatch, handler)
    source = sources.MediaSources(None, None, tmp_path)
    segments = source.platform_caption({
        "http_headers": {"User-Agent": "metadata-agent", "Referer": "https://public.test/page"},
        "subtitles": {"zh": [{"ext": "vtt", "url": "https://public.test/caption", "http_headers": {"user-agent": "caption-agent"}}]},
    }, "zh", tmp_path / "captions", SimpleNamespace(is_cancelled=lambda: False))
    assert segments and segments[0]["text"] == "Real caption."
    assert not (tmp_path / "captions").exists()


@pytest.mark.parametrize("status", [401, 403])
def test_http_rejection_is_bounded_and_does_not_infer_login_or_echo_source(monkeypatch, tmp_path, status):
    offline_client(monkeypatch, lambda request: httpx.Response(status))
    destination = tmp_path / "failed.media"
    with pytest.raises(MediaToolError) as failure:
        sources.download_public("https://public.test/source?private-query-value", destination, cancelled=lambda: False, maximum=1024)
    assert failure.value.code == "source_access_denied"
    assert f"HTTP {status}" in str(failure.value)
    assert "does not establish that login is required" in str(failure.value)
    assert "private-query-value" not in str(failure.value)
    assert not destination.exists()


def test_media_domain_failure_reaches_standard_handler_output_without_raw_exception(monkeypatch):
    service = object.__new__(MultimediaService)

    def rejected(arguments, context):
        raise MediaToolError("source_access_denied", "The media server rejected this request (HTTP 403).")

    monkeypatch.setattr(service, "read_media", rejected)
    result = service.execute("read_media", {"source": {"url": "https://public.test/source.mp4"}}, SimpleNamespace(is_cancelled=lambda: False))
    assert result == {"status": "error", "code": "source_access_denied", "message": "The media server rejected this request (HTTP 403)."}


def test_public_headers_keep_existing_control_character_and_private_referer_fence(monkeypatch):
    def validate(url):
        if "private.test" in url:
            raise MediaToolError("source_url_denied", "private fixture")

    monkeypatch.setattr(sources, "validate_public_url", validate)
    assert sources._public_headers({
        "Referer": "https://private.test/page", "User-Agent": "safe\r\nInjected: value",
        "Accept-Language": "zh", "Authorization": "private", "Cookie": "private",
    }) == {"accept-language": "zh"}
