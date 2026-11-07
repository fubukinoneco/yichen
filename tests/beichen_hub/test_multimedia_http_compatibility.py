from __future__ import annotations

import gzip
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
    monkeypatch.setattr(sources, "validate_public_url", lambda url: None)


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
