"""Private capture of a locally acquired repository ZIP, not install authority."""

from __future__ import annotations

from base64 import b64decode
from dataclasses import dataclass, field
from hashlib import sha256
from time import monotonic
from typing import TYPE_CHECKING, Annotated, Literal

from pydantic import BaseModel, ConfigDict, Field, StringConstraints, TypeAdapter, ValidationError

from core.yichen_llm_workbench.v2.agent_runtime.contracts import ObjectId
from core.yichen_llm_workbench.v2.plugins.manifest import (
    MAX_PACKAGE_BYTES, Identifier, Version, load_archive,
)

from .contracts import FrameworkActor, FrameworkError

if TYPE_CHECKING:
    from .owner import ConversationFramework
    from .plugins import PluginConversationPort


PLUGIN_REPOSITORY_PREVIEW = "conversation.framework.plugin.repository-preview-private"
PLUGIN_REPOSITORY_COMMIT = "conversation.framework.plugin.repository-commit-private"
PLUGIN_REPOSITORY_RECEIPT = "conversation.framework.plugin.repository-receipt-private"
_CHUNK_BYTES = 512 * 1024
_TTL_SECONDS = 120
_PendingId = Annotated[str, StringConstraints(pattern=r"^[a-zA-Z0-9][a-zA-Z0-9_.:@-]{0,127}$")]
_Digest = Annotated[str, StringConstraints(pattern=r"^[a-f0-9]{64}$")]


class _DeliveryMember(BaseModel):
    model_config = ConfigDict(strict=True, extra="forbid", frozen=True)
    path: str = Field(min_length=1, max_length=512)
    sha256: _Digest
    size_bytes: int = Field(ge=0, le=MAX_PACKAGE_BYTES)


class _DeliveryCommit(BaseModel):
    model_config = ConfigDict(strict=True, extra="forbid", frozen=True)
    delivery_id: ObjectId
    review_id: _PendingId
    pending_id: _PendingId
    zip_sha256: _Digest
    candidate_id: ObjectId
    binding_sha256: _Digest
    package_digest: _Digest
    members: list[_DeliveryMember] = Field(min_length=1, max_length=128)


class _DeliveryReceipt(BaseModel):
    model_config = ConfigDict(strict=True, extra="forbid", frozen=True)
    delivery_id: ObjectId


class _Frame(BaseModel):
    model_config = ConfigDict(strict=True, extra="forbid", frozen=True)
    transfer_id: ObjectId


class _Begin(_Frame):
    phase: Literal["begin"]
    request_id: ObjectId
    pending_id: _PendingId
    plugin_id: Identifier
    version: Version
    zip_sha256: _Digest
    zip_size: int = Field(ge=1, le=MAX_PACKAGE_BYTES)


class _Append(_Frame):
    phase: Literal["append"]
    offset: int = Field(ge=0, lt=MAX_PACKAGE_BYTES)
    content_base64: str = Field(min_length=4, max_length=4 * ((_CHUNK_BYTES + 2) // 3), repr=False)


class _Finish(_Frame):
    phase: Literal["finish"]


class _Abort(_Frame):
    phase: Literal["abort"]


_FRAMES = TypeAdapter(Annotated[_Begin | _Append | _Finish | _Abort, Field(discriminator="phase")])


@dataclass(slots=True)
class _Capture:
    actor: FrameworkActor
    start: _Begin
    expires: float
    data: bytearray = field(default_factory=bytearray, repr=False)
    finishing: bool = False


class PluginRepositoryArchiveReceiver:
    """One bounded in-memory transport capture per native conversation owner."""

    def __init__(self, owner: ConversationFramework, plugins: PluginConversationPort) -> None:
        self._owner = owner
        self._plugins = plugins
        self._capture: _Capture | None = None

    def dispatch(self, payload: dict) -> dict:
        try:
            frame = _FRAMES.validate_python(payload)
            chunk = b64decode(frame.content_base64, validate=True) if isinstance(frame, _Append) else None
        except (ValidationError, ValueError) as error:
            raise FrameworkError("plugin_repository_request_invalid") from error
        actor = self._owner._actor()
        if not actor.core_admin:
            raise FrameworkError("plugin_access_denied")
        with self._owner._guard:
            self._plugins._state(actor)
            now = monotonic()
            capture = self._capture
            if capture is not None and not capture.finishing and capture.expires <= now:
                self._capture = capture = None
            if isinstance(frame, _Begin):
                if capture is not None:
                    raise FrameworkError("plugin_repository_busy")
                self._capture = _Capture(actor, frame, now + _TTL_SECONDS)
                return {"transfer_id": frame.transfer_id, "next_offset": 0}
            if capture is None or capture.actor != actor or capture.start.transfer_id != frame.transfer_id:
                raise FrameworkError("plugin_repository_capture_unavailable")
            if capture.finishing:
                raise FrameworkError("plugin_repository_busy")
            if isinstance(frame, _Abort):
                self._capture = None
                return {"transfer_id": frame.transfer_id, "aborted": True}
            if isinstance(frame, _Append):
                if (frame.offset != len(capture.data) or not 1 <= len(chunk) <= _CHUNK_BYTES
                        or frame.offset + len(chunk) > capture.start.zip_size):
                    raise FrameworkError("plugin_repository_offset_conflict")
                capture.data.extend(chunk)
                return {"transfer_id": frame.transfer_id, "next_offset": len(capture.data)}
            capture.finishing = True
            start = capture.start
        # Parsing is bounded and never extracts or executes a ZIP member. It
        # happens outside the conversation authority lock.
        try:
            if len(capture.data) != start.zip_size or sha256(capture.data).hexdigest() != start.zip_sha256:
                raise FrameworkError("plugin_repository_integrity_mismatch")
            package = load_archive(bytes(capture.data))
            if package.manifest.plugin_id != start.plugin_id or package.manifest.version != start.version:
                raise FrameworkError("plugin_repository_identity_mismatch")
            if self._owner._actor() != actor:
                raise FrameworkError("plugin_access_denied")
            return self._plugins.preview_repository_package(start.request_id, package,
                pending_id=start.pending_id, zip_sha256=start.zip_sha256)
        finally:
            with self._owner._guard:
                if self._capture is capture:
                    self._capture = None

    def close(self) -> None:
        self._capture = None

    def complete(self, operation, payload):
        try:
            if operation == PLUGIN_REPOSITORY_RECEIPT:
                request = _DeliveryReceipt.model_validate(payload)
                return self._plugins.repository_delivery_receipt(request.delivery_id)
            request = _DeliveryCommit.model_validate(payload)
            return self._plugins.commit_repository_package(**request.model_dump(mode="json"))
        except ValidationError as error:
            raise FrameworkError("plugin_repository_request_invalid") from error
