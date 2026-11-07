from __future__ import annotations

import hashlib
from datetime import datetime, timedelta, timezone

import pytest
from pydantic import ValidationError

from core.beichen_hub.experience_journal import (
    EvidenceDurability,
    ExperienceAppendStatus,
    ExperienceCompleteness,
    ExperienceContent,
    ExperienceEntryEnvelope,
    ExperienceEvidenceReference,
    ExperienceIntegrityState,
    ExperienceObjectReference,
    ExperienceProvenance,
    ExperienceReceipt,
)
from core.beichen_hub.experience_journal.normalization import (
    ExperienceEnvelopeCodec,
    ExperienceNormalizerRegistry,
)


def _reference(
    *,
    owner_module: str = "tests.source",
    reference_kind: str = "message",
    reference_id: str = "message-1",
    version_id: str | None = None,
) -> ExperienceObjectReference:
    return ExperienceObjectReference(
        owner_module=owner_module,
        reference_kind=reference_kind,
        reference_id=reference_id,
        version_id=version_id,
    )


def _evidence(
    *,
    durability: EvidenceDurability = EvidenceDurability.JOURNAL_LIFETIME,
    retention_note: str | None = None,
) -> ExperienceEvidenceReference:
    return ExperienceEvidenceReference(
        owner_module="tests.evidence",
        evidence_id="artifact-1",
        version_id="v1",
        content_sha256=hashlib.sha256(b"artifact").hexdigest(),
        byte_size=8,
        media_type="application/octet-stream",
        durability=durability,
        reader_capability="tests.reader",
        locator="opaque-artifact-1-v1",
        retention_note=retention_note,
    )


def test_contract_times_require_timezone_and_are_canonicalized_to_utc() -> None:
    occurred_at = datetime(
        2026,
        8,
        25,
        9,
        10,
        11,
        tzinfo=timezone(timedelta(hours=8)),
    )
    received_at = datetime(
        2026,
        8,
        25,
        1,
        10,
        11,
        tzinfo=timezone.utc,
    )
    envelope = ExperienceEntryEnvelope(
        kind="perception.message",
        occurred_at=occurred_at,
        received_at=received_at,
        content=ExperienceContent(inline_snapshot={"text": "hello"}),
    )

    assert envelope.occurred_at == datetime(
        2026,
        8,
        25,
        1,
        10,
        11,
        tzinfo=timezone.utc,
    )
    assert envelope.received_at == received_at

    receipt = ExperienceReceipt(
        status=ExperienceAppendStatus.COMMITTED,
        entry_id="exp_" + "a" * 32,
        sequence=1,
        producer_id="tests.contracts",
        idempotency_key="time-contract",
        content_hash="0" * 64,
        journaled_at=occurred_at,
    )
    assert receipt.journaled_at == envelope.occurred_at

    with pytest.raises(ValidationError):
        ExperienceEntryEnvelope(
            kind="perception.message",
            occurred_at=datetime(2026, 8, 25, 1, 10, 11),
            content=ExperienceContent(inline_snapshot={"text": "hello"}),
        )


def test_canonical_json_is_deterministic_lossless_and_strict() -> None:
    left = ExperienceEntryEnvelope(
        kind="perception.message",
        content=ExperienceContent(
            inline_snapshot={
                "z": [1, True],
                "text": " Keep  whitespace and Case ",
            }
        ),
        extensions={"b": 2, "a": 1},
    )
    right = ExperienceEntryEnvelope(
        kind="perception.message",
        content=ExperienceContent(
            inline_snapshot={
                "text": " Keep  whitespace and Case ",
                "z": [1, True],
            }
        ),
        extensions={"a": 1, "b": 2},
    )
    registry = ExperienceNormalizerRegistry()
    first = registry.normalize(
        version="canonical-json-v1",
        algorithm="sha256",
        producer_id="tests.contracts",
        envelope=left,
    )
    reordered = registry.normalize(
        version="canonical-json-v1",
        algorithm="sha256",
        producer_id="tests.contracts",
        envelope=right,
    )
    changed = registry.normalize(
        version="canonical-json-v1",
        algorithm="sha256",
        producer_id="tests.contracts",
        envelope=ExperienceEntryEnvelope(
            kind="perception.message",
            content=ExperienceContent(
                inline_snapshot={
                    "text": "Keep  whitespace and Case",
                    "z": [1, True],
                }
            ),
            extensions={"a": 1, "b": 2},
        ),
    )

    assert first.content_hash == reordered.content_hash
    assert first.canonical_bytes == reordered.canonical_bytes
    assert first.content_hash != changed.content_hash

    codec = ExperienceEnvelopeCodec(compression_threshold_bytes=0)
    encoded = codec.encode(left)
    assert codec.decode(
        codec=encoded.codec,
        payload=encoded.payload,
        payload_sha256=encoded.payload_sha256,
    ) == left

    assert codec.decode(
        codec=encoded.codec,
        payload=encoded.payload,
        payload_sha256="0" * 64,
    ) == left


def test_evidence_requires_owner_identity_hash_size_type_and_durability() -> None:
    durable = _evidence()
    content = ExperienceContent(evidence_references=(durable,))
    assert content.inline_snapshot is None
    assert content.completeness == ExperienceCompleteness.COMPLETE
    assert durable.identity() == ("tests.evidence", "artifact-1", "v1")

    with pytest.raises(ValidationError):
        _evidence(durability=EvidenceDurability.POLICY_RETAINED)

    expiring = _evidence(
        durability=EvidenceDurability.MAY_EXPIRE,
        retention_note="may expire under policy",
    )
    with pytest.raises(ValidationError):
        ExperienceContent(evidence_references=(expiring,))

    partial = ExperienceContent(
        evidence_references=(expiring,),
        completeness=ExperienceCompleteness.EVIDENCE_NOT_DURABLE,
    )
    assert partial.completeness == ExperienceCompleteness.EVIDENCE_NOT_DURABLE

    with pytest.raises(ValidationError):
        ExperienceContent(
            evidence_references=(expiring,),
            completeness=ExperienceCompleteness.COMPLETE,
        )


def test_references_are_unique_and_recovery_provenance_is_explicit() -> None:
    source = _reference(version_id="v1")
    correlation = _reference(
        owner_module="tests.correlation",
        reference_kind="run",
        reference_id="run-1",
        version_id="v2",
    )
    import_reference = _reference(
        owner_module="tests.repair",
        reference_kind="source",
        reference_id="repair-1",
    )
    recovered = ExperienceEntryEnvelope(
        kind="system.recovery",
        source_references=(source,),
        correlation_references=(correlation,),
        content=ExperienceContent(inline_snapshot={"text": "replayed"}),
        provenance=ExperienceProvenance.RECOVERED,
        integrity_state=ExperienceIntegrityState.RECOVERED,
        import_reference=import_reference,
    )

    assert recovered.source_references[0].identity() == source.identity()
    assert recovered.correlation_references[0].identity() == correlation.identity()
    assert recovered.provenance == ExperienceProvenance.RECOVERED

    with pytest.raises(ValidationError):
        ExperienceEntryEnvelope(
            kind="perception.message",
            source_references=(source, source),
            content=ExperienceContent(inline_snapshot={"text": "duplicate"}),
        )
    with pytest.raises(ValidationError):
        ExperienceEntryEnvelope(
            kind="perception.message",
            correlation_references=(correlation, correlation),
            content=ExperienceContent(inline_snapshot={"text": "duplicate"}),
        )
    with pytest.raises(ValidationError):
        ExperienceEntryEnvelope(
            kind="system.recovery",
            provenance=ExperienceProvenance.NATIVE,
            import_reference=import_reference,
            content=ExperienceContent(inline_snapshot={"text": "invalid"}),
        )
    with pytest.raises(ValidationError):
        ExperienceEntryEnvelope(
            kind="system.recovery",
            provenance=ExperienceProvenance.RECOVERED,
            integrity_state=ExperienceIntegrityState.NORMAL,
            import_reference=import_reference,
            content=ExperienceContent(inline_snapshot={"text": "invalid"}),
        )
    with pytest.raises(ValidationError):
        ExperienceEntryEnvelope(
            kind="system.recovery",
            provenance=ExperienceProvenance.IMPORTED,
            integrity_state=ExperienceIntegrityState.RECOVERED,
            import_reference=import_reference,
            content=ExperienceContent(inline_snapshot={"text": "invalid"}),
        )
