from __future__ import annotations

import json
from typing import Literal, Self

from pydantic import Field, model_validator

from .contracts import JsonValue, WorkbenchV2Contract, canonical_json_bytes
from .planning import (
    B05EventBodyCodec,
    B05EventBodyDecodeContext,
    B05FoldState,
    ProgressCommittedEventData,
    ProgressProposal,
)


class _ProposalSource(WorkbenchV2Contract):
    transaction_sequence: int = Field(ge=1)
    event_index: int = Field(ge=0)
    event_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")


class _ProgressWire(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = "2.0"
    details: dict[str, JsonValue]
    source: _ProposalSource | None = None
    proposal: ProgressProposal | None = None

    @model_validator(mode="after")
    def validate_source(self) -> Self:
        if (self.source is None) == (self.proposal is None):
            raise ValueError("progress requires one inline proposal or earlier source")
        if "proposal" in self.details:
            raise ValueError("progress details cannot duplicate their proposal")
        return self


def _encode_progress(body: WorkbenchV2Contract) -> _ProgressWire:
    return _ProgressWire(
        details=body.model_dump(mode="json", exclude={"proposal"}),
        proposal=body.proposal,
    )


def _encode_progress_from_state(
    body: WorkbenchV2Contract, state: B05FoldState,
) -> _ProgressWire:
    from .main_agent import ProviderProposalDecodedEventData

    for event in reversed(state.decoded_events):
        decoded = event.body
        if (
            isinstance(decoded, ProviderProposalDecodedEventData)
            and decoded.source_step_id == body.step_id
        ):
            if decoded.decoded.progress != body.proposal:
                raise ValueError("progress differs from its durable model proposal")
            return _ProgressWire(
                details=body.model_dump(mode="json", exclude={"proposal"}),
                source=_ProposalSource(
                    transaction_sequence=event.record.transaction_sequence,
                    event_index=event.record.event_index,
                    event_sha256=event.envelope.event_sha256,
                ),
            )
    # Direct controller closures and historical adapters can lack a model decode.
    return _encode_progress(body)


def _decode_progress(encoded: bytes, context: B05EventBodyDecodeContext) -> WorkbenchV2Contract:
    from .main_agent import ProviderProposalDecodedEventData

    if json.loads(encoded).get("schema_version") == "1.0":
        return ProgressCommittedEventData.model_validate_json(encoded)
    wire = _ProgressWire.model_validate_json(encoded)
    proposal = wire.proposal
    if wire.source is not None:
        source = wire.source
        matches = tuple(
            event for event in context.prior_events_at_sequence(source.transaction_sequence)
            if event.record.event_index == source.event_index
            and event.envelope.event_sha256 == source.event_sha256
            and isinstance(event.body, ProviderProposalDecodedEventData)
            and event.body.source_step_id == wire.details.get("step_id")
        )
        if len(matches) != 1:
            raise ValueError("progress lacks its exact earlier model proposal")
        proposal = matches[0].body.decoded.progress
    return ProgressCommittedEventData.model_validate_json(canonical_json_bytes({
        **wire.details, "proposal": proposal.model_dump(mode="json"),
    }))


PROGRESS_BODY_CODEC = B05EventBodyCodec(
    runtime_type=ProgressCommittedEventData,
    wire_type=_ProgressWire,
    encode_body=_encode_progress,
    encode_from_state=_encode_progress_from_state,
    decode_body=_decode_progress,
    wire_schema_ref="workbench:v2:progress-proposal-reference:2.0",
)


class _DecodedProposalWire(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = "2.0"
    body: dict[str, JsonValue]
    shared_progress: bool


def _encode_decoded(body: WorkbenchV2Contract) -> _DecodedProposalWire:
    shared = body.decoded.proposal == body.decoded.progress
    fields = body.model_dump(mode="json", exclude={"decoded"})
    fields["decoded"] = body.decoded.model_dump(
        mode="json", exclude={"progress"} if shared else set(),
    )
    return _DecodedProposalWire(body=fields, shared_progress=shared)


def _decode_decoded(encoded: bytes, context: B05EventBodyDecodeContext) -> WorkbenchV2Contract:
    from .main_agent import ProviderProposalDecodedEventData

    if json.loads(encoded).get("schema_version") != "2.0":
        return ProviderProposalDecodedEventData.model_validate_json(encoded)
    wire = _DecodedProposalWire.model_validate_json(encoded)
    body = wire.model_dump(mode="json")["body"]
    decoded = body.get("decoded")
    if not isinstance(decoded, dict) or "proposal" not in decoded:
        raise ValueError("decoded model proposal payload is missing")
    if wire.shared_progress:
        if "progress" in decoded:
            raise ValueError("shared model progress must have one representation")
        decoded["progress"] = decoded["proposal"]
    return ProviderProposalDecodedEventData.model_validate_json(canonical_json_bytes(body))


def decoded_proposal_body_codec(runtime_type: type[WorkbenchV2Contract]) -> B05EventBodyCodec:
    return B05EventBodyCodec(
        runtime_type=runtime_type,
        wire_type=_DecodedProposalWire,
        encode_body=_encode_decoded,
        decode_body=_decode_decoded,
        wire_schema_ref="workbench:v2:decoded-proposal-shared-progress:2.0",
    )
