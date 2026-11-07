from __future__ import annotations

import pytest

from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.xingshi_graph.codec import PayloadCodec


@pytest.mark.parametrize("threshold", [0, 1])
def test_internal_payload_read_does_not_rehash(
    threshold: int, monkeypatch: pytest.MonkeyPatch,
) -> None:
    codec = PayloadCodec(compression_threshold_bytes=threshold)
    value = {"message": "accepted text" * 100}
    encoded = codec.encode(value)

    def unexpected_hash(*_args, **_kwargs):
        raise AssertionError("internal reads must not recalculate persisted hashes")

    monkeypatch.setattr("hashlib.sha256", unexpected_hash)
    assert codec.decode(
        codec=encoded.codec, payload=encoded.payload, sha256=encoded.sha256,
    ) == value


def test_internal_payload_still_reports_actual_decode_errors() -> None:
    with pytest.raises(HubRuntimeError):
        PayloadCodec().decode(codec="json", payload=b"not-json", sha256="0" * 64)
