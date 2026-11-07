from __future__ import annotations

import base64
import hashlib
import os

import pytest

import core.beichen_hub.xingshi_graph.formal_analysis as formal_analysis
from core.beichen_hub.xingshi_graph.formal_analysis import (
    FORMAL_TRANSFER_STAGING_TTL_SECONDS,
    MAX_FORMAL_TRANSFER_CHUNK_BYTES,
    MAX_FORMAL_WIRE_RESPONSE_BYTES,
    XingshiFormalArtifactStore,
    XingshiFormalTransferChunk,
    XingshiFormalTransferRead,
    XingshiFormalTransferSeal,
    _canonical_json,
)


def _upload_json(
    store: XingshiFormalArtifactStore,
    kind: str,
    value: dict[str, object],
):
    raw = _canonical_json(value).encode("utf-8")
    full_sha = hashlib.sha256(raw).hexdigest()
    count = (len(raw) + MAX_FORMAL_TRANSFER_CHUNK_BYTES - 1) // (
        MAX_FORMAL_TRANSFER_CHUNK_BYTES
    )
    for index in range(count):
        start = index * MAX_FORMAL_TRANSFER_CHUNK_BYTES
        chunk = raw[start : start + MAX_FORMAL_TRANSFER_CHUNK_BYTES]
        store.put_transfer_chunk(
            XingshiFormalTransferChunk(
                schema_version=1,
                artifact_kind=kind,
                artifact_sha256=full_sha,
                total_bytes=len(raw),
                chunk_index=index,
                chunk_count=count,
                chunk_start_byte=start,
                chunk_base64=base64.b64encode(chunk).decode("ascii"),
            )
        )
    return store.seal_transfer_artifact(
        XingshiFormalTransferSeal(
            schema_version=1,
            artifact_kind=kind,
            artifact_sha256=full_sha,
            total_bytes=len(raw),
            chunk_count=count,
        )
    )


def test_transfer_chunk_body_leaves_wire_envelope_headroom() -> None:
    raw = b"x" * MAX_FORMAL_TRANSFER_CHUNK_BYTES
    chunk = XingshiFormalTransferChunk(
        schema_version=1,
        artifact_kind="formal_output",
        artifact_sha256=hashlib.sha256(raw).hexdigest(),
        total_bytes=len(raw),
        chunk_index=0,
        chunk_count=1,
        chunk_start_byte=0,
        chunk_base64=base64.b64encode(raw).decode("ascii"),
    )
    assert "chunk_sha256" not in chunk.model_dump(mode="json")
    assert len(
        _canonical_json(chunk.model_dump(mode="json")).encode("utf-8")
    ) < MAX_FORMAL_WIRE_RESPONSE_BYTES


def test_transfer_round_trip_is_restartable(tmp_path) -> None:
    directory = tmp_path / "artifacts"
    value = {"payload": "current task artifact " * 4_000}
    descriptor = _upload_json(
        XingshiFormalArtifactStore(directory),
        "submit_business_source_bundle",
        value,
    )

    restarted = XingshiFormalArtifactStore(directory)
    assert restarted.load_transfer_json(descriptor) == value


def test_transfer_seal_rejects_missing_chunks(tmp_path) -> None:
    store = XingshiFormalArtifactStore(tmp_path / "artifacts")
    raw = b"x" * (MAX_FORMAL_TRANSFER_CHUNK_BYTES + 10)
    full_sha = hashlib.sha256(raw).hexdigest()
    first = raw[:MAX_FORMAL_TRANSFER_CHUNK_BYTES]
    store.put_transfer_chunk(
        XingshiFormalTransferChunk(
            schema_version=1,
            artifact_kind="formal_output",
            artifact_sha256=full_sha,
            total_bytes=len(raw),
            chunk_index=0,
            chunk_count=2,
            chunk_start_byte=0,
            chunk_base64=base64.b64encode(first).decode("ascii"),
        )
    )
    with pytest.raises(ValueError):
        store.seal_transfer_artifact(
            XingshiFormalTransferSeal(
                schema_version=1,
                artifact_kind="formal_output",
                artifact_sha256=full_sha,
                total_bytes=len(raw),
                chunk_count=2,
            )
        )


def test_transfer_seal_still_checks_final_artifact_digest(tmp_path) -> None:
    store = XingshiFormalArtifactStore(tmp_path / "artifacts")
    raw = _canonical_json({"payload": "final digest stays"}).encode("utf-8")
    wrong_sha = "0" * 64
    store.put_transfer_chunk(
        XingshiFormalTransferChunk(
            schema_version=1,
            artifact_kind="formal_output",
            artifact_sha256=wrong_sha,
            total_bytes=len(raw),
            chunk_index=0,
            chunk_count=1,
            chunk_start_byte=0,
            chunk_base64=base64.b64encode(raw).decode("ascii"),
        )
    )
    with pytest.raises(ValueError, match="transfer_hash_mismatch"):
        store.seal_transfer_artifact(
            XingshiFormalTransferSeal(
                schema_version=1,
                artifact_kind="formal_output",
                artifact_sha256=wrong_sha,
                total_bytes=len(raw),
                chunk_count=1,
            )
        )


def test_transfer_seal_cleans_its_staging_and_ttl_preserves_sealed_artifact(
    tmp_path,
) -> None:
    directory = tmp_path / "artifacts"
    store = XingshiFormalArtifactStore(directory)
    staging_root = (
        directory / "transfers" / "staging" / "submit_business_source_bundle"
    )
    other_staging = staging_root / ("e" * 64)
    other_staging.mkdir(parents=True)
    (other_staging / "unrelated.chunk").write_bytes(b"leave this alone")
    descriptor = _upload_json(
        store,
        "submit_business_source_bundle",
        {"payload": "x" * 40_000},
    )
    transfer_staging = staging_root / descriptor.artifact_sha256
    assert not transfer_staging.exists()
    assert (other_staging / "unrelated.chunk").read_bytes() == b"leave this alone"

    sealed_path = store._transfer_sealed_path(
        descriptor.artifact_kind,
        descriptor.artifact_sha256,
    )
    old = 1_000_000_000 - FORMAL_TRANSFER_STAGING_TTL_SECONDS - 10
    os.utime(other_staging, (old, old))
    store.maintain_transfer_staging(max_directories=64, now_unix_seconds=1_000_000_000)
    assert not other_staging.exists()
    assert store.load_transfer_json(descriptor) == {"payload": "x" * 40_000}
    assert sealed_path.is_file()


def test_chunk_sha_is_ignored_and_put_decodes_once(tmp_path, monkeypatch) -> None:
    directory = tmp_path / "artifacts"
    store = XingshiFormalArtifactStore(directory)
    raw = _canonical_json({"payload": "chunk"}).encode("utf-8")
    full_sha = hashlib.sha256(raw).hexdigest()
    decode = formal_analysis.base64.b64decode
    decode_calls = 0

    def counted_decode(*args, **kwargs):
        nonlocal decode_calls
        decode_calls += 1
        return decode(*args, **kwargs)

    monkeypatch.setattr(formal_analysis.base64, "b64decode", counted_decode)
    chunk = XingshiFormalTransferChunk(
        schema_version=1,
        artifact_kind="formal_output",
        artifact_sha256=full_sha,
        total_bytes=len(raw),
        chunk_index=0,
        chunk_count=1,
        chunk_start_byte=0,
        chunk_sha256="legacy value is not checked",
        chunk_base64=base64.b64encode(raw).decode("ascii"),
    )
    original_sha = formal_analysis.hashlib.sha256

    def unexpected_hash(*_args, **_kwargs):
        raise AssertionError("chunk put must not hash its payload")

    monkeypatch.setattr(formal_analysis.hashlib, "sha256", unexpected_hash)
    response = store.put_transfer_chunk(chunk)
    monkeypatch.setattr(formal_analysis.hashlib, "sha256", original_sha)
    assert decode_calls == 1
    assert response["state"] == "accepted"
    assert "chunk_sha256" not in response
    assert "chunk_sha256" not in chunk.model_dump(mode="json")

    descriptor = store.seal_transfer_artifact(
        XingshiFormalTransferSeal(
            schema_version=1,
            artifact_kind="formal_output",
            artifact_sha256=full_sha,
            total_bytes=len(raw),
            chunk_count=1,
        )
    )
    read = store.read_transfer_chunk(
        XingshiFormalTransferRead(
            schema_version=1,
            artifact_ref=descriptor.artifact_ref,
            artifact_kind=descriptor.artifact_kind,
            artifact_sha256=descriptor.artifact_sha256,
            total_bytes=descriptor.total_bytes,
            content_type="application/json",
            chunk_start_byte=0,
            max_chunk_bytes=MAX_FORMAL_TRANSFER_CHUNK_BYTES,
        )
    )
    assert base64.b64decode(read["chunk_base64"]) == raw
    assert "chunk_sha256" not in read
    assert descriptor.artifact_sha256 == full_sha


def test_transfer_json_read_does_not_rehash_sealed_file(tmp_path, monkeypatch) -> None:
    store = XingshiFormalArtifactStore(tmp_path / "artifacts")
    descriptor = _upload_json(store, "submit_business_source_bundle", {"value": "ok"})

    def unexpected_hash(*_args, **_kwargs):
        raise AssertionError("trusted sealed transfer must not be rehashed on read")

    monkeypatch.setattr(formal_analysis.hashlib, "sha256", unexpected_hash)
    assert store.load_transfer_json(descriptor) == {"value": "ok"}
