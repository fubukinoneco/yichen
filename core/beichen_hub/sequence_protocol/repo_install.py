"""Private native warehouse registration at the original Sequence owner."""

from __future__ import annotations

from base64 import b64decode
from collections import OrderedDict
from contextlib import closing
from dataclasses import dataclass, field
from hashlib import sha256
from threading import RLock
from time import monotonic
from typing import Annotated, Literal
from uuid import uuid4

from pydantic import BaseModel, ConfigDict, Field, StringConstraints, TypeAdapter, ValidationError

from ..contracts import ProtocolNodeType, canonical_json_hash
from ..errors import HubRuntimeError
from .composition_profile import validate_data_bindings, validate_structure
from .package import _load_candidate_material
from .package_archive import MANIFEST_NAME, read_archive
from .package_manifest import verify_manifest
from .protocol_pin import ProtocolVersionPin, protocol_content_hash


REPOSITORY_OPERATION = "host.beichen.sequence.repository_delivery"
REPOSITORY_REQUEST_PREFIX = "native-sequence-archive-"
_MAX_BYTES = 8 * 1024 * 1024
_CHUNK_BYTES = 512 * 1024
_TTL = 180
_Id = Annotated[str, StringConstraints(pattern=r"^[0-9a-f]{32}$")]
_Digest = Annotated[str, StringConstraints(pattern=r"^[0-9a-f]{64}$")]
_Ref = Annotated[str, StringConstraints(pattern=r"^[A-Za-z0-9][A-Za-z0-9_.:@+\-]{0,191}$")]


class _Packet(BaseModel):
    model_config = ConfigDict(strict=True, extra="forbid", frozen=True)
    owner_person_id: _Ref
    workspace_id: _Ref
    identity_epoch: _Ref
    worker_generation: int = Field(ge=1)

    @property
    def actor(self):
        return self.owner_person_id, self.workspace_id, self.identity_epoch, self.worker_generation


class _Begin(_Packet):
    phase: Literal["begin"]
    transfer_id: _Id
    pending_id: _Ref
    protocol_id: _Ref
    version: _Ref
    zip_sha256: _Digest
    zip_size: int = Field(ge=1, le=_MAX_BYTES)


class _Append(_Packet):
    phase: Literal["append"]
    transfer_id: _Id
    offset: int = Field(ge=0, le=_MAX_BYTES)
    content_base64: str = Field(min_length=4, max_length=4 * ((_CHUNK_BYTES + 2) // 3), repr=False)


class _Finish(_Packet):
    phase: Literal["finish"]
    transfer_id: _Id


class _Abort(_Packet):
    phase: Literal["abort"]
    transfer_id: _Id


class _Commit(_Packet):
    phase: Literal["commit"]
    candidate_id: _Id
    delivery_id: _Id
    review_id: _Ref
    binding_sha256: _Digest
    pending_id: _Ref
    zip_sha256: _Digest
    owner_content_sha256: _Digest


class _Receipt(_Packet):
    phase: Literal["receipt"]
    delivery_id: _Id


_PACKET = TypeAdapter(Annotated[_Begin | _Append | _Finish | _Abort | _Commit | _Receipt, Field(discriminator="phase")])


@dataclass(slots=True)
class _Transfer:
    begin: _Begin
    expires: float
    data: bytearray = field(default_factory=bytearray, repr=False)


@dataclass(frozen=True, slots=True)
class _Candidate:
    actor: tuple
    binding: dict
    raw: bytes = field(repr=False)
    expires: float


class RepositorySequenceError(RuntimeError):
    def __init__(self, code):
        super().__init__(code)
        self.code = code


def _verify(raw, protocol_id, version):
    files = read_archive(raw)
    if len(files) > 128 or sum(map(len, files.values())) > _MAX_BYTES or "published_manifest.json" in files:
        raise RepositorySequenceError("beichen.sequence.repository_material_invalid")
    protocol, package, _ = _load_candidate_material(lambda path: files[path].decode("utf-8"))
    manifest = verify_manifest(files, protocol, package.package_hash)
    if (protocol.protocol_id, protocol.version) != (protocol_id, version):
        raise RepositorySequenceError("beichen.sequence.repository_identity_mismatch")
    validate_native_definition_only(protocol, manifest)
    return protocol, manifest, files


def validate_native_definition_only(protocol, manifest):
    validate_structure(protocol)
    # Native warehouse confirmation is not a work-thread capability receipt.
    # An effectful composition still needs the normal exact node owner path.
    if (any(node.node_type not in {ProtocolNodeType.CONDITION, ProtocolNodeType.OUTPUT} for node in protocol.nodes)
            or manifest.owned_materials or manifest.nested_protocols or manifest.references
            or manifest.requirements or not manifest.carried_materials_complete):
        raise RepositorySequenceError("beichen.sequence.repository_execution_owner_required")
    validate_data_bindings(protocol, {node.node_id: (protocol.metadata.get("output_schema", {"type": "object"}), None)
        for node in protocol.nodes if node.node_type == ProtocolNodeType.OUTPUT})


class SequenceRepositoryOwner:
    def __init__(self, author, worker_generation):
        self.author = author
        self.generation = worker_generation
        self._lock = RLock()
        self._transfer = None
        self._candidates = OrderedDict()

    def dispatch(self, payload, *, cancelled):
        try:
            packet = _PACKET.validate_python(payload)
        except ValidationError as error:
            raise RepositorySequenceError("beichen.sequence.repository_request_invalid") from error
        if packet.worker_generation != self.generation or cancelled.is_set():
            raise RepositorySequenceError("beichen.sequence.repository_unavailable")
        with self._lock:
            now = monotonic()
            for key, value in tuple(self._candidates.items()):
                if value.expires <= now:
                    del self._candidates[key]
            if self._transfer is not None and self._transfer.expires <= now:
                self._transfer = None
            if isinstance(packet, _Receipt):
                return {"receipt": self._receipt(packet.actor, packet.delivery_id)}
            if isinstance(packet, _Commit):
                return self._commit(packet, cancelled)
            if isinstance(packet, _Begin):
                if self._transfer is not None:
                    raise RepositorySequenceError("beichen.sequence.repository_busy")
                self._transfer = _Transfer(packet, now + _TTL)
                return {"transfer_id": packet.transfer_id, "next_offset": 0}
            transfer = self._transfer
            if transfer is None or (transfer.begin.transfer_id, transfer.begin.actor) != (packet.transfer_id, packet.actor):
                raise RepositorySequenceError("beichen.sequence.repository_capture_missing")
            if isinstance(packet, _Append):
                chunk = b64decode(packet.content_base64, validate=True)
                if (not 1 <= len(chunk) <= _CHUNK_BYTES or packet.offset != len(transfer.data)
                        or packet.offset + len(chunk) > transfer.begin.zip_size):
                    raise RepositorySequenceError("beichen.sequence.repository_request_invalid")
                transfer.data.extend(chunk)
                return {"transfer_id": packet.transfer_id, "next_offset": len(transfer.data)}
            self._transfer = None
            if isinstance(packet, _Abort):
                return {"aborted": True}
            original = transfer.begin
            raw = bytes(transfer.data)
            if len(raw) != original.zip_size or sha256(raw).hexdigest() != original.zip_sha256:
                raise RepositorySequenceError("beichen.sequence.repository_integrity_mismatch")
            _, manifest, files = _verify(raw, original.protocol_id, original.version)
            binding = {"pending_id": original.pending_id, "package_kind": "beichen_capability_protocol",
                "package_id": original.protocol_id, "version": original.version, "zip_sha256": original.zip_sha256,
                "owner_content_sha256": manifest.manifest_hash, "handbook_ref": "handbooks/beichen_capability_protocol_install.md",
                "members": [{"path": name, "sha256": sha256(content).hexdigest(), "size_bytes": len(content)}
                            for name, content in sorted(files.items())]}
            candidate_id = uuid4().hex
            self._candidates[candidate_id] = _Candidate(packet.actor, binding, raw, monotonic() + _TTL)
            while len(self._candidates) > 4:
                self._candidates.popitem(last=False)
            return {"candidate_id": candidate_id, "binding": binding}

    @staticmethod
    def _operation(actor, delivery_id):
        return "repository:" + canonical_json_hash([actor[0], actor[1], delivery_id])

    def _receipt(self, actor, delivery_id):
        operation = self._operation(actor, delivery_id)
        with self.author._lock, closing(self.author._connect()) as db:
            row = db.execute("SELECT registration_id,protocol_id,version,candidate_id,revision FROM registrations WHERE operation_id=? AND action='register'",
                             (operation,)).fetchone()
            if row is None:
                return None
            manifest = self.author.store.inspect_portable_candidate(row[3])
            active = False
            registry = self.author.registry
            if registry is not None and self.author.is_active(row[1]) and self.author.registered_candidate(row[1]) == row[3]:
                pin = ProtocolVersionPin(ref_id=row[1], version=row[2],
                    definition_hash=protocol_content_hash(self.author._candidate(row[3])))
                try:
                    loaded = registry.get_current_exact(pin)
                except (HubRuntimeError, ValueError):
                    pass
                else:
                    active = loaded.metadata.get("standard_registration_revision") == row[4]
        return {"delivery_id": delivery_id, "package_kind": "beichen_capability_protocol", "package_id": row[1],
                "version": row[2], "owner_content_sha256": manifest.manifest_hash, "owner_record_ref": row[0], "active": active}

    def _commit(self, packet, cancelled):
        candidate = self._candidates.get(packet.candidate_id)
        if candidate is None or candidate.actor != packet.actor:
            raise RepositorySequenceError("beichen.sequence.repository_capture_missing")
        binding = candidate.binding
        if any(getattr(packet, key) != binding[key] for key in ("pending_id", "zip_sha256", "owner_content_sha256")):
            raise RepositorySequenceError("beichen.sequence.repository_integrity_mismatch")
        if canonical_json_hash(binding) != packet.binding_sha256:
            raise RepositorySequenceError("beichen.sequence.repository_integrity_mismatch")
        if cancelled.is_set():
            raise RepositorySequenceError("beichen.sequence.repository_unavailable")
        protocol, expected, _ = _verify(candidate.raw, binding["package_id"], binding["version"])
        manifest, path = self.author.store.import_portable_zip(candidate.raw)
        if expected != manifest or manifest.manifest_hash != binding["owner_content_sha256"]:
            raise RepositorySequenceError("beichen.sequence.repository_integrity_mismatch")
        operation = self._operation(packet.actor, packet.delivery_id)
        fingerprint = canonical_json_hash([packet.review_id, packet.binding_sha256, binding,
                                           path.name, protocol_content_hash(protocol)])

        def check():
            if cancelled.is_set():
                raise RepositorySequenceError("beichen.sequence.repository_unavailable")

        # Use the original immutable history and CAS. Native delivery is not
        # an invented model execution ID and cannot replace an existing head.
        self.author._register_candidate(path.name, protocol, None, operation, fingerprint, check=check)
        receipt = self._receipt(packet.actor, packet.delivery_id)
        if receipt is None:
            raise RepositorySequenceError("beichen.sequence.repository_result_unknown")
        return receipt
