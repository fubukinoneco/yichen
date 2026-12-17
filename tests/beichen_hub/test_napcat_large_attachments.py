from __future__ import annotations

import asyncio
import hashlib
import stat
import struct
import threading
import time
import tracemalloc
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace

import httpx
import pytest

from core.beichen_hub.connectors import NapCatQQConnector, NapCatSettingsStore, OneBotReverseWebSocketServer
from core.beichen_hub.connectors import onebot_server as onebot
from core.beichen_hub.connectors.napcat_attachment import (
    MAX_QQ_ATTACHMENT_BYTES,
    MAX_QQ_INLINE_ATTACHMENT_BYTES,
    QQ_ATTACHMENT_REFERENCE_ONLY,
    NapCatAttachmentError,
    NapCatAttachmentExporter,
)
from core.beichen_hub.contracts import HubRunStatus, SubmissionResult, new_run_id
from core.beichen_hub.information_control.adapters import LegacyInboundEventAdapter
from core.beichen_hub.multimedia_toolkit import sources
from core.beichen_hub.multimedia_toolkit.runtime import MediaToolError
from core.beichen_hub.prompting.content_adapter import CurrentContentAdapter


_GROUP_FILE_ID = "/427580c7-b209-4060-b7f2-4057aa69d9e4"
_FILE_URL = "https://qq-export.test/file?signature=not-for-model-or-logs"
_IMAGE_URL = "https://multimedia.nt.qq.com.cn/download?fileid=synthetic"
_CHUNK = bytes(range(256)) * 256


def _server(directory: Path, *, visual_limit: int = 5 * 1024**2):
    submitted = []

    def submit(event):
        submitted.append(event)
        return SubmissionResult(
            event_id=event.event_id, run_id=new_run_id(), accepted=True, scheduled=True,
            current_status=HubRunStatus.QUEUED,
        )

    server = OneBotReverseWebSocketServer(
        connector=NapCatQQConnector(),
        settings_store=NapCatSettingsStore(directory / "napcat", route_provider=lambda: []),
        claim_responses=lambda **kwargs: (), ack_response=lambda *args, **kwargs: None,
        nack_response=lambda *args, **kwargs: None, artifact_dir=directory / "artifacts",
        artifact_max_inline_bytes=visual_limit,
    )
    server._submit_event = submit
    return server, submitted


def _event(kind, data, *, group=False):
    result = {
        "post_type": "message", "message_type": "private", "message_id": 92312,
        "user_id": 20001, "self_id": 30002, "time": 1,
        "message": [
            {"type": "text", "data": {"text": "before"}},
            {"type": kind, "data": data},
            {"type": "text", "data": {"text": "after"}},
        ],
    }
    if group:
        result.update({"message_type": "group", "group_id": 40003})
    return result


def _body(kind):
    if kind == "image":
        width, height = 4096, 8533
        payload_bytes = width * height * 3
        header = (
            struct.pack("<2sIHHI", b"BM", 54 + payload_bytes, 0, 0, 54)
            + struct.pack("<IIIHHIIIIII", 40, width, height, 1, 24, 0, payload_bytes, 0, 0, 0, 0)
        )
        return header, payload_bytes, b""
    payload_bytes = 100 * 1024**2
    header = bytearray(b"%PDF-1.7\n%\xff\xff\xff\xff\n")
    offsets = []
    objects = (
        b"<< /Type /Catalog /Pages 2 0 R >>\n",
        b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>\n",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] >>\n",
        f"<< /Length {payload_bytes} >>\nstream\n".encode("ascii"),
    )
    for number, value in enumerate(objects, 1):
        offsets.append(len(header))
        header.extend(f"{number} 0 obj\n".encode("ascii") + value)
        if number < len(objects):
            header.extend(b"endobj\n")
    trailer = bytearray(b"\nendstream\nendobj\n")
    xref = len(header) + payload_bytes + len(trailer)
    trailer.extend(b"xref\n0 5\n0000000000 65535 f \n")
    trailer.extend("".join(f"{offset:010} 00000 n \n" for offset in offsets).encode("ascii"))
    trailer.extend(f"trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n".encode("ascii"))
    return bytes(header), payload_bytes, bytes(trailer)


@contextmanager
def _loopback_http(monkeypatch, url, header, count, trailer):
    total = len(header) + count + len(trailer)
    digest = hashlib.sha256()
    complete = threading.Event()

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            assert self.headers["accept-encoding"] == "identity"
            self.send_response(200)
            self.send_header("Content-Length", str(total))
            self.end_headers()
            pieces, remainder = divmod(count, len(_CHUNK))
            self.wfile.write(header)
            digest.update(header)
            for _ in range(pieces):
                self.wfile.write(_CHUNK)
                digest.update(_CHUNK)
            for part in (_CHUNK[:remainder], trailer):
                self.wfile.write(part)
                digest.update(part)
            complete.set()

        def log_message(self, *_args):
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as listener:
        port = listener.server_port

        def route_fixture_only(value):
            assert value == url
            return httpx.URL(value).copy_with(scheme="http", port=port), ("127.0.0.1",)

        # Exercise real HTTP reads without relaxing the production SSRF boundary.
        # Other tests below and the multimedia suite exercise real URL validation.
        monkeypatch.setattr(sources, "_resolve_public_url", route_fixture_only)
        thread = threading.Thread(target=listener.serve_forever, daemon=True)
        thread.start()
        try:
            yield total, digest, complete
        finally:
            listener.shutdown()
            thread.join(timeout=2)


@pytest.mark.parametrize("kind", ["file", "image"])
def test_qq_100_mib_is_streamed_once_and_never_inlined(tmp_path, monkeypatch, kind):
    url = _FILE_URL if kind == "file" else _IMAGE_URL
    with TemporaryDirectory(dir=tmp_path) as temporary, _loopback_http(monkeypatch, url, *_body(kind)) as fixture:
        size, digest, complete = fixture
        server, submitted = _server(Path(temporary))
        requested = []

        async def request(_ws, action, **_kwargs):
            requested.append(action)
            return {"data": {"url": url}}

        server._request_onebot_action = request
        data = {"file": "large.pdf" if kind == "file" else "large.bmp", "file_size": str(size)}
        data.update({"file_id": _GROUP_FILE_ID} if kind == "file" else {"url": url})
        tracemalloc.start()
        try:
            assert asyncio.run(server._process_event(object(), _event(kind, data, group=kind == "file")))
            _, peak = tracemalloc.get_traced_memory()
        finally:
            tracemalloc.stop()
        assert peak < 12 * 1024**2, f"Python traced peak: {peak}"
        assert complete.wait(1)
        expected = [{"action": "get_group_file_url", "params": {"group_id": "40003", "file_id": _GROUP_FILE_ID}}]
        assert requested == (expected if kind == "file" else [])
        event, = submitted
        assert [part.kind for part in event.payload.content] == ["text", "attachment", "text"]
        attachment = event.payload.content[1].attachment
        assert attachment.media_type.value == kind and attachment.size_bytes == size
        assert attachment.mime_type == ("application/pdf" if kind == "file" else "image/bmp")
        locator, = attachment.locators
        assert locator.kind.value == "local_path"
        path = Path(locator.value)
        assert path.stat().st_size == size
        assert list((Path(temporary) / "artifacts").iterdir()) == [path]
        with path.open("rb") as reader:
            assert hashlib.file_digest(reader, "sha256").digest() == digest.digest()
        adapter = CurrentContentAdapter()
        projected = LegacyInboundEventAdapter().adapt(event)
        converted = adapter._convert_projected_part(projected.content[1], source_event=event)
        assert converted.type == "text" and converted.media is None
        assert "stored_not_inlined" in converted.text if kind == "image" else '"status":"available"' in converted.text
        prompt = adapter.to_user_message(event)
        assert prompt.content[0].text == "before" and prompt.content[2].text == "after"
        assert all(part.media is None for part in prompt.content)
        print(f"{kind}: {size} stored bytes; Python allocation peak {peak} bytes")


class _CountingDestination:
    size = 0
    removed = False

    @contextmanager
    def open(self, mode):
        assert mode == "xb"
        yield self

    def write(self, data):
        assert len(data) <= len(_CHUNK)
        self.size += len(data)

    def unlink(self, *, missing_ok):
        assert missing_ok
        self.removed = True


class _Response:
    status_code = 200
    headers = {}

    def raise_for_status(self):
        pass


@pytest.mark.parametrize("extra", [b"", b"x"])
def test_stream_byte_guard_accepts_exactly_two_gib_without_allocating_it(monkeypatch, extra):
    destination = _CountingDestination()

    class Response(_Response):
        def iter_raw(self):
            for _ in range(MAX_QQ_ATTACHMENT_BYTES // len(_CHUNK)):
                yield _CHUNK
            if extra:
                yield extra

    @contextmanager
    def hop(*args, **kwargs):
        yield Response()

    monkeypatch.setattr(sources, "_stream_public_hop", hop)
    options = {"cancelled": lambda: False, "maximum": MAX_QQ_ATTACHMENT_BYTES, "identity_only": True}
    if extra:
        with pytest.raises(MediaToolError) as failure:
            sources.download_public(_FILE_URL, destination, **options)
        assert failure.value.code == "source_size_limit" and destination.removed
    else:
        sources.download_public(_FILE_URL, destination, **options)
        assert not destination.removed
    assert destination.size == MAX_QQ_ATTACHMENT_BYTES


def test_oversize_rejected_and_unknown_size_never_uses_get_file(tmp_path):
    server, _ = _server(tmp_path)
    actions = []

    async def request(_ws, action, **_kwargs):
        actions.append(action["action"])
        return {"data": {"base64": "eA=="}}

    server._request_onebot_action = request
    data = {"file_id": "unknown-size", "file": "large.pdf"}
    event = _event("file", {**data, "file_size": MAX_QQ_ATTACHMENT_BYTES + 1})
    result = asyncio.run(server._with_materialized_attachments(object(), event))
    assert not actions and not (tmp_path / "artifacts").exists()
    assert result["message"][1]["data"]["size_bytes"] == MAX_QQ_ATTACHMENT_BYTES + 1
    # An URL-only action must not be reinterpreted as a base64 export.
    event = _event("file", data)
    result = asyncio.run(server._with_materialized_attachments(object(), event))
    assert actions == ["get_private_file_url"]
    assert "url" not in result["message"][1]["data"]


def test_download_cancel_discards_the_partial_instead_of_publishing(tmp_path, monkeypatch):
    async def case():
        loop = asyncio.get_running_loop()
        begun, completed = asyncio.Event(), asyncio.Event()
        release = threading.Event()

        class Response(_Response):
            def iter_raw(self):
                yield _CHUNK
                loop.call_soon_threadsafe(begun.set)
                assert release.wait(2)
                yield _CHUNK

        @contextmanager
        def hop(*args, **kwargs):
            yield Response()

        monkeypatch.setattr(sources, "_stream_public_hop", hop)
        root = tmp_path / "artifacts"
        exporter = NapCatAttachmentExporter(root)
        submit = exporter._worker.submit

        def track(*args, **kwargs):
            future = submit(*args, **kwargs)
            future.add_done_callback(lambda _done: loop.call_soon_threadsafe(completed.set))
            return future

        monkeypatch.setattr(exporter._worker, "submit", track)
        task = asyncio.create_task(exporter.export_receipt(
            {"file_name": "test.pdf"}, {"url": _FILE_URL}, kind="file",
            allowed_roots=(), maximum_bytes=MAX_QQ_ATTACHMENT_BYTES, deadline=time.monotonic() + 3,
        ))
        try:
            await asyncio.wait_for(begun.wait(), timeout=1)
            assert [path.suffix for path in root.iterdir()] == [".part"]
            task.cancel()
            with pytest.raises(asyncio.CancelledError):
                await task
        finally:
            release.set()
        await asyncio.wait_for(completed.wait(), timeout=1)
        assert not list(root.iterdir())

    asyncio.run(case())


def test_one_deadline_preserves_text_and_url_reference_without_second_lookup(tmp_path, monkeypatch):
    async def case():
        server, submitted = _server(tmp_path)
        calls = []
        finished = asyncio.Event()
        loop = asyncio.get_running_loop()
        release = threading.Event()
        worker_submit = server._attachment_exports._worker.submit

        def track(*args, **kwargs):
            future = worker_submit(*args, **kwargs)
            future.add_done_callback(lambda _done: loop.call_soon_threadsafe(finished.set))
            return future

        class Response(_Response):
            def iter_raw(self):
                yield _CHUNK
                assert release.wait(2)
                yield _CHUNK

        @contextmanager
        def hop(*args, **kwargs):
            yield Response()

        async def request(_ws, action, **_kwargs):
            calls.append(action["action"])
            return {"data": {"url": _FILE_URL}}

        server._request_onebot_action = request
        monkeypatch.setattr(server._attachment_exports._worker, "submit", track)
        monkeypatch.setattr(sources, "_stream_public_hop", hop)
        monkeypatch.setattr(onebot, "_QQ_ATTACHMENT_DEADLINE_SECONDS", 0.25)
        payload = _event("file", {"file_id": "large-pdf", "file": "large.pdf", "file_size": 100 * 1024**2})
        payload["message"].insert(2, {"type": "file", "data": {"file_id": "other", "file": "another.pdf"}})
        try:
            assert await asyncio.wait_for(server._process_event(object(), payload), timeout=0.9)
        finally:
            release.set()
        await asyncio.wait_for(finished.wait(), timeout=1)
        assert calls == ["get_private_file_url"]
        event, = submitted
        first, second = (part.attachment for part in event.payload.content if part.kind == "attachment")
        assert first.locators[0].kind.value == "url" and first.locators[0].value == _FILE_URL
        assert second.locators[0].kind.value == "provider"
        prompt = CurrentContentAdapter().to_user_message(event)
        assert prompt.content[0].text == "before" and prompt.content[3].text == "after"
        assert "reference_only" in prompt.content[1].text
        assert "not-for-model-or-logs" not in str(prompt)
        assert not list((tmp_path / "artifacts").iterdir())

    asyncio.run(case())


def test_only_action_receipt_or_known_cdn_can_authorize_a_large_source(tmp_path, monkeypatch):
    server, submitted = _server(tmp_path)
    outside = tmp_path / "secret.pdf"
    outside.write_bytes(b"do not read")
    attempts = []

    async def request(_ws, action, **_kwargs):
        attempts.append(action)
        raise ValueError("provider unavailable")

    def unexpected(*args, **kwargs):
        pytest.fail("raw URL must not reach the local downloader")

    server._request_onebot_action = request
    monkeypatch.setattr(sources, "_stream_public_hop", unexpected)
    file_event = _event("file", {
        "file": str(outside), "url": str(outside), "beichen_materialized": True, "file_size": 100 * 1024**2,
    })
    image_event = _event("image", {
        "file": "large.png", "url": "https://multimedia.nt.qq.com.cn.evil.test/big",
        QQ_ATTACHMENT_REFERENCE_ONLY: False, "file_size": 100 * 1024**2,
    })
    for payload in (file_event, image_event):
        assert asyncio.run(server._process_event(object(), payload))
    assert not attempts
    for event in submitted:
        attachment = event.payload.content[1].attachment
        assert attachment.locators[0].kind.value == "provider"
        assert str(outside) not in str(attachment)
    image = submitted[1].payload.content[1].attachment
    assert image.metadata[QQ_ATTACHMENT_REFERENCE_ONLY] is True

    small_event = _event("image", {
        "file": "normal.png", "url": "https://small-image.test/one.png",
        QQ_ATTACHMENT_REFERENCE_ONLY: True, "beichen_materialized": True,
    })
    assert asyncio.run(server._process_event(object(), small_event))
    attachment = submitted[-1].payload.content[1].attachment
    assert attachment.locators[0].kind.value == "url"
    assert QQ_ATTACHMENT_REFERENCE_ONLY not in attachment.metadata
    assert not attachment.locators[0].temporary
    assert CurrentContentAdapter().to_user_message(submitted[-1]).content[1].type == "image"


@pytest.mark.parametrize("source", ["http://127.0.0.1/a", "http://u:p@8.8.8.8/a", "file:///etc/passwd"])
def test_private_credentialed_and_file_scheme_receipts_are_not_requested(tmp_path, monkeypatch, source):
    exporter = NapCatAttachmentExporter(tmp_path / "artifacts")
    monkeypatch.setattr(sources, "_stream_public_hop", lambda *_a, **_k: pytest.fail("unsafe URL reached HTTP"))
    with pytest.raises(NapCatAttachmentError) as failure:
        asyncio.run(exporter.export_receipt(
            {"file_name": "image.pdf"}, {"url": source}, kind="file", allowed_roots=(),
            maximum_bytes=MAX_QQ_ATTACHMENT_BYTES, deadline=time.monotonic() + 1,
        ))
    assert failure.value.code == "unsafe_source" and failure.value.reference_url is None
    assert not list((tmp_path / "artifacts").iterdir())


def test_reported_cdn_redirect_cannot_escape_the_cdn_hosts(tmp_path, monkeypatch):
    exporter = NapCatAttachmentExporter(tmp_path / "artifacts")
    called = []

    @contextmanager
    def hop(value, *args, **kwargs):
        called.append(value)
        yield SimpleNamespace(status_code=302, headers={"location": "https://unrelated.test/image.png"})

    monkeypatch.setattr(sources, "_stream_public_hop", hop)
    with pytest.raises(NapCatAttachmentError) as failure:
        asyncio.run(exporter.export_reported_image(
            {"url": _IMAGE_URL}, maximum_bytes=MAX_QQ_ATTACHMENT_BYTES, deadline=time.monotonic() + 1,
        ))
    assert failure.value.code == "unsafe_source" and failure.value.reference_url is None
    assert called == [_IMAGE_URL]
    assert not list((tmp_path / "artifacts").iterdir())


def test_trusted_local_image_is_preserved_above_the_automatic_visual_limit(tmp_path):
    server, submitted = _server(tmp_path, visual_limit=16)
    export_root = tmp_path / "napcat-downloads"
    export_root.mkdir()
    original = export_root / "large.bmp"
    body = b"BM" + b"0" * 64
    original.write_bytes(body)
    server._settings_store.update({"media": {"image_allowed_roots": [str(export_root)]}})

    async def request(_ws, action, **_kwargs):
        assert action["action"] == "get_image"
        return {"data": {"file": str(original), "file_size": len(body)}}

    server._request_onebot_action = request
    assert asyncio.run(server._process_event(object(), _event("image", {"file": original.name, "file_size": len(body)})))
    event, = submitted
    image = event.payload.content[1].attachment
    locator, = image.locators
    assert image.media_type.value == "image" and image.metadata[QQ_ATTACHMENT_REFERENCE_ONLY] is True
    assert Path(locator.value).parent == tmp_path / "artifacts" and Path(locator.value).read_bytes() == body
    assert CurrentContentAdapter().to_user_message(event).content[1].media is None


def test_path_spellings_and_reparse_metadata_are_denied_before_open(tmp_path, monkeypatch):
    trusted = tmp_path / "exports"
    trusted.mkdir()
    folder = trusted / "junction"
    folder.mkdir()
    path = folder / "a.pdf"
    path.write_bytes(b"x")
    original_lstat = Path.lstat

    def lstat(value):
        if value == folder:
            return SimpleNamespace(st_mode=stat.S_IFDIR, st_file_attributes=stat.FILE_ATTRIBUTE_REPARSE_POINT)
        return original_lstat(value)

    monkeypatch.setattr(Path, "lstat", lstat)
    exporter = NapCatAttachmentExporter(tmp_path / "artifacts")
    for value in (str(path), f"{path}:alternate", "file:///not-a-local-receipt"):
        with pytest.raises(NapCatAttachmentError) as failure:
            asyncio.run(exporter.export_receipt(
                {"file_name": "a.pdf"}, {"file": value}, kind="file", allowed_roots=[str(trusted)],
                maximum_bytes=MAX_QQ_ATTACHMENT_BYTES, deadline=time.monotonic() + 1, reuse_local=True,
            ))
        assert failure.value.code == "unsafe_source"
    assert not list((tmp_path / "artifacts").iterdir())


@pytest.mark.parametrize("status, headers", [
    (206, {}),
    (200, {"content-encoding": "gzip"}),
    (200, {"content-length": str(MAX_QQ_ATTACHMENT_BYTES + 1)}),
])
def test_stream_rejects_partial_compressed_and_oversized_length_before_body(tmp_path, monkeypatch, status, headers):
    class Response(_Response):
        def iter_raw(self):
            pytest.fail("an invalid header must be rejected before reading a body")

    @contextmanager
    def hop(*args, **kwargs):
        response = Response()
        response.status_code, response.headers = status, headers
        yield response

    monkeypatch.setattr(sources, "_stream_public_hop", hop)
    destination = tmp_path / "fixture.part"
    with pytest.raises(MediaToolError):
        sources.download_public(_FILE_URL, destination, cancelled=lambda: False,
                                maximum=MAX_QQ_ATTACHMENT_BYTES, identity_only=True)
    assert not destination.exists()


def test_inline_receipt_does_not_inherit_the_file_size_budget(tmp_path):
    exporter = NapCatAttachmentExporter(tmp_path / "artifacts")
    with pytest.raises(NapCatAttachmentError) as failure:
        asyncio.run(exporter.export_receipt(
            {"file": "large.pdf", "file_size": MAX_QQ_INLINE_ATTACHMENT_BYTES + 1},
            {"base64": "eA=="}, kind="file", allowed_roots=(),
            maximum_bytes=MAX_QQ_ATTACHMENT_BYTES, deadline=time.monotonic() + 1,
        ))
    assert failure.value.code == "over_attachment_limit"
    assert not list((tmp_path / "artifacts").iterdir())
