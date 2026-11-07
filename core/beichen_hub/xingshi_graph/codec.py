from __future__ import annotations

import hashlib
import json
import zlib
from dataclasses import dataclass
from typing import Any

from ..errors import HUB_XINGSHI_TRACE_CORRUPTED, HubRuntimeError


@dataclass(frozen=True, slots=True)
class EncodedPayload:
    codec: str
    payload: bytes
    sha256: str
    uncompressed_bytes: int


class PayloadCodec:
    def __init__(
        self,
        compression_threshold_bytes: int = 4096,
        *,
        corrupted_code: str = HUB_XINGSHI_TRACE_CORRUPTED,
        corrupted_message: str = "Stored Xingshi Graph data is corrupted.",
    ) -> None:
        if compression_threshold_bytes < 0:
            raise ValueError("compression threshold cannot be negative")
        self._threshold = compression_threshold_bytes
        self._corrupted_code = corrupted_code
        self._corrupted_message = corrupted_message

    def encode(self, value: Any) -> EncodedPayload:
        raw = json.dumps(
            value,
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ).encode("utf-8")
        digest = hashlib.sha256(raw).hexdigest()
        if len(raw) >= self._threshold and self._threshold > 0:
            return EncodedPayload(
                codec="json+zlib",
                payload=zlib.compress(raw),
                sha256=digest,
                uncompressed_bytes=len(raw),
            )
        return EncodedPayload(
            codec="json",
            payload=raw,
            sha256=digest,
            uncompressed_bytes=len(raw),
        )

    def decode(
        self,
        *,
        codec: str,
        payload: bytes,
        sha256: str,
        declared_bytes: int | None = None,
    ) -> Any:
        try:
            if declared_bytes is not None and (
                type(declared_bytes) is not int or declared_bytes < 0
            ):
                raise ValueError("payload declared length is invalid")
            if codec == "json":
                raw = payload
            elif codec == "json+zlib":
                if declared_bytes is None:
                    raw = zlib.decompress(payload)
                else:
                    decoder = zlib.decompressobj()
                    raw = decoder.decompress(payload, declared_bytes + 1)
                    if not decoder.eof or decoder.unused_data:
                        raise ValueError("compressed payload is incomplete or oversized")
            else:
                raise ValueError(f"unsupported payload codec: {codec}")
            if declared_bytes is not None and len(raw) != declared_bytes:
                raise ValueError("payload declared length mismatch")
            if hashlib.sha256(raw).hexdigest() != sha256:
                raise ValueError("payload hash mismatch")
            return json.loads(raw.decode("utf-8"))
        except (ValueError, UnicodeError, json.JSONDecodeError, zlib.error, OverflowError) as exc:
            raise HubRuntimeError(
                self._corrupted_code,
                self._corrupted_message,
            ) from exc
