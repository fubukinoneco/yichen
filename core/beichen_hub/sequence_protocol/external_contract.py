"""Wire data for the private, normal-generation Workbench Sequence adapter."""

from __future__ import annotations

from typing import Annotated, Literal

from pydantic import BaseModel, ConfigDict, Field, JsonValue

from core.shared.sequence_external_contract import (
    CHART_DESIGN_ID, MAX_SEQUENCE_CHUNK_BYTES, MAX_SEQUENCE_IMAGE_BYTES, MAX_SEQUENCE_INPUT_BYTES,
    MAX_SEQUENCE_RESULT_BYTES, MEDIA_PLAN_ID, SEQUENCE_HOST_OPERATION, SEQUENCE_HOST_ROUTE,
)

from .protocol_pin import ProtocolVersionPin


SEQUENCE_NATIVE_OPERATIONS = frozenset({
    "host.workbench.sequence.discover", "host.workbench.sequence.submit",
    "host.workbench.sequence.read", "host.workbench.sequence.cancel",
    "host.workbench.sequence.chunk", "host.workbench.sequence.ack",
})
_Ref = Annotated[str, Field(min_length=1, max_length=192, pattern=r"^[A-Za-z0-9_.:@-]+$")]
_Id = Annotated[str, Field(pattern=r"^[a-f0-9]{32}$")]
_Digest = Annotated[str, Field(pattern=r"^[a-f0-9]{64}$")]


class _Contract(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True, frozen=True)


class ExternalSequenceScope(_Contract):
    owner_person_id: _Ref
    subject_id: _Ref
    workspace_id: _Ref
    identity_epoch: _Ref
    project_id: _Id
    conversation_id: _Id
    owner_epoch: int = Field(ge=0, le=2**53 - 1)
    workbench_worker: _Ref


class SequenceDiscover(_Contract):
    scope: ExternalSequenceScope


class SequenceLookup(_Contract):
    scope: ExternalSequenceScope
    call_id: _Id
    attempt_ref: _Ref
    controller_request_sha256: _Digest


class SequenceSubmit(SequenceLookup):
    grant_id: _Id
    pin: ProtocolVersionPin
    protocol_id: Literal[MEDIA_PLAN_ID, CHART_DESIGN_ID]
    arguments: dict[str, JsonValue]


class SequenceChunk(SequenceLookup):
    artifact_ref: _Id
    offset: int = Field(ge=0, le=MAX_SEQUENCE_IMAGE_BYTES)
    length: int = Field(ge=1, le=MAX_SEQUENCE_CHUNK_BYTES)


class SequenceAck(SequenceLookup):
    artifacts: list[_Id] = Field(max_length=4)
