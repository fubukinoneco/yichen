from __future__ import annotations

import io
import shutil
import socket
import ssl
import subprocess
import threading
import time
from types import SimpleNamespace

import pytest
from PIL import Image

from core.web_search import public_media as media


URL = "https://media.example/image.jpg"
IP = "93.184.216.34"
MP4 = b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isommp41\x00\x00\x00\x08free"


def _reply(status=200, mime="text/plain", body=b"", *, headers=()):
    return (
        f"HTTP/1.1 {status} Substitute\r\nContent-Type: {mime}\r\nContent-Length: {len(body)}\r\n"
        "Connection: close\r\n" + "".join(f"{line}\r\n" for line in headers) + "\r\n"
    ).encode("ascii") + body


def _dns_row(address=IP):
    if ":" in address:
        return (socket.AF_INET6, socket.SOCK_STREAM, socket.IPPROTO_TCP, "", (address, 443, 0, 0))
    return (socket.AF_INET, socket.SOCK_STREAM, socket.IPPROTO_TCP, "", (address, 443))


def _check():
    pass


@pytest.fixture(scope="module")
def _test_cert(tmp_path_factory):
    openssl = shutil.which("openssl")
    if openssl is None:
        pytest.skip("OpenSSL CLI required to generate the ephemeral test certificate")
    root = tmp_path_factory.mktemp("public-media-tls")
    cert, key = root / "cert.pem", root / "private-test-key.pem"
    config = root / "openssl.cnf"
    config.write_text("[req]\ndistinguished_name = dn\n[dn]\n", encoding="ascii")
    result = subprocess.run(
        [openssl, "req", "-config", str(config), "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1", "-subj", "/CN=media.example",
         "-addext", "subjectAltName=DNS:media.example", "-out", str(cert), "-keyout", str(key)],
        capture_output=True, timeout=10, check=False,
    )
    assert result.returncode == 0, "Unable to generate synthetic TLS certificate"
    return cert, key


@pytest.fixture
def wire(monkeypatch, _test_cert):
    """Real TLS/HTTP bytes on socketpairs, never real DNS or public addresses."""
    threads = []

    def install(*replies, trust=True):
        cert, key = _test_cert
        dns, connections, requests, names = [], [], [], []
        server_tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        server_tls.load_cert_chain(cert, key)
        server_tls.set_servername_callback(lambda _ssl, name, _ctx: names.append(name))
        client_tls = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        if trust:
            client_tls.load_verify_locations(cafile=str(cert))

        def serve(peer, response):
            with peer:
                peer.settimeout(2)
                try:
                    with server_tls.wrap_socket(peer, server_side=True) as tls:
                        request = bytearray()
                        while not request.endswith(b"\r\n\r\n"):
                            part = tls.recv(4096)
                            if not part:
                                return  # The caller revoked permission after TLS.
                            request.extend(part)
                        requests.append(bytes(request))
                        if callable(response):
                            response(tls)
                        else:
                            tls.sendall(response)
                except OSError:
                    pass  # Deliberate timeout and rejected-certificate cases close the peer.

        class PinnedSocket:
            def __init__(self, family, kind, protocol):
                assert (family, kind, protocol) == (socket.AF_INET, socket.SOCK_STREAM, socket.IPPROTO_TCP)
                self.raw, self.peer = socket.socketpair()

            def connect(self, target):
                response = replies[len(connections)]
                connections.append(target)
                worker = threading.Thread(target=serve, args=(self.peer, response), daemon=True)
                threads.append(worker)
                worker.start()

            def getpeername(self):
                return (IP, 443)

            def __getattr__(self, name):
                return getattr(self.raw, name)

            def __enter__(self):
                return self

            def __exit__(self, *_):
                self.raw.close()

        def resolve(host, port, family, kind, protocol):
            dns.append((host, port, family, kind, protocol))
            return [_dns_row(), _dns_row("2001:4860:4860::8888")]

        monkeypatch.setattr(media, "socket", SimpleNamespace(
            socket=PinnedSocket, getaddrinfo=resolve, AF_INET=socket.AF_INET, AF_INET6=socket.AF_INET6,
            AF_UNSPEC=socket.AF_UNSPEC, SOCK_STREAM=socket.SOCK_STREAM, IPPROTO_TCP=socket.IPPROTO_TCP,
        ))
        monkeypatch.setattr(media, "_tls_context", lambda: client_tls)
        return SimpleNamespace(dns=dns, connections=connections, requests=requests, names=names)

    yield install
    for thread in threads:
        thread.join(timeout=3)
        assert not thread.is_alive()


@pytest.mark.parametrize("value", [
    None, "http://media.example/x.png", "https://user:secret@media.example/x.png",
    "https://media.example:8443/x.png", "https://media.example/x.png?", "https://media.example/x.png#",
    "https://media.example/x.png?signature=secret", "https://media.example/token/secret/x.png",
    "https://media.example/a/%252e%252e/x.png", "https://media.example/a%0dx.png",
    "https://media.example/a%5cx.png", "https://media.example/a%xy.png", "https://media.example/a b.png",
    "https://localhost/x.png", "https://[::ffff:7f00:1]/x.png", "https://127.0.0.1/x.png",
])
def test_canonical_rejects_unsafe_urls_without_echoing_input(value):
    with pytest.raises(media.PublicMediaError) as error:
        media.canonical_media_url(value)
    assert error.value.code == str(error.value) == "url_invalid"


def test_canonical_preserves_wikimedia_path_and_reuses_financial_policy(monkeypatch):
    monkeypatch.setattr(media.socket, "getaddrinfo", lambda *_: pytest.fail("static validation did DNS"))
    assert media.canonical_media_url("HTTPS://UPLOAD.WIKIMEDIA.ORG:443/wikipedia/commons/a/ab/%e5%9b%be_%28a%2B1%29_%25.png") == (
        "https://upload.wikimedia.org/wikipedia/commons/a/ab/%E5%9B%BE_%28a%2B1%29_%25.png"
    )
    with pytest.raises(media.PublicMediaError, match="^financial_policy_denied$"):
        media.canonical_media_url("https://open.alipay.com/image.png")


@pytest.mark.parametrize("blocked", [
    "127.0.0.1", "10.1.1.1", "100.64.0.1", "224.0.0.1", "::ffff:93.184.216.34", "64:ff9b::a00:1", "fe80::1",
])
def test_all_dns_answers_must_be_public(monkeypatch, blocked):
    monkeypatch.setattr(media.socket, "getaddrinfo", lambda *_: [_dns_row(), _dns_row(blocked)])
    monkeypatch.setattr(media.socket, "socket", lambda *_: pytest.fail("mixed DNS led to a connection"))
    with pytest.raises(media.PublicMediaError, match="^dns_not_public$"):
        media.download_public_media(URL, check=_check)


def test_dns_wait_is_bounded_and_never_launches_delayed_http(monkeypatch):
    allow_finish, exited = threading.Event(), threading.Event()

    def slow_dns(*_):
        try:
            assert allow_finish.wait(timeout=2)
            return [_dns_row()]
        finally:
            exited.set()

    monkeypatch.setattr(media, "_DNS_TIMEOUT", 0.025)
    monkeypatch.setattr(media.socket, "getaddrinfo", slow_dns)
    monkeypatch.setattr(media.socket, "socket", lambda *_: pytest.fail("DNS worker was allowed to connect"))
    try:
        start = time.monotonic()
        with pytest.raises(media.PublicMediaError, match="^timeout$"):
            media.download_public_media(URL, check=_check)
        assert time.monotonic() - start < 1.0
    finally:
        allow_finish.set()
        assert exited.wait(timeout=2)


def test_context_disallows_env_ca_key_logging_and_client_identity(monkeypatch):
    monkeypatch.setenv("SSL_CERT_FILE", "no-caller-ca-file")
    monkeypatch.setenv("SSLKEYLOGFILE", "must-not-be-written")
    context = media._tls_context()
    assert context.verify_mode == ssl.CERT_REQUIRED and context.check_hostname
    assert context.keylog_filename is None


def test_pinned_robots_and_media_share_ip_preserving_tls_and_host(wire):
    image = io.BytesIO()
    Image.new("RGB", (2160, 18), "orange").save(image, format="JPEG", comment=b"must not survive")
    robots = b"# long synthetic robots file\n" * 6000 + b"User-agent: *\nDisallow: /private/\n"
    trace = wire(_reply(body=robots), _reply(mime="image/jpeg", body=image.getvalue(), headers=("Set-Cookie: private=ignored",)))
    result = media.download_public_media("https://MEDIA.EXAMPLE:443/image.jpg", check=_check)
    assert (result.url, result.mime_type, result.name) == (URL, "image/png", "image.png")
    assert len(result.content) <= media.IMAGE_LIMIT and b"must not survive" not in result.content
    with Image.open(io.BytesIO(result.content)) as decoded:
        decoded.load()
        assert (decoded.format, decoded.width) == ("PNG", 2048)
    assert trace.dns == [("media.example.", 443, socket.AF_UNSPEC, socket.SOCK_STREAM, socket.IPPROTO_TCP)]
    assert trace.connections == [(IP, 443), (IP, 443)]
    assert trace.names == ["media.example", "media.example"]
    assert [request.splitlines()[0] for request in trace.requests] == [b"GET /robots.txt HTTP/1.1", b"GET /image.jpg HTTP/1.1"]
    for request in trace.requests:
        assert b"\r\nHost: media.example\r\n" in request and b"\r\nAccept-Encoding: identity\r\n" in request
        assert not any(marker in request.lower() for marker in (b"cookie:", b"authorization:", b"referer:", b"private"))


@pytest.mark.parametrize("wrong_host", [False, True])
def test_tls_rejects_an_untrusted_certificate_or_wrong_hostname(wire, wrong_host):
    trace = wire(_reply(status=404), trust=wrong_host)
    url = "https://other.example/image.jpg" if wrong_host else URL
    with pytest.raises(media.PublicMediaError, match="^tls_verification_failed$"):
        media.download_public_media(url, check=_check)
    assert trace.connections == [(IP, 443)] and not trace.requests


@pytest.mark.parametrize(("robots", "code"), [
    (_reply(status=403), "robots_denied"),
    (_reply(body=b"User-agent: *\nAllow: /\n\nUser-agent: YiChen-LLM-Workbench\nDisallow: /image.jpg\n"), "robots_denied"),
    (_reply(status=302, headers=("Location: /public-robots",)), "robots_unavailable"),
    (_reply(mime="text/html"), "robots_unavailable"),
    (_reply(body=b"#" * (512 * 1024 + 1)), "response_too_large"),
], ids=["forbidden", "disallowed", "redirect", "html", "over-budget"])
def test_robots_denial_or_unavailable_never_falls_through(wire, robots, code):
    trace = wire(robots)
    with pytest.raises(media.PublicMediaError, match=f"^{code}$"):
        media.download_public_media(URL, check=_check)
    assert trace.connections == [(IP, 443)]


@pytest.mark.parametrize(("reply", "code"), [
    (_reply(302, headers=("Location: https://else.example/secret",)), "redirect_denied"),
    (_reply(206, "video/mp4", MP4), "http_status"),
    (_reply(200, "text/html", MP4), "unsupported_media_type"),
    (_reply(200, "image/png", MP4), "media_invalid"),
    (_reply(200, "video/mp4", b"not an MP4"), "media_invalid"),
    (_reply(200, "video/mp4", MP4, headers=("Content-Encoding: gzip",)), "response_invalid"),
    (_reply(200, "video/mp4", MP4, headers=("Content-Length: 999",)), "response_invalid"),
    (b"HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: 16777217\r\n\r\n", "response_too_large"),
    (b"HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: 100\r\n\r\n" + MP4, "response_invalid"),
], ids=["redirect", "partial", "mime", "mislabelled", "bad-ftyp", "compressed", "duplicate", "oversized", "truncated"])
def test_download_rejects_redirects_invalid_or_incomplete_responses(wire, reply, code):
    trace = wire(_reply(status=404), reply)
    with pytest.raises(media.PublicMediaError, match=f"^{code}$"):
        media.download_public_media(URL, check=_check)
    assert len(trace.connections) == 2


def test_mp4_complete_chunked_body_stays_exact(wire):
    reply = b"HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nTransfer-Encoding: chunked\r\n\r\n"
    chunk = f"{len(MP4):x}\r\n".encode("ascii") + MP4 + b"\r\n0\r\n\r\n"
    wire(_reply(status=410), reply + chunk)
    result = media.download_public_media("https://media.example/notes.mp4", check=_check)
    assert (result.mime_type, result.name, result.content) == ("video/mp4", "notes.mp4", MP4)


def test_discovery_parses_only_html_and_does_not_fetch_candidates(wire):
    html = b"""<base href='https://unexpected.example'><meta property='og:image' content='/hero.png'>
    <img src='/hero.png' alt='duplicate'><source src='/loop' type='video/mp4'>
    <img alt='relative title' src='gallery/pic.webp'><video src='https://cdn.example/movie.mp4'></video>
    <img src='https://user:secret@cdn.example/private.png'><img src='https:/malformed.png'>
    <img src='https://cdn.example/signed.png?access_token=secret'><img src='/fragment.png#'>"""
    html += b"<img src='" + b"a" * 2030 + b".png'>"
    trace = wire(_reply(status=404), _reply(mime="text/html; charset=utf-8", body=html))
    candidates = media.discover_public_media("https://media.example/page/index", check=_check)
    assert [(row["url"], row["kind"]) for row in candidates] == [
        ("https://media.example/hero.png", "image"), ("https://media.example/loop", "video"),
        ("https://media.example/page/gallery/pic.webp", "image"), ("https://cdn.example/movie.mp4", "video"),
    ]
    assert candidates[2]["title"] == "relative title"
    assert len(trace.connections) == 2 and len(trace.dns) == 1


def test_wikimedia_original_is_first_even_after_eight_thumbnails():
    parser = media._Candidates("https://commons.wikimedia.org/wiki/File:Original.png")
    parser.feed("".join(f"<img src='/thumb{i}.png'>" for i in range(12)) + """
        <div class='fullImageLink'><a href='//upload.wikimedia.org/wikipedia/commons/2/20/Original_%28set%29.png'>
        <img src='/placeholder.png'></a></div>""")
    rows = parser.candidates()
    assert len(rows) == 8
    assert rows[0]["url"] == "https://upload.wikimedia.org/wikipedia/commons/2/20/Original_%28set%29.png"


def test_callback_failure_stops_at_connect_and_at_handoff(wire):
    class Revoked(OSError):
        pass

    trace = wire(_reply(status=404), _reply(200, "video/mp4", MP4))
    witness = Revoked("owner revoked")

    def no_grant():
        raise witness

    with pytest.raises(Revoked) as error:
        media.download_public_media(URL, check=no_grant)
    assert error.value is witness and trace.dns == [] and trace.connections == []

    def before_handoff():
        if len(trace.requests) == 2:
            raise witness

    with pytest.raises(Revoked) as error:
        media.download_public_media(URL, check=before_handoff)
    assert error.value is witness and len(trace.connections) == 2


def test_continuous_trickle_cannot_extend_absolute_deadline(wire, monkeypatch):
    def slow_header(stream):
        for char in _reply(200, "video/mp4", MP4):
            stream.sendall(bytes((char,)))
            time.sleep(0.03)

    monkeypatch.setattr(media, "_TOTAL_TIMEOUT", 0.6)
    trace = wire(_reply(status=404), slow_header)
    start = time.monotonic()
    with pytest.raises(media.PublicMediaError, match="^timeout$"):
        media.download_public_media(URL, check=_check)
    assert time.monotonic() - start < 1.4 and len(trace.connections) == 2
