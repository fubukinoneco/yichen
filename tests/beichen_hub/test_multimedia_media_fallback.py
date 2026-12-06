from __future__ import annotations

import gzip
import json
import socket
from types import SimpleNamespace

import httpx
import pytest

from core.beichen_hub.multimedia_toolkit import sources
from core.beichen_hub.multimedia_toolkit.runtime import MediaToolError


_HTTPX_CLIENT = httpx.Client


@pytest.fixture(autouse=True)
def no_ambient_network(monkeypatch):
    def unexpected(*args, **kwargs):
        raise AssertionError("This contract test must not use DNS or a real HTTP transport.")

    monkeypatch.setattr(socket, "getaddrinfo", unexpected)
    monkeypatch.setattr(sources.httpx, "Client", unexpected)


def _context(cancelled=lambda: False):
    return SimpleNamespace(is_cancelled=cancelled)


def _audio(url, *, abr=64, **overrides):
    return {"protocol": "https", "url": url, "vcodec": "none", "acodec": "aac", "abr": abr, **overrides}


def _offline_client(monkeypatch, handler):
    def client(**options):
        assert options["trust_env"] is False and options["follow_redirects"] is False
        return _HTTPX_CLIENT(**options, transport=httpx.MockTransport(handler))

    monkeypatch.setattr(sources.httpx, "Client", client)


def _public_dns_answer(host, port, **options):
    return [(socket.AF_INET, socket.SOCK_STREAM, socket.IPPROTO_TCP, "", ("93.184.216.34", port))]


@pytest.mark.parametrize("bad_url", [
    "file:///private.wav",
    "ftp://public.test/audio?private-query-value",
    "https:///missing-host",
    "https://user:private-password@public.test/audio",
    "https://public.test:70000/audio",
    "https://public.test:not-a-port/audio",
    "http://localhost/audio",
    "http://nested.localhost./audio",
    "http://127.0.0.1/audio",
    "http://192.168.0.1/audio",
    "http://169.254.169.254/audio",
    "http://[::1]/audio",
    "https://[not-an-address]/audio",
    "https://public.test/audio\nprivate-query-value",
])
def test_static_bad_url_uses_next_metadata_format_without_dns(monkeypatch, tmp_path, bad_url):
    downloaded = []

    def download(url, destination, **options):
        downloaded.append(url)
        assert options["maximum"] == 512 * 1024 * 1024
        assert not options["cancelled"]()
        destination.write_bytes(b"one permitted media stream")

    monkeypatch.setattr(sources, "download_public", download)
    destination = tmp_path / "media"
    metadata = {"formats": [_audio(bad_url, abr=32), _audio("https://public.test/healthy", abr=64)]}
    sources.MediaSources(None, None, tmp_path).platform_media(metadata, destination, _context())
    assert downloaded == ["https://public.test/healthy"]
    assert destination.read_bytes() == b"one permitted media stream"


def test_all_static_bad_urls_keep_denial_code_and_only_report_counts(monkeypatch, tmp_path):
    def unexpected_download(*args, **kwargs):
        raise AssertionError("No rejected candidate may reach the downloader.")

    monkeypatch.setattr(sources, "download_public", unexpected_download)
    destination = tmp_path / "media"
    with pytest.raises(MediaToolError) as failure:
        sources.MediaSources(None, None, tmp_path).platform_media({"formats": [
            _audio("http://127.0.0.1/private-query-value", abr=32),
            _audio("https://user:private-password@public.test/audio", abr=64),
        ]}, destination, _context())
    assert failure.value.code == "source_url_denied"
    assert "2 inspected" in str(failure.value)
    assert "private-query-value" not in str(failure.value)
    assert "private-password" not in str(failure.value)
    assert "127.0.0.1" not in str(failure.value)
    assert not destination.exists()


@pytest.mark.parametrize(("video", "formats", "expected"), [
    (False, [
        _audio("muxed", abr=16, vcodec="h264"),
        _audio("audio-64", abr=64),
        _audio("audio-32-first", abr=32),
        _audio("audio-unknown", abr=None),
        _audio("audio-32-second", abr=32),
    ], ["audio-32-first", "audio-32-second", "audio-64", "audio-unknown", "muxed"]),
    (True, [
        _audio("4k", vcodec="h264", height=2160),
        _audio("720-first", vcodec="h264", height=720),
        _audio("unknown", vcodec="h264"),
        _audio("480", vcodec="h264", height=480),
        _audio("1080", vcodec="h264", height=1080),
        _audio("720-second", vcodec="h264", height=720),
    ], ["720-first", "720-second", "480", "1080", "4k", "unknown"]),
])
def test_preference_order_and_ties_are_stable(monkeypatch, tmp_path, video, formats, expected):
    checked = []

    def reject(url):
        checked.append(url)
        raise MediaToolError("source_url_denied", "static fixture")

    monkeypatch.setattr(sources, "_validate_static_public_url", reject)
    with pytest.raises(MediaToolError, match="inspected platform stream candidates"):
        sources.MediaSources(None, None, tmp_path).platform_media({"formats": formats}, tmp_path / "media", _context(), video=video)
    assert checked == expected


@pytest.mark.parametrize("video", [False, True])
def test_incompatible_formats_are_never_download_candidates(monkeypatch, tmp_path, video):
    checked = []
    monkeypatch.setattr(sources, "_validate_static_public_url", lambda url: checked.append(url))
    monkeypatch.setattr(sources, "download_public", lambda *args, **kwargs: None)
    sources.MediaSources(None, None, tmp_path).platform_media({"formats": [
        None,
        _audio("segmented", protocol="m3u8_native", vcodec="h264"),
        _audio("drm", has_drm=True, vcodec="h264"),
        _audio("no-codec", vcodec="none", acodec="none"),
        _audio(None, vcodec="h264"),
        _audio("https://public.test/healthy", vcodec="h264", height=720),
    ]}, tmp_path / "media", _context(), video=video)
    assert checked == ["https://public.test/healthy"]


def test_static_candidate_limit_does_not_start_or_multiply_downloads(monkeypatch, tmp_path):
    checked = []

    def reject(url):
        checked.append(url)
        raise MediaToolError("source_url_denied", "static fixture")

    def unexpected_download(*args, **kwargs):
        raise AssertionError("The candidate limit must stop before any HTTP request.")

    monkeypatch.setattr(sources, "_validate_static_public_url", reject)
    monkeypatch.setattr(sources, "download_public", unexpected_download)
    limit = sources.MAX_PLATFORM_MEDIA_CANDIDATES
    formats = [_audio(f"https://public.test/private-query-value-{index}", abr=index + 1) for index in range(limit)]
    formats.append(_audio("https://public.test/beyond-limit", abr=limit + 1))
    with pytest.raises(MediaToolError) as failure:
        sources.MediaSources(None, None, tmp_path).platform_media({"formats": formats}, tmp_path / "media", _context())
    assert limit == 32
    assert len(checked) == limit
    assert checked == [item["url"] for item in formats[:limit]]
    assert f"{limit} inspected" in str(failure.value)
    assert f"limit {limit}" in str(failure.value)
    assert "private-query-value" not in str(failure.value)


@pytest.mark.parametrize("error", [
    MediaToolError("source_url_denied", "DNS, private resolution or redirect cannot be classified here."),
    MediaToolError("source_size_limit", "The original size or time limit stopped the stream."),
    MediaToolError("source_redirect_limit", "The redirect limit stopped the stream."),
    MediaToolError("cancelled", "Cancellation stops this source."),
    MediaToolError("unknown_failure", "An unknown failure must not advance."),
    OSError("unknown local or network failure"),
])
def test_download_failures_propagate_without_trying_another_format(monkeypatch, tmp_path, error):
    attempted = []

    def download(url, destination, **options):
        attempted.append(url)
        raise error

    monkeypatch.setattr(sources, "download_public", download)
    with pytest.raises(type(error)) as failure:
        sources.MediaSources(None, None, tmp_path).platform_media({"formats": [
            _audio("https://public.test/first", abr=32), _audio("https://public.test/second", abr=64),
        ]}, tmp_path / "media", _context())
    assert failure.value is error
    assert attempted == ["https://public.test/first"]


@pytest.mark.parametrize(("failure_kind", "code"), [
    (401, "source_access_denied"),
    (403, "source_access_denied"),
    (429, "source_unavailable"),
    ("timeout", "source_unavailable"),
    ("network", "source_unavailable"),
])
def test_http_auth_rate_limit_timeout_and_unknown_network_do_not_fallback(monkeypatch, tmp_path, failure_kind, code):
    seen = []

    def handler(request):
        seen.append(request.url.path)
        if failure_kind == "timeout":
            raise httpx.ReadTimeout("private-query-value", request=request)
        if failure_kind == "network":
            raise httpx.ConnectError("private-query-value", request=request)
        return httpx.Response(failure_kind)

    _offline_client(monkeypatch, handler)
    monkeypatch.setattr(socket, "getaddrinfo", _public_dns_answer)
    destination = tmp_path / "media"
    with pytest.raises(MediaToolError) as failure:
        sources.MediaSources(None, None, tmp_path).platform_media({"formats": [
            _audio("https://public.test/first?private-query-value", abr=32),
            _audio("https://public.test/second", abr=64),
        ]}, destination, _context())
    assert failure.value.code == code
    assert "private-query-value" not in str(failure.value)
    assert seen == ["/first"]
    assert not destination.exists()


@pytest.mark.parametrize("resolution", ["unresolved", "private", "mixed"])
def test_dns_failure_or_private_resolution_does_not_fallback(monkeypatch, tmp_path, resolution):
    lookups = []

    def lookup(host, port, **options):
        lookups.append((host, port))
        if resolution == "unresolved":
            raise socket.gaierror("private-query-value")
        private = (socket.AF_INET, socket.SOCK_STREAM, socket.IPPROTO_TCP, "", ("127.0.0.1", port))
        return [*_public_dns_answer(host, port), private] if resolution == "mixed" else [private]

    monkeypatch.setattr(socket, "getaddrinfo", lookup)
    _offline_client(monkeypatch, lambda request: pytest.fail("Rejected DNS must not reach HTTP."))
    with pytest.raises(MediaToolError) as failure:
        sources.MediaSources(None, None, tmp_path).platform_media({"formats": [
            _audio("https://first.test/audio?private-query-value", abr=32),
            _audio("https://second.test/audio", abr=64),
        ]}, tmp_path / "media", _context())
    assert failure.value.code == "source_url_denied"
    assert lookups == [("first.test", 443)]
    assert "private-query-value" not in str(failure.value)


def test_redirect_security_gate_stops_without_trying_a_second_stream(monkeypatch, tmp_path):
    seen = []

    def handler(request):
        seen.append(request.url.path)
        return httpx.Response(302, headers={"location": "http://127.0.0.1/private-query-value"})

    _offline_client(monkeypatch, handler)
    monkeypatch.setattr(socket, "getaddrinfo", _public_dns_answer)
    destination = tmp_path / "media"
    with pytest.raises(MediaToolError) as failure:
        sources.MediaSources(None, None, tmp_path).platform_media({"formats": [
            _audio("https://public.test/first", abr=32), _audio("https://public.test/second", abr=64),
        ]}, destination, _context())
    assert failure.value.code == "source_url_denied"
    assert seen == ["/first"]
    assert not destination.exists()


def test_decoded_size_gate_stops_without_trying_a_second_stream(monkeypatch, tmp_path):
    seen = []

    def handler(request):
        seen.append(request.url.path)
        return httpx.Response(200, headers={"content-encoding": "gzip"}, content=gzip.compress(b"x" * 65))

    _offline_client(monkeypatch, handler)
    monkeypatch.setattr(socket, "getaddrinfo", _public_dns_answer)
    monkeypatch.setattr(sources, "MAX_MEDIA_BYTES", 64)
    destination = tmp_path / "media"
    with pytest.raises(MediaToolError) as failure:
        sources.MediaSources(None, None, tmp_path).platform_media({"formats": [
            _audio("https://public.test/first", abr=32), _audio("https://public.test/second", abr=64),
        ]}, destination, _context())
    assert failure.value.code == "source_size_limit"
    assert seen == ["/first"]
    assert not destination.exists()


def test_cancellation_after_static_rejection_stops_before_the_next_candidate(monkeypatch, tmp_path):
    cancelled = [False]
    original = sources._validate_static_public_url

    def validate(url):
        try:
            original(url)
        except MediaToolError:
            cancelled[0] = True
            raise

    def unexpected_download(*args, **kwargs):
        raise AssertionError("Cancellation must not start the next download.")

    monkeypatch.setattr(sources, "_validate_static_public_url", validate)
    monkeypatch.setattr(sources, "download_public", unexpected_download)
    with pytest.raises(MediaToolError) as failure:
        sources.MediaSources(None, None, tmp_path).platform_media({"formats": [
            _audio("http://127.0.0.1/bad", abr=32), _audio("https://public.test/healthy", abr=64),
        ]}, tmp_path / "media", _context(lambda: cancelled[0]))
    assert failure.value.code == "cancelled"


def test_already_cancelled_source_does_not_select_or_download(monkeypatch, tmp_path):
    def unexpected(*args, **kwargs):
        raise AssertionError("A cancelled source must not inspect candidates or download.")

    monkeypatch.setattr(sources, "_validate_static_public_url", unexpected)
    monkeypatch.setattr(sources, "download_public", unexpected)
    with pytest.raises(MediaToolError) as failure:
        sources.MediaSources(None, None, tmp_path).platform_media({"formats": [
            _audio("https://public.test/healthy"),
        ]}, tmp_path / "media", _context(lambda: True))
    assert failure.value.code == "cancelled"


@pytest.mark.parametrize(("url", "expected"), [
    ("https://public.test:8443/audio", [("public.test", 8443)]),
    ("https://8.8.8.8:8443/audio", []),
])
def test_public_url_gate_checks_real_dns_port_and_accepts_public_literals(monkeypatch, url, expected):
    validated = []

    def lookup(host, port, **options):
        validated.append((host, port))
        return _public_dns_answer(host, port)

    monkeypatch.setattr(socket, "getaddrinfo", lookup)
    sources.validate_public_url(url)
    assert validated == expected


def test_static_fallback_reuses_one_platform_metadata_snapshot(monkeypatch, tmp_path):
    calls, downloads = [], []
    metadata = {"title": "offline fixture", "availability": "public", "formats": [
        _audio("http://127.0.0.1/bad", abr=32), _audio("https://public.test/healthy", abr=64),
    ]}

    def run(tool, arguments, **options):
        calls.append((tool, arguments))
        return json.dumps(metadata).encode()

    def download(url, destination, **options):
        downloads.append(url)
        destination.write_bytes(b"same metadata stream")

    monkeypatch.setattr(socket, "getaddrinfo", _public_dns_answer)
    monkeypatch.setattr(sources, "download_public", download)
    source = sources.MediaSources(None, SimpleNamespace(run=run), tmp_path)
    monkeypatch.setattr(source, "_node_arguments", lambda: [])
    destination = tmp_path / "media"
    page = "https://www.bilibili.com/video/offline-fixture"
    info = source.materialize({"url": page}, destination, _context())
    source.platform_media(info["platform_metadata"], destination, _context())
    assert len(calls) == 1 and calls[0][0] == "yt_dlp" and calls[0][1][-1] == page
    assert downloads == ["https://public.test/healthy"]
    assert destination.read_bytes() == b"same metadata stream"
