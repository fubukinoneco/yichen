from __future__ import annotations

import os
import shutil
from contextlib import ExitStack
from dataclasses import dataclass
from enum import StrEnum
from pathlib import Path
from typing import Callable, Literal

from pydantic import Field, field_validator, model_validator

from ..contracts import (
    FinalLedgerRecord,
    RequiredTrue,
    WorkbenchV2Contract,
    canonical_sha256,
)
from ..identity_contracts import REFERENCE_PATTERN, SHA256_PATTERN
from .records import STORE_SCHEMA_VERSION
from .store import (
    ImmutableJsonLedger,
    StoreError,
    TaskExecutionStore,
    _PinnedDirectoryAuthority,
    _PinnedRegularFileAuthority,
    _WriterFileLock,
    _canonical_data_root,
    _active_live_epoch_for_root,
    _fsync_directory,
    _invalidate_live_ledger_state_for_root,
    _retained_history_data_root,
)


class AuxiliaryCleanupError(StoreError):
    code = "llm.workbench.v2.auxiliary_cleanup_error"


class AuxiliaryCleanupConflictError(AuxiliaryCleanupError):
    code = "llm.workbench.v2.auxiliary_cleanup_conflict"


class AuxiliaryCleanupCorruptionError(AuxiliaryCleanupError):
    code = "llm.workbench.v2.auxiliary_cleanup_corrupt"


class AuxiliaryRootKind(StrEnum):
    EFFECT_QUEUE = "v2_effect_queue"
    PROVIDER_ATTEMPTS = "v2_provider_attempts"
    CHILD_RUNTIME = "v2_child_runtime"
    CHILD_COMPLETION_DELIVERY = "v2_child_completion_delivery"
    CHILD_CONSUME_AUTHORIZATIONS = "v2_child_consume_authorizations"


AUXILIARY_ROOT_ORDER = (
    AuxiliaryRootKind.EFFECT_QUEUE,
    AuxiliaryRootKind.PROVIDER_ATTEMPTS,
    AuxiliaryRootKind.CHILD_RUNTIME,
    AuxiliaryRootKind.CHILD_COMPLETION_DELIVERY,
    AuxiliaryRootKind.CHILD_CONSUME_AUTHORIZATIONS,
)

_LEGACY_AUXILIARY_ROOT_ORDER = AUXILIARY_ROOT_ORDER[:-1]


class AuxiliaryCleanupTarget(WorkbenchV2Contract):
    root_kind: AuxiliaryRootKind
    item_keys: tuple[str, ...] = Field(max_length=16_384)
    inventory_sha256: str = Field(pattern=SHA256_PATTERN)

    @field_validator("item_keys")
    @classmethod
    def validate_item_keys(cls, value: tuple[str, ...]) -> tuple[str, ...]:
        if value != tuple(sorted(set(value))):
            raise ValueError("auxiliary item keys must be sorted and unique")
        if any(not _is_sha256(item) for item in value):
            raise ValueError("auxiliary item key is not a canonical digest")
        return value

    @model_validator(mode="after")
    def validate_inventory_digest(self) -> "AuxiliaryCleanupTarget":
        if self.inventory_sha256 != canonical_sha256(list(self.item_keys)):
            raise ValueError("auxiliary inventory digest does not match")
        return self


class AuxiliaryCleanupManifest(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = STORE_SCHEMA_VERSION
    manifest_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    final_record_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    final_record_sha256: str = Field(pattern=SHA256_PATTERN)
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    post_final_record_commit: RequiredTrue
    retained_history_required: bool = False
    targets: tuple[AuxiliaryCleanupTarget, ...] = Field(min_length=4, max_length=5)
    created_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_manifest(self) -> "AuxiliaryCleanupManifest":
        root_order = tuple(target.root_kind for target in self.targets)
        if root_order not in {AUXILIARY_ROOT_ORDER, _LEGACY_AUXILIARY_ROOT_ORDER}:
            raise ValueError("auxiliary cleanup roots must use the canonical order")
        return self

    def validate_against_final_record(
        self,
        record: FinalLedgerRecord,
    ) -> "AuxiliaryCleanupManifest":
        if (
            self.final_record_id != record.final_record_id
            or self.final_record_sha256 != canonical_sha256(record)
            or self.task_execution_id != record.task_execution_id
            or self.created_at_unix_ms < record.finalized_at_unix_ms
        ):
            raise ValueError("auxiliary cleanup manifest is not bound to FinalLedger")
        return self


class AuxiliaryCleanupReceipt(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = STORE_SCHEMA_VERSION
    cleanup_receipt_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    manifest_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    manifest_sha256: str = Field(pattern=SHA256_PATTERN)
    final_record_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    root_kind: AuxiliaryRootKind
    inventory_sha256: str = Field(pattern=SHA256_PATTERN)
    item_count: int = Field(ge=0)
    post_final_record_commit: RequiredTrue
    verified_absent: RequiredTrue
    committed_at_unix_ms: int = Field(ge=0)

    def validate_against_manifest(
        self,
        manifest: AuxiliaryCleanupManifest,
    ) -> "AuxiliaryCleanupReceipt":
        target = next(
            (item for item in manifest.targets if item.root_kind is self.root_kind),
            None,
        )
        if (
            target is None
            or self.manifest_id != manifest.manifest_id
            or self.manifest_sha256 != canonical_sha256(manifest)
            or self.final_record_id != manifest.final_record_id
            or self.task_execution_id != manifest.task_execution_id
            or self.inventory_sha256 != target.inventory_sha256
            or self.item_count != len(target.item_keys)
            or self.committed_at_unix_ms < manifest.created_at_unix_ms
        ):
            raise ValueError("auxiliary cleanup receipt does not close its manifest target")
        return self


@dataclass(frozen=True, slots=True)
class _RootLayout:
    kind: AuxiliaryRootKind
    item_root_parts: tuple[str, ...]
    item_is_file: bool
    ledger_id_prefix: str | None = None
    ledger_kind: str | None = None
    lock_parts: tuple[tuple[str, ...], ...] = ()
    global_lock_parts: tuple[str, ...] | None = None


_ROOT_LAYOUTS = {
    AuxiliaryRootKind.EFFECT_QUEUE: _RootLayout(
        kind=AuxiliaryRootKind.EFFECT_QUEUE,
        item_root_parts=("v2_effect_queue", "claims"),
        item_is_file=True,
        lock_parts=(("v2_effect_queue", ".locks", "{key}.lock"),),
        global_lock_parts=("v2_effect_queue", ".writer.lock"),
    ),
    AuxiliaryRootKind.PROVIDER_ATTEMPTS: _RootLayout(
        kind=AuxiliaryRootKind.PROVIDER_ATTEMPTS,
        item_root_parts=("v2_provider_attempts", "attempts"),
        item_is_file=False,
        ledger_id_prefix="provider-attempt:",
        ledger_kind="provider_attempt",
        lock_parts=(
            ("v2_provider_attempts", ".dispatch_locks", "{key}.lock"),
            ("v2_provider_attempts", ".locks", "{key}.lock"),
        ),
    ),
    AuxiliaryRootKind.CHILD_RUNTIME: _RootLayout(
        kind=AuxiliaryRootKind.CHILD_RUNTIME,
        item_root_parts=("v2_child_runtime", "executions"),
        item_is_file=False,
        ledger_id_prefix="b08-child-runtime:",
        ledger_kind="b08_child_runtime",
        lock_parts=(
            ("v2_child_runtime", ".locks", "{key}.dispatch.lock"),
            ("v2_child_runtime", ".locks", "{key}.lock"),
        ),
    ),
    AuxiliaryRootKind.CHILD_COMPLETION_DELIVERY: _RootLayout(
        kind=AuxiliaryRootKind.CHILD_COMPLETION_DELIVERY,
        item_root_parts=("v2_child_completion_delivery", "items"),
        item_is_file=False,
        ledger_id_prefix="b08-completion-delivery:",
        ledger_kind="b08_completion_delivery",
        lock_parts=(("v2_child_completion_delivery", ".locks", "{key}.lock"),),
    ),
    AuxiliaryRootKind.CHILD_CONSUME_AUTHORIZATIONS: _RootLayout(
        kind=AuxiliaryRootKind.CHILD_CONSUME_AUTHORIZATIONS,
        item_root_parts=("v2_child_consume_authorizations", "items"),
        item_is_file=False,
        ledger_id_prefix="b08-child-consume:",
        ledger_kind="b08_child_consume_authorization",
        lock_parts=(("v2_child_consume_authorizations", ".locks", "{key}.lock"),),
    ),
}


class _AuxiliaryStoreCleanup:
    def __init__(
        self,
        data_root: Path | str,
        *,
        fault_injector: Callable[[str, Path], None] | None = None,
    ) -> None:
        configured = Path(data_root).expanduser().absolute()
        with _PinnedDirectoryAuthority((configured,), create=True) as authority:
            self.data_root = _canonical_data_root(configured)
            authority.verify()
        self.fault_injector = fault_injector
        roots = tuple(
            self.data_root.joinpath(*layout.item_root_parts)
            for layout in _ROOT_LAYOUTS.values()
        )
        lock_roots = tuple(
            dict.fromkeys(
                path.parent
                for layout in _ROOT_LAYOUTS.values()
                for path in self._lock_paths(layout, "0" * 64)
            )
        )
        with _PinnedDirectoryAuthority(
            (self.data_root, *roots, *lock_roots),
            create=True,
        ):
            pass

    def inventory(self, execution_id: str) -> tuple[AuxiliaryCleanupTarget, ...]:
        targets = []
        for kind in AUXILIARY_ROOT_ORDER:
            keys = self._execution_keys(_ROOT_LAYOUTS[kind], execution_id)
            targets.append(
                AuxiliaryCleanupTarget(
                    root_kind=kind,
                    item_keys=keys,
                    inventory_sha256=canonical_sha256(list(keys)),
                )
            )
        return tuple(targets)

    def cleanup_target(
        self,
        *,
        execution_id: str,
        target: AuxiliaryCleanupTarget,
        retain_history: bool = False,
    ) -> int:
        layout = _ROOT_LAYOUTS[target.root_kind]
        for key in target.item_keys:
            self._cleanup_item(
                layout,
                key=key,
                execution_id=execution_id,
                retain_history=retain_history,
            )
        self.verify_target_disposition(
            execution_id=execution_id,
            target=target,
            retain_history=retain_history,
        )
        return len(target.item_keys)

    def verify_target_absent(
        self,
        *,
        execution_id: str,
        target: AuxiliaryCleanupTarget,
        retain_history: bool = False,
    ) -> None:
        retained_items = self.verify_target_disposition(
            execution_id=execution_id, target=target, retain_history=retain_history,
        )
        layout = _ROOT_LAYOUTS[target.root_kind]
        retained_data_root = _retained_history_data_root(self.data_root, execution_id)
        for key, retained in retained_items:
            if self._item_execution_id(
                layout, key, path=retained,
                writer_lock_path=(
                    retained_data_root.joinpath(*layout.lock_parts[-1][:-1]).joinpath(
                        layout.lock_parts[-1][-1].format(key=key)
                    ) if layout.lock_parts else None
                ),
            ) != execution_id:
                raise AuxiliaryCleanupConflictError(
                    f"{layout.kind.value} retained history changed owner"
                )

    def verify_target_disposition(
        self,
        *,
        execution_id: str,
        target: AuxiliaryCleanupTarget,
        retain_history: bool = False,
    ) -> tuple[tuple[str, Path], ...]:
        """Check cleanup placement, not admission of retained ledger contents.

        Item cleanup owns admission before moving; history publication/opening
        owns fresh content verification. A disposition receipt cannot replace it.
        """
        layout = _ROOT_LAYOUTS[target.root_kind]
        root = self.data_root.joinpath(*layout.item_root_parts)
        retained_root = _retained_history_data_root(
            self.data_root,
            execution_id,
        ).joinpath(*layout.item_root_parts)
        retained_items = []
        for key in target.item_keys:
            source = root / (f"{key}.json" if layout.item_is_file else key)
            tombstone = root / (
                f".cleanup-{key}.json"
                if layout.item_is_file
                else f".cleanup-{key}"
            )
            if source.exists() or tombstone.exists():
                raise AuxiliaryCleanupConflictError(
                    f"{layout.kind.value} cleanup receipt no longer proves absence"
                )
            retained = retained_root / (
                f"{key}.json" if layout.item_is_file else key
            )
            if retain_history:
                if not retained.exists():
                    raise AuxiliaryCleanupConflictError(
                        f"{layout.kind.value} retained history is missing"
                    )
                if TaskExecutionStore._is_redirected_path(retained):
                    raise AuxiliaryCleanupCorruptionError(
                        f"{layout.kind.value} retained history is redirected"
                    )
                retained_items.append((key, retained))
            elif retained.exists():
                raise AuxiliaryCleanupConflictError(
                    f"{layout.kind.value} unexpectedly retained deleted data"
                )
        return tuple(retained_items)

    def _execution_keys(
        self,
        layout: _RootLayout,
        execution_id: str,
    ) -> tuple[str, ...]:
        root = self.data_root.joinpath(*layout.item_root_parts)
        keys = []
        global_lock = (
            _WriterFileLock(self.data_root.joinpath(*layout.global_lock_parts))
            if layout.global_lock_parts is not None
            else None
        )
        with ExitStack() as stack:
            if global_lock is not None:
                stack.enter_context(global_lock)
            with _PinnedDirectoryAuthority((self.data_root, root), create=True) as authority:
                authority.verify()
                for path in sorted(root.iterdir(), key=lambda item: item.name):
                    if path.name.startswith(".cleanup-"):
                        continue
                    key = path.stem if layout.item_is_file else path.name
                    if not _is_sha256(key):
                        raise AuxiliaryCleanupCorruptionError(
                            f"{layout.kind.value} contains an unexpected item"
                        )
                    belongs = self._item_execution_id(layout, key) == execution_id
                    if belongs:
                        keys.append(key)
                authority.verify()
        return tuple(keys)

    def _item_execution_id(
        self,
        layout: _RootLayout,
        key: str,
        *,
        path: Path | None = None,
        writer_lock_path: Path | None = None,
    ) -> str:
        root = self.data_root.joinpath(*layout.item_root_parts)
        path = path or root / (f"{key}.json" if layout.item_is_file else key)
        if layout.item_is_file:
            try:
                from ..effect_queue import DurableEffectQueueItem

                with _PinnedRegularFileAuthority(path, max_bytes=256 * 1024) as authority:
                    payload = DurableEffectQueueItem.model_validate_json(
                        authority.read_bytes()
                    )
                    authority.verify()
                request_execution = payload.claim_request.request.task_execution_id
                if payload.claim_identity_sha256 != key:
                    raise ValueError("effect queue ownership disagrees")
                return request_execution
            except Exception as exc:
                raise AuxiliaryCleanupCorruptionError(
                    "effect queue item cannot prove its TaskExecution owner"
                ) from exc
        if path.is_symlink() or not path.is_dir():
            raise AuxiliaryCleanupCorruptionError(
                f"{layout.kind.value} item is redirected or not a directory"
            )
        lock_path = writer_lock_path or self._lock_paths(layout, key)[-1]
        try:
            transactions = ImmutableJsonLedger(
                path,
                ledger_id=f"{layout.ledger_id_prefix}{key}",
                ledger_kind=str(layout.ledger_kind),
                writer_lock_path=lock_path,
                trusted_runtime_root=(self.data_root if path == root / key else None),
            ).read_transactions()
        except StoreError as exc:
            raise AuxiliaryCleanupCorruptionError(
                f"{layout.kind.value} ledger cannot prove ownership"
            ) from exc
        execution_ids = {
            event.task_execution_id
            for transaction in transactions
            for event in transaction.events
        }
        if len(execution_ids) != 1:
            raise AuxiliaryCleanupCorruptionError(
                f"{layout.kind.value} ledger has no exact TaskExecution owner"
            )
        return next(iter(execution_ids))

    def _cleanup_item(
        self,
        layout: _RootLayout,
        *,
        key: str,
        execution_id: str,
        retain_history: bool,
    ) -> None:
        root = self.data_root.joinpath(*layout.item_root_parts)
        source = root / (f"{key}.json" if layout.item_is_file else key)
        tombstone = root / (
            f".cleanup-{key}.json" if layout.item_is_file else f".cleanup-{key}"
        )
        retained_data_root = _retained_history_data_root(
            self.data_root,
            execution_id,
        )
        retained_root = retained_data_root.joinpath(*layout.item_root_parts)
        retained = retained_root / (
            f"{key}.json" if layout.item_is_file else key
        )
        retained_lock_paths = tuple(
            retained_data_root.joinpath(
                *(part.format(key=key) for part in parts)
            )
            for parts in layout.lock_parts
        )
        lock_paths = self._lock_paths(layout, key)
        with ExitStack() as stack:
            if layout.global_lock_parts is not None:
                stack.enter_context(
                    _WriterFileLock(
                        self.data_root.joinpath(*layout.global_lock_parts)
                    )
                )
            for lock_path in lock_paths:
                stack.enter_context(_WriterFileLock(lock_path))
            pinned_roots = [self.data_root, root]
            if retain_history:
                pinned_roots.extend((retained_data_root, retained_root))
                for lock_path in retained_lock_paths:
                    pinned_roots.append(lock_path.parent)
            with _PinnedDirectoryAuthority(
                tuple(dict.fromkeys(pinned_roots)),
                create=True,
            ) as authority:
                authority.verify()
                if sum(int(path.exists()) for path in (source, tombstone, retained)) > 1:
                    raise AuxiliaryCleanupConflictError(
                        f"{layout.kind.value} has multiple live or retained copies"
                    )
                admitted_identity = None
                if source.exists():
                    if self._item_execution_id(layout, key) != execution_id:
                        raise AuxiliaryCleanupConflictError(
                            f"{layout.kind.value} item belongs to another TaskExecution"
                        )
                    admitted_identity = source.stat(follow_symlinks=False)
                    if not layout.item_is_file:
                        _invalidate_live_ledger_state_for_root(
                            self.data_root, ledger_root=source,
                            ledger_id=f"{layout.ledger_id_prefix}{key}",
                            ledger_kind=str(layout.ledger_kind),
                        )
                    epoch = _active_live_epoch_for_root(self.data_root)
                    if epoch is not None:
                        epoch.invalidate_task_values(execution_id, include_immutable=False)
                    os.replace(source, tombstone)
                    _fsync_directory(root)
                    if self.fault_injector is not None:
                        self.fault_injector(
                            f"auxiliary_cleanup.{layout.kind.value}.after_tombstone_move",
                            tombstone,
                        )
                if tombstone.exists():
                    if TaskExecutionStore._is_redirected_path(tombstone):
                        raise AuxiliaryCleanupCorruptionError(
                            f"{layout.kind.value} cleanup tombstone is redirected"
                        )
                    if admitted_identity is not None and not os.path.samestat(
                        admitted_identity, tombstone.stat(follow_symlinks=False),
                    ):
                        raise AuxiliaryCleanupCorruptionError(
                            f"{layout.kind.value} moved item identity changed"
                        )
                    if admitted_identity is None and self._item_execution_id(
                        layout,
                        key,
                        path=tombstone,
                    ) != execution_id:
                        raise AuxiliaryCleanupConflictError(
                            f"{layout.kind.value} tombstone belongs to another TaskExecution"
                        )
                    if retain_history:
                        os.replace(tombstone, retained)
                        _fsync_directory(retained_root)
                    elif layout.item_is_file:
                        tombstone.unlink()
                    else:
                        shutil.rmtree(tombstone)
                    _fsync_directory(root)
                if retain_history and retained.exists():
                    if TaskExecutionStore._is_redirected_path(retained):
                        raise AuxiliaryCleanupCorruptionError(
                            f"{layout.kind.value} retained item is redirected"
                        )
                    if admitted_identity is not None and not os.path.samestat(
                        admitted_identity, retained.stat(follow_symlinks=False),
                    ):
                        raise AuxiliaryCleanupCorruptionError(
                            f"{layout.kind.value} retained item identity changed"
                        )
                    retained_writer_lock = (
                        retained_lock_paths[-1] if retained_lock_paths else None
                    )
                    if admitted_identity is None and self._item_execution_id(
                        layout,
                        key,
                        path=retained,
                        writer_lock_path=retained_writer_lock,
                    ) != execution_id:
                        raise AuxiliaryCleanupConflictError(
                            f"{layout.kind.value} retained item belongs to another TaskExecution"
                        )
                authority.verify()
        for lock_path in lock_paths:
            try:
                lock_path.unlink(missing_ok=True)
            except OSError as exc:
                raise AuxiliaryCleanupError(
                    f"{layout.kind.value} item lock could not be removed"
                ) from exc
        if (
            source.exists()
            or tombstone.exists()
            or (retain_history and not retained.exists())
        ):
            raise AuxiliaryCleanupError(
                f"{layout.kind.value} item disposition did not become durable"
            )

    def _lock_paths(self, layout: _RootLayout, key: str) -> tuple[Path, ...]:
        return tuple(
            self.data_root.joinpath(
                *(part.format(key=key) for part in parts)
            )
            for parts in layout.lock_parts
        )


def _is_sha256(value: str) -> bool:
    return len(value) == 64 and all(character in "0123456789abcdef" for character in value)


__all__ = [
    "AUXILIARY_ROOT_ORDER",
    "AuxiliaryCleanupConflictError",
    "AuxiliaryCleanupCorruptionError",
    "AuxiliaryCleanupError",
    "AuxiliaryCleanupManifest",
    "AuxiliaryCleanupReceipt",
    "AuxiliaryCleanupTarget",
    "AuxiliaryRootKind",
]
