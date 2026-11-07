from __future__ import annotations

import hashlib
import json
import zlib
from typing import Any

import pytest

from core.beichen_hub.errors import (
    HUB_STATE_DATABASE_FAILED,
    HUB_XINGSHI_TRACE_CORRUPTED,
    HubRuntimeError,
)
from core.beichen_hub.xingshi_graph.codec import PayloadCodec
from core.beichen_hub.xingshi_graph.trace_repository import SQLiteTraceRepository


@pytest.mark.parametrize("threshold,expected_codec", [(0, "json"), (1, "json+zlib")])
def test_encode_hashes_complete_raw_utf8_json_and_roundtrips(
    threshold: int, expected_codec: str,
) -> None:
    codec = PayloadCodec(compression_threshold_bytes=threshold)
    value = {"z": "\u4e2d\u6587", "\u00e9": [None, True, 7, "\U0001f600"]}
    expected_raw = (
        '{"z":"\u4e2d\u6587","\u00e9":[null,true,7,"\U0001f600"]}'
    ).encode("utf-8")
    encoded = codec.encode(value)
    stored_raw = (
        zlib.decompress(encoded.payload)
        if encoded.codec == "json+zlib"
        else encoded.payload
    )

    assert encoded.codec == expected_codec
    assert stored_raw == expected_raw
    assert encoded.uncompressed_bytes == len(expected_raw)
    assert encoded.sha256 == hashlib.sha256(expected_raw).hexdigest()
    assert codec.decode(
        codec=encoded.codec, payload=encoded.payload, sha256=encoded.sha256,
    ) == value


def _stored_row(raw: bytes, codec: str) -> dict[str, Any]:
    return {
        "payload_codec": codec,
        "payload": zlib.compress(raw) if codec == "json+zlib" else raw,
        "payload_sha256": hashlib.sha256(raw).hexdigest(),
        "payload_bytes": len(raw),
    }


@pytest.mark.parametrize("codec_name", ["json", "json+zlib"])
def test_valid_noncanonical_json_keeps_original_byte_hash(codec_name: str) -> None:
    raw = b'{ "z": "\\u4e2d", "a": 2 }\n'
    value = {"z": "\u4e2d", "a": 2}
    row = _stored_row(raw, codec_name)
    codec = PayloadCodec()

    assert codec.encode(value).sha256 != row["payload_sha256"]
    assert codec.decode(
        codec=codec_name,
        payload=row["payload"],
        sha256=row["payload_sha256"],
    ) == value
    assert codec.decode(
        codec=codec_name,
        payload=row["payload"],
        sha256=row["payload_sha256"],
        declared_bytes=row["payload_bytes"],
    ) == value
    # The terminal boundary verifies original stored bytes, not reserialized JSON.
    assert SQLiteTraceRepository._verified_payload(row) == value


@pytest.mark.parametrize(
    "policy,expected_code,expected_message",
    [
        ({}, HUB_XINGSHI_TRACE_CORRUPTED, "Stored Xingshi Graph data is corrupted."),
        (
            {
                "corrupted_code": HUB_STATE_DATABASE_FAILED,
                "corrupted_message": "Stored Beichen runtime state is corrupted.",
            },
            HUB_STATE_DATABASE_FAILED,
            "Stored Beichen runtime state is corrupted.",
        ),
    ],
    ids=["trace", "runtime_state"],
)
@pytest.mark.parametrize(
    "codec_name,payload,raw,error_type",
    [
        ("json", b'{"text":"\xff"}', b'{"text":"\xff"}', UnicodeDecodeError),
        ("json", b'{"text":}', b'{"text":}', json.JSONDecodeError),
        ("json+zlib", b"not-zlib", b"{}", zlib.error),
        ("json+zlib", zlib.compress(b"{}")[:-1], b"{}", zlib.error),
        ("unsupported", b"{}", b"{}", ValueError),
    ],
    ids=["invalid_utf8", "invalid_json", "invalid_zlib", "truncated_zlib", "unknown_codec"],
)
def test_decode_errors_keep_configured_typed_contract(
    policy: dict[str, Any],
    expected_code: str,
    expected_message: str,
    codec_name: str,
    payload: bytes,
    raw: bytes,
    error_type: type[Exception],
) -> None:
    codec = PayloadCodec(**policy)

    with pytest.raises(HubRuntimeError) as captured:
        codec.decode(
            codec=codec_name,
            payload=payload,
            sha256=hashlib.sha256(raw).hexdigest(),
        )

    assert captured.value.code == expected_code
    assert captured.value.message == expected_message
    assert captured.value.retryable is False
    assert isinstance(captured.value.__cause__, error_type)


@pytest.mark.parametrize("runtime_state", [False, True], ids=["trace", "runtime_state"])
@pytest.mark.parametrize("codec_name", ["json", "json+zlib"])
@pytest.mark.parametrize("damage", ["same_length_content", "wrong_hash", "empty_hash", "null_hash"])
def test_decode_rejects_changed_or_missing_original_raw_hash(
    runtime_state: bool, codec_name: str, damage: str,
) -> None:
    original = b'{"text":"safe"}'
    row = _stored_row(original, codec_name)
    if damage == "same_length_content":
        changed = b'{"text":"oops"}'
        assert len(changed) == len(original)
        row["payload"] = zlib.compress(changed) if codec_name == "json+zlib" else changed
    else:
        row["payload_sha256"] = {"wrong_hash": "0" * 64, "empty_hash": "", "null_hash": None}[damage]
    codec = PayloadCodec(**({
        "corrupted_code": HUB_STATE_DATABASE_FAILED,
        "corrupted_message": "Stored Beichen runtime state is corrupted.",
    } if runtime_state else {}))

    with pytest.raises(HubRuntimeError) as captured:
        codec.decode(codec=codec_name, payload=row["payload"], sha256=row["payload_sha256"])

    assert captured.value.code == (HUB_STATE_DATABASE_FAILED if runtime_state else HUB_XINGSHI_TRACE_CORRUPTED)
    assert captured.value.message == (
        "Stored Beichen runtime state is corrupted." if runtime_state
        else "Stored Xingshi Graph data is corrupted."
    )
    assert captured.value.retryable is False
    assert isinstance(captured.value.__cause__, ValueError)


@pytest.mark.parametrize("codec_name", ["json", "json+zlib"])
@pytest.mark.parametrize("length_delta", [-1, 1])
def test_decode_checks_original_declared_length(codec_name: str, length_delta: int) -> None:
    row = _stored_row(b'{"text":"synthetic-length"}', codec_name)
    with pytest.raises(HubRuntimeError) as captured:
        PayloadCodec().decode(codec=codec_name, payload=row["payload"], sha256=row["payload_sha256"],
                              declared_bytes=row["payload_bytes"] + length_delta)
    assert captured.value.code == HUB_XINGSHI_TRACE_CORRUPTED
    assert isinstance(captured.value.__cause__, ValueError)


@pytest.mark.parametrize("declared_bytes", [-1, True, "2", 1 << 100])
def test_decode_rejects_invalid_declared_length_with_typed_cause(declared_bytes: Any) -> None:
    row = _stored_row(b"{}", "json+zlib")
    with pytest.raises(HubRuntimeError) as captured:
        PayloadCodec().decode(codec="json+zlib", payload=row["payload"], sha256=row["payload_sha256"],
                              declared_bytes=declared_bytes)
    assert captured.value.code == HUB_XINGSHI_TRACE_CORRUPTED
    assert isinstance(captured.value.__cause__, (ValueError, OverflowError))


@pytest.mark.parametrize("damage", ["truncated", "trailing"])
def test_decode_with_declared_length_rejects_incomplete_or_trailing_zlib(damage: str) -> None:
    row = _stored_row(b'{"marker":"synthetic-outbox"}', "json+zlib")
    compressed = row["payload"]
    row["payload"] = compressed[:-1] if damage == "truncated" else compressed + b"tail"
    with pytest.raises(HubRuntimeError) as captured:
        PayloadCodec().decode(codec="json+zlib", payload=row["payload"], sha256=row["payload_sha256"],
                              declared_bytes=row["payload_bytes"])
    assert captured.value.code == HUB_XINGSHI_TRACE_CORRUPTED
    assert isinstance(captured.value.__cause__, ValueError)


@pytest.mark.parametrize("codec_name", ["json", "json+zlib"])
@pytest.mark.parametrize("stored_hash", ["0" * 64, "", None], ids=["wrong", "empty", "null"])
def test_terminal_boundary_rejects_wrong_or_missing_raw_hash(
    codec_name: str, stored_hash: str | None,
) -> None:
    row = _stored_row(b'{"marker":"synthetic-terminal"}', codec_name)
    row["payload_sha256"] = stored_hash

    with pytest.raises(ValueError, match="hash or length mismatch"):
        SQLiteTraceRepository._verified_payload(row)


@pytest.mark.parametrize("codec_name", ["json", "json+zlib"])
def test_terminal_boundary_rejects_wrong_declared_length(codec_name: str) -> None:
    raw = b'{"marker":"synthetic-terminal"}'
    row = _stored_row(raw, codec_name)
    row["payload_bytes"] = len(raw) + 1

    with pytest.raises(ValueError, match="hash or length mismatch"):
        SQLiteTraceRepository._verified_payload(row)


@pytest.mark.parametrize("damage", ["truncated", "trailing"])
def test_terminal_boundary_rejects_incomplete_or_trailing_zlib(damage: str) -> None:
    row = _stored_row(b'{"marker":"synthetic-terminal"}', "json+zlib")
    compressed = row["payload"]
    row["payload"] = compressed[:-1] if damage == "truncated" else compressed + b"tail"

    with pytest.raises(ValueError, match="compressed payload is incomplete or oversized"):
        SQLiteTraceRepository._verified_payload(row)
