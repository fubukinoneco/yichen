"""Runtime-only ownership of typed facts, never a persisted trust flag."""
from dataclasses import dataclass


@dataclass(frozen=True, slots=True)
class _AcceptedDomainPayload:
    payload: object
    event_type: str
    artifact_refs: tuple
    lineage: object
    envelope: object
    body: object


def remember_domain_payload(fact, *, lineage, envelope, body):
    object.__setattr__(fact, "_accepted_domain_payload", _AcceptedDomainPayload(
        fact.payload, fact.event_type, fact.artifact_refs, lineage, envelope, body,
    ))


def accepted_domain_payload(record, lineage):
    value = record.__dict__.get("_accepted_domain_payload")
    if (type(value) is _AcceptedDomainPayload and value.payload is record.payload
            and value.event_type == record.event_type and value.artifact_refs == record.artifact_refs
            and value.lineage == lineage):
        return value
    return None


def transfer_domain_payload(source, target):
    """Transfer only along an unchanged immutable payload, not by digest lookup."""
    value = source.__dict__.get("_accepted_domain_payload")
    if (type(value) is _AcceptedDomainPayload and value.payload is source.payload
            and source.payload is target.payload and value.event_type == target.event_type
            and value.artifact_refs == target.artifact_refs):
        object.__setattr__(target, "_accepted_domain_payload", value)
    return target
