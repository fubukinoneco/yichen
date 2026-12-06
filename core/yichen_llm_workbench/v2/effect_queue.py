from __future__ import annotations

from collections.abc import Callable
from pathlib import Path
from typing import Literal

from pydantic import Field, model_validator

from .contracts import WorkbenchV2Contract, canonical_json_bytes, canonical_sha256
from .identity_contracts import REFERENCE_PATTERN, SHA256_PATTERN
from .lifecycle import (
    EffectStartClaimRequest,
    EffectStartSinkClaim,
    _CrossProcessFileLock,
)
from .store.store import (
    _PinnedDirectoryAuthority,
    _PinnedRegularFileAuthority,
    _canonical_data_root,
)
from .store.store import (
    _StartupAuthorityGate,
    _write_pinned_regular_file,
)


EFFECT_QUEUE_SCHEMA_VERSION = "1.0"


class DurableEffectQueueError(RuntimeError):
    code = "llm.workbench.v2.effect_queue_error"


class DurableEffectQueueConflictError(DurableEffectQueueError):
    code = "llm.workbench.v2.effect_queue_conflict"


class DurableEffectQueueCorruptionError(DurableEffectQueueError):
    code = "llm.workbench.v2.effect_queue_corrupt"


def _claim_identity_sha256(request: EffectStartClaimRequest) -> str:
    effect = request.request
    return canonical_sha256(
        [
            effect.authority_ref,
            effect.kind,
            effect.task_execution_id,
            effect.idempotency_key,
        ]
    )


def _claim_receipt(
    request: EffectStartClaimRequest,
    *,
    queue_item_ref: str,
) -> dict[str, object]:
    effect = request.request
    return {
        "schema_version": EFFECT_QUEUE_SCHEMA_VERSION,
        "queue_item_ref": queue_item_ref,
        "authority_ref": effect.authority_ref,
        "kind": effect.kind,
        "task_execution_id": effect.task_execution_id,
        "idempotency_key": effect.idempotency_key,
        "authorization_payload_sha256": request.authorization_payload_sha256,
        "authorized_head_transaction_sha256": (
            request.authorized_head_transaction_sha256
        ),
        "authorized_sequence": request.authorized_sequence,
        "authorized_generation": request.authorized_generation,
        "request_sha256": request.request_sha256,
    }


class DurableEffectQueueItem(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = EFFECT_QUEUE_SCHEMA_VERSION
    queue_item_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    claim_identity_sha256: str = Field(pattern=SHA256_PATTERN)
    claim_request: EffectStartClaimRequest
    claim_request_sha256: str = Field(pattern=SHA256_PATTERN)
    sink_claim: EffectStartSinkClaim
    state: Literal["durably_enqueued"] = "durably_enqueued"
    enqueued_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_bindings(self) -> "DurableEffectQueueItem":
        effect = self.claim_request.request
        claim = self.sink_claim
        expected_identity = _claim_identity_sha256(self.claim_request)
        expected_receipt = _claim_receipt(
            self.claim_request,
            queue_item_ref=self.queue_item_ref,
        )
        if (
            self.claim_identity_sha256 != expected_identity
            or self.queue_item_ref != f"effect-claim-{expected_identity[:48]}"
            or self.claim_request_sha256 != canonical_sha256(self.claim_request)
            or claim.authority_ref != effect.authority_ref
            or claim.kind != effect.kind
            or claim.task_execution_id != effect.task_execution_id
            or claim.idempotency_key != effect.idempotency_key
            or claim.authorization_payload_sha256
            != self.claim_request.authorization_payload_sha256
            or claim.authorized_head_transaction_sha256
            != self.claim_request.authorized_head_transaction_sha256
            or claim.authorized_sequence != self.claim_request.authorized_sequence
            or claim.authorized_generation != self.claim_request.authorized_generation
            or claim.trusted_now_unix_ms != self.claim_request.trusted_now_unix_ms
            or claim.authorization_deadline_unix_ms
            != self.claim_request.authorization_deadline_unix_ms
            or claim.request_sha256 != self.claim_request.request_sha256
            or claim.sink_claim_ref != self.queue_item_ref
            or claim.sink_claim_receipt != expected_receipt
            or claim.started_at_unix_ms != self.enqueued_at_unix_ms
            or claim.artifact_refs != effect.artifact_refs
        ):
            raise ValueError("durable effect queue claim bindings disagree")
        return self


class DurableEffectClaimQueue:
    """Non-blocking durable B04 effect sink with exact idempotency binding."""

    def __init__(self, data_root: Path | str) -> None:
        self._configured_data_root = Path(data_root).expanduser().absolute()
        with _PinnedDirectoryAuthority(
            (self._configured_data_root,), create=True
        ) as configured_authority:
            self.data_root = _canonical_data_root(self._configured_data_root)
            configured_authority.verify()
            self._root = self.data_root / "v2_effect_queue"
            self._claims_root = self._root / "claims"
            self._locks_root = self._root / ".locks"
            self._global_lock_path = self._root / ".writer.lock"
            task_lock_root = self.data_root / "task_state_v2" / ".locks"
            with _PinnedDirectoryAuthority(
                (
                    self._root,
                    self._claims_root,
                    self._locks_root,
                    task_lock_root,
                ),
                create=True,
            ):
                configured_authority.verify()
        self._startup_gate = _StartupAuthorityGate(
            self.data_root,
            task_lock_root,
            authority_paths=(self._root, self._claims_root, self._locks_root),
        )
        self._startup_gate.initialize_empty_root()

    def _storage_authority(self, *, create: bool) -> _PinnedDirectoryAuthority:
        return _PinnedDirectoryAuthority(
            (
                self.data_root,
                self._root,
                self._claims_root,
                self._locks_root,
            ),
            create=create,
        )

    def _path(self, identity_sha256: str) -> Path:
        return self._claims_root / f"{identity_sha256}.json"

    def _lock_path(self, identity_sha256: str) -> Path:
        return self._locks_root / f"{identity_sha256}.lock"

    @staticmethod
    def _read(
        path: Path,
        *,
        validate: Callable[[DurableEffectQueueItem], None] | None = None,
    ) -> DurableEffectQueueItem:
        try:
            with _PinnedRegularFileAuthority(
                path,
                max_bytes=256 * 1024,
            ) as file_authority:
                item = DurableEffectQueueItem.model_validate_json(
                    file_authority.read_bytes()
                )
                if validate is not None:
                    validate(item)
                file_authority.verify()
                return item
        except FileNotFoundError:
            raise
        except DurableEffectQueueError:
            raise
        except Exception as exc:
            raise DurableEffectQueueCorruptionError(
                "durable effect claim is invalid"
            ) from exc

    def ensure_started_once(
        self,
        claim_request: EffectStartClaimRequest,
    ) -> EffectStartSinkClaim:
        with self._startup_gate.fresh_runtime_fence():
            return self._ensure_started_once_fenced(claim_request)

    def _ensure_started_once_startup_gate_held(
        self,
        claim_request: EffectStartClaimRequest,
        *,
        target_ref: str | None,
        source_head_sha256: str | None,
    ) -> EffectStartSinkClaim:
        if target_ref is None or source_head_sha256 is None:
            raise DurableEffectQueueError(
                "startup effect claim lacks its exact mutation binding"
            )
        with self._startup_gate.recovery_mutation_fence(
            operation="effect_queue.claim.recover",
            target_ref=target_ref,
            source_head_sha256=source_head_sha256,
        ):
            return self._ensure_started_once_fenced(claim_request)

    def _ensure_started_once_fenced(
        self,
        claim_request: EffectStartClaimRequest,
    ) -> EffectStartSinkClaim:
        if not isinstance(claim_request, EffectStartClaimRequest):
            raise TypeError("effect queue requires a typed claim request")
        identity_sha256 = _claim_identity_sha256(claim_request)
        path = self._path(identity_sha256)
        with (
            self._storage_authority(create=True) as authority,
            _CrossProcessFileLock(self._global_lock_path),
            _CrossProcessFileLock(self._lock_path(identity_sha256)),
        ):
            authority.verify()
            try:
                def validate_existing(existing: DurableEffectQueueItem) -> None:
                    if existing.claim_request != claim_request:
                        raise DurableEffectQueueConflictError(
                            "effect idempotency key is bound to another authorization"
                        )

                existing = self._read(path, validate=validate_existing)
            except FileNotFoundError:
                existing = None
            if existing is not None:
                authority.verify()
                return existing.sink_claim

            queue_item_ref = f"effect-claim-{identity_sha256[:48]}"
            receipt = _claim_receipt(
                claim_request,
                queue_item_ref=queue_item_ref,
            )
            effect = claim_request.request
            claim = EffectStartSinkClaim(
                authority_ref=effect.authority_ref,
                kind=effect.kind,
                task_execution_id=effect.task_execution_id,
                idempotency_key=effect.idempotency_key,
                authorization_payload_sha256=(
                    claim_request.authorization_payload_sha256
                ),
                authorized_head_transaction_sha256=(
                    claim_request.authorized_head_transaction_sha256
                ),
                authorized_sequence=claim_request.authorized_sequence,
                authorized_generation=claim_request.authorized_generation,
                trusted_now_unix_ms=claim_request.trusted_now_unix_ms,
                authorization_deadline_unix_ms=(
                    claim_request.authorization_deadline_unix_ms
                ),
                request_sha256=claim_request.request_sha256,
                sink_claim_ref=queue_item_ref,
                sink_claim_receipt=receipt,
                sink_claim_sha256=canonical_sha256(receipt),
                started_at_unix_ms=claim_request.trusted_now_unix_ms,
                artifact_refs=effect.artifact_refs,
            )
            item = DurableEffectQueueItem(
                queue_item_ref=queue_item_ref,
                claim_identity_sha256=identity_sha256,
                claim_request=claim_request,
                claim_request_sha256=canonical_sha256(claim_request),
                sink_claim=claim,
                enqueued_at_unix_ms=claim.started_at_unix_ms,
            )
            try:
                # Canonical encoding is needed for deterministic replay; keep
                # the destination handle pinned across write and verification.
                encoded = canonical_json_bytes(item)
                recovered_encoded = _write_pinned_regular_file(
                    path,
                    encoded,
                    create_only=True,
                )
            except Exception as exc:
                raise DurableEffectQueueError(
                    "durable effect claim could not be committed"
                ) from exc
            if recovered_encoded != encoded:
                raise DurableEffectQueueCorruptionError(
                    "durable effect claim failed read-after-write verification"
                )
            authority.verify()
            return item.sink_claim

    def list_enqueued(
        self,
        *,
        execution_ids: tuple[str, ...] | None = None,
    ) -> tuple[DurableEffectQueueItem, ...]:
        allowed = set(execution_ids) if execution_ids is not None else None
        if execution_ids is not None and len(allowed) != len(execution_ids):
            raise ValueError("effect queue execution filter contains duplicates")
        with (
            self._storage_authority(create=False) as authority,
            _CrossProcessFileLock(self._global_lock_path),
        ):
            authority.verify()
            items: list[DurableEffectQueueItem] = []
            seen_refs: set[str] = set()
            for path in sorted(self._claims_root.iterdir(), key=lambda item: item.name):
                if path.suffix != ".json":
                    raise DurableEffectQueueCorruptionError(
                        "effect queue contains an unexpected entry"
                    )
                identity_sha256 = path.stem
                if len(identity_sha256) != 64 or any(
                    character not in "0123456789abcdef"
                    for character in identity_sha256
                ):
                    raise DurableEffectQueueCorruptionError(
                        "effect claim filename is invalid"
                    )
                def validate_item(item: DurableEffectQueueItem) -> None:
                    if item.claim_identity_sha256 != identity_sha256:
                        raise DurableEffectQueueCorruptionError(
                            "effect claim is stored under another identity"
                        )
                    if item.queue_item_ref in seen_refs:
                        raise DurableEffectQueueCorruptionError(
                            "effect queue item identity is duplicated"
                        )
                    seen_refs.add(item.queue_item_ref)

                item = self._read(path, validate=validate_item)
                if allowed is None or item.sink_claim.task_execution_id in allowed:
                    items.append(item)
            authority.verify()
            return tuple(items)


__all__ = [
    "DurableEffectClaimQueue",
    "DurableEffectQueueConflictError",
    "DurableEffectQueueCorruptionError",
    "DurableEffectQueueError",
    "DurableEffectQueueItem",
    "EFFECT_QUEUE_SCHEMA_VERSION",
]
