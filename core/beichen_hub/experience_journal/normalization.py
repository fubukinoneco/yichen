from __future__ import annotations

import hashlib
import json
import math
import zlib
from dataclasses import dataclass
from typing import Any, Callable, Literal

from ..errors import HubRuntimeError
from .contracts import (
    CURRENT_HASH_ALGORITHM,
    CURRENT_NORMALIZATION_VERSION,
    ExperienceEnvelope,
)
from .errors import HUB_EXPERIENCE_CORRUPTED


@dataclass(frozen=True, slots=True)
class EncodedEnvelope:
    codec: str
    payload: bytes
    payload_sha256: str
    uncompressed_bytes: int


@dataclass(frozen=True, slots=True)
class NormalizedExperience:
    version: str
    algorithm: Literal["sha256"]
    content_hash: str
    canonical_bytes: bytes


Normalizer = Callable[[str, ExperienceEnvelope], bytes]


class ExperienceNormalizerRegistry:
    def __init__(self) -> None:
        self._normalizers: dict[str, Normalizer] = {
            CURRENT_NORMALIZATION_VERSION: _canonical_json_v1,
        }

    def normalize(
        self,
        *,
        version: str,
        algorithm: str,
        producer_id: str,
        envelope: ExperienceEnvelope,
    ) -> NormalizedExperience:
        normalizer = self._normalizers.get(version)
        if normalizer is None:
            raise HubRuntimeError(
                HUB_EXPERIENCE_CORRUPTED,
                f"unsupported experience normalization version: {version}",
            )
        if algorithm != CURRENT_HASH_ALGORITHM:
            raise HubRuntimeError(
                HUB_EXPERIENCE_CORRUPTED,
                f"unsupported experience hash algorithm: {algorithm}",
            )
        canonical = normalizer(producer_id, envelope)
        return NormalizedExperience(
            version=version,
            algorithm=CURRENT_HASH_ALGORITHM,
            content_hash=hashlib.sha256(canonical).hexdigest(),
            canonical_bytes=canonical,
        )


class ExperienceEnvelopeCodec:
    def __init__(self, compression_threshold_bytes: int) -> None:
        if compression_threshold_bytes < 0:
            raise ValueError("compression threshold cannot be negative")
        self._threshold = compression_threshold_bytes

    def encode(self, envelope: ExperienceEnvelope) -> EncodedEnvelope:
        raw = _strict_json_bytes(envelope.model_dump(mode="json"))
        digest = hashlib.sha256(raw).hexdigest()
        if self._threshold > 0 and len(raw) >= self._threshold:
            return EncodedEnvelope(
                codec="json+zlib",
                payload=zlib.compress(raw),
                payload_sha256=digest,
                uncompressed_bytes=len(raw),
            )
        return EncodedEnvelope(
            codec="json",
            payload=raw,
            payload_sha256=digest,
            uncompressed_bytes=len(raw),
        )

    def decode(
        self,
        *,
        codec: str,
        payload: bytes,
        payload_sha256: str,
    ) -> ExperienceEnvelope:
        try:
            if codec == "json":
                raw = payload
            elif codec == "json+zlib":
                raw = zlib.decompress(payload)
            else:
                raise ValueError(f"unsupported payload codec: {codec}")
            value = json.loads(raw.decode("utf-8"))
            return ExperienceEnvelope.model_validate(value)
        except (
            UnicodeError,
            ValueError,
            TypeError,
            json.JSONDecodeError,
            zlib.error,
        ) as exc:
            raise HubRuntimeError(
                HUB_EXPERIENCE_CORRUPTED,
                "Stored experience journal envelope is corrupted.",
            ) from exc


def _canonical_json_v1(
    producer_id: str,
    envelope: ExperienceEnvelope,
) -> bytes:
    return _strict_json_bytes(
        {
            "producer_id": producer_id,
            "envelope": envelope.model_dump(mode="json"),
        }
    )


def _strict_json_bytes(value: Any) -> bytes:
    _reject_non_json(value)
    return json.dumps(
        value,
        ensure_ascii=False,
        allow_nan=False,
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8")


def _reject_non_json(value: Any) -> None:
    if value is None or isinstance(value, (str, bool, int)):
        return
    if isinstance(value, float):
        if not math.isfinite(value):
            raise ValueError("non-finite JSON number")
        return
    if isinstance(value, list):
        for item in value:
            _reject_non_json(item)
        return
    if isinstance(value, tuple):
        for item in value:
            _reject_non_json(item)
        return
    if isinstance(value, dict):
        for key, item in value.items():
            if not isinstance(key, str):
                raise ValueError("non-string JSON key")
            _reject_non_json(item)
        return
    raise ValueError(f"non-JSON value: {type(value).__name__}")

