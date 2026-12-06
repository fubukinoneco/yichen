from __future__ import annotations

import hashlib
import io
from urllib.error import URLError

import pytest

from tools.runtime import download_locked_file as downloader


class FakeResponse:
    def __init__(
        self,
        payload: bytes,
        *,
        status: int = 200,
        headers: dict[str, str] | None = None,
        url: str = "https://download.example.test/runtime.zip",
    ) -> None:
        self.source = io.BytesIO(payload)
        self.status = status
        self.headers = headers or {}
        self.url = url
        self.closed = False

    def read(self, size: int = -1) -> bytes:
        return self.source.read(size)

    def read1(self, size: int = -1) -> bytes:
        return self.source.read(size)

    def geturl(self) -> str:
        return self.url

    def close(self) -> None:
        self.closed = True

    def __enter__(self) -> FakeResponse:
        return self

    def __exit__(self, *args: object) -> None:
        self.close()


def payload_hash(payload: bytes) -> str:
    return hashlib.sha256(payload).hexdigest()


def test_success_with_no_retry_budget_commits_immediately(
    tmp_path, monkeypatch: pytest.MonkeyPatch
) -> None:
    payload = b"locked-runtime"
    target = tmp_path / "runtime.zip"
    monkeypatch.setattr(
        downloader,
        "open_download",
        lambda *_args: (FakeResponse(payload), 0),
    )

    downloader.download(
        "https://download.example.test/runtime.zip",
        target,
        len(payload),
        payload_hash(payload),
        0,
        1,
    )

    assert target.read_bytes() == payload
    assert not (tmp_path / "runtime.zip.partial").exists()


def test_last_retry_can_succeed(tmp_path, monkeypatch: pytest.MonkeyPatch) -> None:
    payload = b"retry-runtime"
    target = tmp_path / "runtime.zip"
    calls = 0

    def open_download(*_args):
        nonlocal calls
        calls += 1
        if calls == 1:
            raise URLError("temporary failure")
        return FakeResponse(payload), 0

    monkeypatch.setattr(downloader, "open_download", open_download)
    monkeypatch.setattr(downloader.time, "sleep", lambda _delay: None)

    downloader.download(
        "https://download.example.test/runtime.zip",
        target,
        len(payload),
        payload_hash(payload),
        1,
        1,
    )

    assert calls == 2
    assert target.read_bytes() == payload


def test_integrity_retry_is_independent_after_the_last_network_retry(
    tmp_path, monkeypatch: pytest.MonkeyPatch
) -> None:
    payload = b"correct-runtime"
    corrupt = b"corrupt-runtime"
    target = tmp_path / "runtime.zip"
    calls = 0

    def open_download(*_args):
        nonlocal calls
        calls += 1
        if calls == 1:
            raise URLError("temporary failure")
        return FakeResponse(corrupt if calls == 2 else payload), 0

    monkeypatch.setattr(downloader, "open_download", open_download)
    monkeypatch.setattr(downloader.time, "sleep", lambda _delay: None)

    downloader.download(
        "https://download.example.test/runtime.zip",
        target,
        len(payload),
        payload_hash(payload),
        1,
        1,
    )

    assert calls == 3
    assert target.read_bytes() == payload


def test_existing_partial_resumes_at_exact_offset(
    tmp_path, monkeypatch: pytest.MonkeyPatch
) -> None:
    payload = b"resume-this-runtime"
    target = tmp_path / "runtime.zip"
    partial = tmp_path / "runtime.zip.partial"
    partial.write_bytes(payload[:7])

    def open_download(_url, offset, expected_size, _timeout):
        assert offset == 7
        assert expected_size == len(payload)
        return FakeResponse(payload[offset:], status=206), offset

    monkeypatch.setattr(downloader, "open_download", open_download)

    downloader.download(
        "https://download.example.test/runtime.zip",
        target,
        len(payload),
        payload_hash(payload),
        0,
        1,
    )

    assert target.read_bytes() == payload


def test_integrity_failure_restarts_once_from_zero(
    tmp_path, monkeypatch: pytest.MonkeyPatch
) -> None:
    payload = b"correct-runtime"
    corrupt = b"corrupt-runtime"
    target = tmp_path / "runtime.zip"
    responses = iter((corrupt, payload))

    monkeypatch.setattr(
        downloader,
        "open_download",
        lambda *_args: (FakeResponse(next(responses)), 0),
    )

    downloader.download(
        "https://download.example.test/runtime.zip",
        target,
        len(payload),
        payload_hash(payload),
        0,
        1,
    )

    assert target.read_bytes() == payload


def test_oversized_response_is_not_written(
    tmp_path, monkeypatch: pytest.MonkeyPatch
) -> None:
    payload = b"expected"
    target = tmp_path / "runtime.zip"
    monkeypatch.setattr(
        downloader,
        "open_download",
        lambda *_args: (FakeResponse(payload + b"-unexpected"), 0),
    )

    with pytest.raises(RuntimeError, match="exceeded the locked size"):
        downloader.download(
            "https://download.example.test/runtime.zip",
            target,
            len(payload),
            payload_hash(payload),
            0,
            1,
        )

    assert not target.exists()
    assert (tmp_path / "runtime.zip.partial").read_bytes() == b""


def test_invalid_range_response_falls_back_to_full_download(monkeypatch) -> None:
    resumed = FakeResponse(
        b"suffix",
        status=206,
        headers={"Content-Range": "bytes 3-9/11"},
    )
    full = FakeResponse(b"full-runtime")
    requests = []
    responses = iter((resumed, full))

    class FakeOpener:
        def open(self, request, *, timeout):
            requests.append((request, timeout))
            return next(responses)

    monkeypatch.setattr(downloader, "HTTPS_OPENER", FakeOpener())

    response, offset = downloader.open_download(
        "https://download.example.test/runtime.zip",
        3,
        12,
        1,
    )

    assert response is full
    assert offset == 0
    assert requests[0][0].get_header("Range") == "bytes=3-"
    assert requests[1][0].get_header("Range") is None
    assert resumed.closed


def test_target_lock_rejects_concurrent_writer(tmp_path) -> None:
    target = tmp_path / "runtime.zip"

    with downloader.target_lock(target):
        with pytest.raises(RuntimeError, match="another download is active"):
            with downloader.target_lock(target):
                pass
