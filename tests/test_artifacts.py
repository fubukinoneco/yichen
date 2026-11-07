from __future__ import annotations

import base64
import socket
from pathlib import Path

import httpx
import pytest

from core.llm_core import ArtifactPolicy, MediaAsset, MediaSource, MediaSourceType
from core.llm_core.artifacts import ArtifactError, ArtifactManager
from core.llm_core.contracts import MediaSettings


def manager(tmp_path: Path, *, limit: int = 16) -> ArtifactManager:
    return ArtifactManager(
        MediaSettings(
            allowed_local_roots=[str(tmp_path)],
            artifact_dir=str(tmp_path / "artifacts"),
            max_inline_bytes=limit,
        ),
        base_dir=tmp_path,
    )


def test_remote_artifacts_reject_private_network_targets(tmp_path) -> None:
    asset = MediaAsset(
        media_type="file",
        sources=[
            MediaSource(
                kind=MediaSourceType.URL,
                value="http://127.0.0.1/private",
            )
        ],
    )

    with pytest.raises(ArtifactError, match="non-public"):
        manager(tmp_path).materialize(asset, ArtifactPolicy.DOWNLOAD)


def test_remote_artifacts_stop_at_the_configured_byte_limit(tmp_path) -> None:
    asset = MediaAsset(
        media_type="file",
        sources=[
            MediaSource(
                kind=MediaSourceType.URL,
                value="https://93.184.216.34/large.bin",
            )
        ],
    )
    client = httpx.Client(
        transport=httpx.MockTransport(
            lambda request: httpx.Response(200, content=b"x" * 17, request=request)
        )
    )
    try:
        with pytest.raises(ArtifactError, match="exceeds"):
            manager(tmp_path).materialize(
                asset,
                ArtifactPolicy.DOWNLOAD,
                client=client,
            )
    finally:
        client.close()


def test_remote_artifacts_reject_negative_content_length(tmp_path: Path) -> None:
    asset = MediaAsset(
        media_type="file",
        sources=[
            MediaSource(
                kind=MediaSourceType.URL,
                value="https://93.184.216.34/report.bin",
            )
        ],
    )
    client = httpx.Client(
        transport=httpx.MockTransport(
            lambda request: httpx.Response(
                200,
                headers={"content-length": "-1"},
                request=request,
            )
        )
    )
    try:
        with pytest.raises(ArtifactError, match="invalid remote content length"):
            manager(tmp_path).materialize(
                asset,
                ArtifactPolicy.DOWNLOAD,
                client=client,
            )
    finally:
        client.close()


def test_custom_clients_cannot_bypass_private_dns_rejection(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    requested = False

    def transport(request: httpx.Request) -> httpx.Response:
        nonlocal requested
        requested = True
        return httpx.Response(200, content=b"private", request=request)

    monkeypatch.setattr(
        socket,
        "getaddrinfo",
        lambda *args, **kwargs: [
            (socket.AF_INET, socket.SOCK_STREAM, 6, "", ("127.0.0.1", 443))
        ],
    )
    asset = MediaAsset(
        media_type="file",
        sources=[
            MediaSource(
                kind=MediaSourceType.URL,
                value="https://private.example/report.bin",
            )
        ],
    )
    client = httpx.Client(transport=httpx.MockTransport(transport))
    try:
        with pytest.raises(ArtifactError, match="non-public"):
            manager(tmp_path).materialize(
                asset,
                ArtifactPolicy.DOWNLOAD,
                client=client,
            )
        assert requested is False
    finally:
        client.close()


def test_remote_artifact_redirects_are_never_followed(
    tmp_path: Path,
) -> None:
    requested_urls: list[str] = []

    def transport(request: httpx.Request) -> httpx.Response:
        requested_urls.append(str(request.url))
        return httpx.Response(
            302,
            headers={"location": "http://127.0.0.1/private"},
            request=request,
        )

    asset = MediaAsset(
        media_type="file",
        sources=[
            MediaSource(
                kind=MediaSourceType.URL,
                value="https://93.184.216.34/report.bin",
            )
        ],
    )
    client = httpx.Client(
        transport=httpx.MockTransport(transport),
        follow_redirects=True,
    )
    try:
        with pytest.raises(httpx.HTTPStatusError):
            manager(tmp_path).materialize(
                asset,
                ArtifactPolicy.DOWNLOAD,
                client=client,
            )
        assert requested_urls == ["https://93.184.216.34/report.bin"]
    finally:
        client.close()


def test_materialized_asset_ids_cannot_escape_artifact_directory(
    tmp_path: Path,
) -> None:
    payload = b"report"
    asset = MediaAsset(
        asset_id="../../outside",
        media_type="file",
        sources=[
            MediaSource(
                kind=MediaSourceType.BASE64,
                value=base64.b64encode(payload).decode("ascii"),
                mime_type="text/plain",
            )
        ],
    )

    materialized = manager(tmp_path).materialize(asset, ArtifactPolicy.DOWNLOAD)

    target = Path(materialized.sources[0].value).resolve()
    artifact_root = (tmp_path / "artifacts").resolve()
    assert artifact_root in target.parents
    assert target.read_bytes() == payload
    assert not (tmp_path.parent / "outside.txt").exists()
