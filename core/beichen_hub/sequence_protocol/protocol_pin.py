"""Exact public content pins, independent of local registration receipts."""

from ..contracts import AbilityProtocol, sequence_canonical_hash
from ..contracts.capability import ProtocolVersionPin as ProtocolVersionPin


def protocol_content_hash(protocol: AbilityProtocol, *, registration_revision: int | None = None) -> str:
    body = protocol.model_dump(mode="json")
    if registration_revision is not None and body["metadata"].get("standard_registration_revision") == registration_revision:
        body["metadata"].pop("standard_registration_revision", None)
    return sequence_canonical_hash(body)


def pin_protocol(protocol: AbilityProtocol, *, content_hash: str | None = None) -> ProtocolVersionPin:
    return ProtocolVersionPin(ref_id=protocol.protocol_id, version=protocol.version,
                              definition_hash=content_hash or protocol_content_hash(protocol))
