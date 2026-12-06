from __future__ import annotations

import sqlite3
import threading
from collections import OrderedDict
from datetime import datetime, timedelta, timezone
from typing import Any

from ..contracts import (
    CapabilityCatalogSnapshot,
    CapabilityDefinition,
    ControlMode,
    InvocationId,
    PromptSnapshot,
    PromptModuleId,
    RenderedPromptModule,
    RunId,
    SnapshotId,
    TraceCategory,
    TraceRecord,
    utc_now,
)
from ..errors import HUB_PROMPT_SNAPSHOT_SAVE_FAILED, HubRuntimeError
from .codec import PayloadCodec
from .sqlite_database import SQLiteDatabase
from .trace_repository import SQLiteTraceRepository


class SQLitePromptSnapshotRepository:
    _REUSE_RUN_LIMIT = 4

    def __init__(
        self,
        database: SQLiteDatabase,
        codec: PayloadCodec,
        trace_repository: SQLiteTraceRepository,
    ) -> None:
        self._database = database
        self._codec = codec
        self._trace_repository = trace_repository
        self._reuse_lock = threading.RLock()
        self._latest_by_run: OrderedDict[str, dict[str, Any]] = OrderedDict()

    def save(self, snapshot: PromptSnapshot) -> None:
        with self._reuse_lock:
            previous = self._latest_by_run.get(str(snapshot.run_id))
            storage_payload, reuse_candidate = self._storage_payload_and_cache(
                snapshot,
                reuse=previous,
            )
            encoded = self._codec.encode(storage_payload)
            trace = TraceRecord(
                category=TraceCategory.PROMPT_SNAPSHOT,
                name="prompt.snapshot.saved",
                source_component="beichen.prompting",
                run_id=snapshot.run_id,
                invocation_id=snapshot.invocation_id,
                event_id=snapshot.trigger_event_id,
                snapshot_id=snapshot.snapshot_id,
                occurred_at=snapshot.created_at,
                payload={
                    "snapshot_id": snapshot.snapshot_id,
                    "run_id": snapshot.run_id,
                    "invocation_id": snapshot.invocation_id,
                    "module_order": [
                        module.module_id.value for module in snapshot.modules
                    ],
                    "system_prompt_hash": snapshot.system_prompt_hash,
                    "messages_hash": snapshot.messages_hash,
                    "prompt_bundle_hash": snapshot.prompt_bundle_hash,
                    "capability_catalog_generation": (
                        snapshot.capability_catalog.generation
                    ),
                    "capability_catalog_hash": (
                        snapshot.capability_catalog.catalog_hash
                    ),
                    "control_mode": snapshot.control_mode.value,
                    "capability_ids": [
                        item.capability_id
                        for item in snapshot.capability_catalog.capabilities
                    ],
                    "sequence_protocol_catalog_generation": (
                        snapshot.sequence_protocol_catalog.generation
                        if snapshot.sequence_protocol_catalog is not None
                        else None
                    ),
                    "sequence_protocol_catalog_hash": (
                        snapshot.sequence_protocol_catalog.catalog_hash
                        if snapshot.sequence_protocol_catalog is not None
                        else None
                    ),
                    "payload_bytes": encoded.uncompressed_bytes,
                },
            )
            try:
                with self._database.transaction() as connection:
                    connection.execute(
                        """
                        INSERT INTO prompt_snapshots(
                            snapshot_id, run_id, invocation_id,
                            root_event_id, trigger_event_id, work_mode_id,
                            created_at, system_prompt_hash, messages_hash,
                            payload_codec, payload, payload_sha256, payload_bytes
                        ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                        """,
                        (
                            snapshot.snapshot_id,
                            snapshot.run_id,
                            snapshot.invocation_id,
                            snapshot.root_event_id,
                            snapshot.trigger_event_id,
                            snapshot.work_mode_id,
                            snapshot.created_at.astimezone(timezone.utc).isoformat(),
                            snapshot.system_prompt_hash,
                            snapshot.messages_hash,
                            encoded.codec,
                            encoded.payload,
                            encoded.sha256,
                            encoded.uncompressed_bytes,
                        ),
                    )
                    self._trace_repository.insert(connection, trace)
            except Exception as exc:
                raise HubRuntimeError(
                    HUB_PROMPT_SNAPSHOT_SAVE_FAILED,
                    "The prompt snapshot could not be saved.",
                ) from exc
            self._remember(str(snapshot.run_id), reuse_candidate)

    def get(self, snapshot_id: SnapshotId) -> PromptSnapshot:
        with self._reuse_lock:
            row = self._database.read_one(
                "SELECT * FROM prompt_snapshots WHERE snapshot_id = ?",
                (snapshot_id,),
            )
            if row is None:
                raise KeyError(f"prompt snapshot not found: {snapshot_id}")
            return self._decode_row(row)

    def latest(self) -> PromptSnapshot | None:
        with self._reuse_lock:
            row = self._database.read_one(
                """
                SELECT * FROM prompt_snapshots
                ORDER BY created_at DESC, snapshot_id DESC
                LIMIT 1
                """
            )
            return self._decode_row(row) if row is not None else None

    def latest_for_run(self, run_id: RunId) -> PromptSnapshot | None:
        with self._reuse_lock:
            row = self._database.read_one(
                """
                SELECT * FROM prompt_snapshots
                WHERE run_id = ?
                ORDER BY created_at DESC, snapshot_id DESC
                LIMIT 1
                """,
                (run_id,),
            )
            return self._decode_row(row) if row is not None else None

    def get_for_invocation(
        self,
        invocation_id: InvocationId,
    ) -> PromptSnapshot | None:
        with self._reuse_lock:
            row = self._database.read_one(
                "SELECT * FROM prompt_snapshots WHERE invocation_id = ?",
                (invocation_id,),
            )
            return self._decode_row(row) if row is not None else None

    def cleanup(
        self, *, retention_days: int, now: datetime | None = None,
    ) -> dict[str, Any]:
        current = (now or utc_now()).astimezone(timezone.utc)
        cutoff = (current - timedelta(days=max(0, retention_days - 1))).replace(
            hour=0, minute=0, second=0, microsecond=0,
        )
        cutoff_text = cutoff.isoformat()
        with self._reuse_lock:
            with self._database.transaction() as connection:
                notifications = connection.execute(
                    """
                    DELETE FROM trace_records
                    WHERE category = ? AND name = 'prompt.snapshot.saved'
                      AND snapshot_id IN (
                          SELECT snapshot_id FROM prompt_snapshots WHERE created_at < ?
                            AND NOT EXISTS (
                                SELECT 1 FROM model_result_pending p
                                JOIN prompt_snapshots root ON root.snapshot_id=p.snapshot_id
                                WHERE p.status='pending' AND root.run_id=prompt_snapshots.run_id
                                  AND substr(root.created_at,1,10)=substr(prompt_snapshots.created_at,1,10)
                            )
                      )
                    """,
                    (TraceCategory.PROMPT_SNAPSHOT.value, cutoff_text),
                ).rowcount
                snapshots = connection.execute(
                    """DELETE FROM prompt_snapshots WHERE created_at < ?
                       AND NOT EXISTS (SELECT 1 FROM model_result_pending p
                           JOIN prompt_snapshots root ON root.snapshot_id=p.snapshot_id
                           WHERE p.status='pending' AND root.run_id=prompt_snapshots.run_id
                             AND substr(root.created_at,1,10)=substr(prompt_snapshots.created_at,1,10))""",
                    (cutoff_text,),
                ).rowcount
            cutoff_day = cutoff.date().isoformat()
            for run_id, entry in tuple(self._latest_by_run.items()):
                if entry["utc_date"] < cutoff_day:
                    self._latest_by_run.pop(run_id)
        return {
            "cutoff_utc": cutoff_text,
            "deleted_snapshots": snapshots,
            "deleted_notifications": notifications,
        }

    def _decode_row(self, row: sqlite3.Row) -> PromptSnapshot:
        payload = self._codec.decode(
            codec=row["payload_codec"],
            payload=bytes(row["payload"]),
            sha256=row["payload_sha256"],
        )
        payload = self._resolve_storage_references(payload)
        storage_format = payload.get("storage_format")
        if storage_format in {"prompt_snapshot.v2", "prompt_snapshot.v3"}:
            payload = self._restore_compact_payload(payload)
        if "control_mode" not in payload:
            legacy_catalog = payload["capability_catalog"]
            migrated_catalog = CapabilityCatalogSnapshot.create(
                generation=int(legacy_catalog["generation"]),
                work_mode_id=int(legacy_catalog["work_mode_id"]),
                control_mode=ControlMode.PROJECT,
                capabilities=[
                    CapabilityDefinition.model_validate(item)
                    for item in legacy_catalog["capabilities"]
                ],
            )
            payload = {
                **payload,
                "control_mode": ControlMode.PROJECT.value,
                "capability_catalog": migrated_catalog.model_dump(mode="json"),
            }
        if "prompt_bundle_hash" not in payload:
            payload = {
                **payload,
                "prompt_bundle_hash": payload["messages_hash"],
            }
        return PromptSnapshot.model_validate(payload)

    @classmethod
    def _storage_payload(
        cls,
        snapshot: PromptSnapshot,
        *,
        reuse: dict[str, Any] | None = None,
    ) -> dict:
        payload, _ = cls._storage_payload_and_cache(snapshot, reuse=reuse)
        return payload

    @staticmethod
    def _storage_payload_and_cache(
        snapshot: PromptSnapshot,
        *,
        reuse: dict[str, Any] | None = None,
    ) -> tuple[dict, dict[str, Any]]:
        utc_date = snapshot.created_at.astimezone(timezone.utc).date().isoformat()
        # Whole UTC days can expire without decoding payloads or chasing refs.
        if reuse is not None and reuse["utc_date"] != utc_date:
            reuse = None
        payload = snapshot.model_dump(
            mode="json",
            exclude={"system_prompt", "modules"},
        )
        messages = list(payload["messages"])
        payload["messages"] = list(messages)
        catalog = payload.get("capability_catalog")
        sequence_catalog = payload.get("sequence_protocol_catalog")
        snapshot_id = str(snapshot.snapshot_id)
        origins: list[tuple[str, int]] = []
        prior_messages = reuse["messages"] if reuse is not None else ()
        prior_origins = reuse["message_origins"] if reuse is not None else ()
        for index, message in enumerate(messages):
            if index < len(prior_messages) and message == prior_messages[index]:
                origins.append(prior_origins[index])
            else:
                origins.append((snapshot_id, index))
        catalog_origin = snapshot_id
        sequence_origin = snapshot_id
        if reuse is not None:
            if catalog == reuse["capability_catalog"]:
                catalog_origin = reuse["capability_catalog_origin"]
            if sequence_catalog == reuse["sequence_protocol_catalog"]:
                sequence_origin = reuse["sequence_protocol_catalog_origin"]
        reuse_candidate = {
            "utc_date": utc_date,
            "messages": messages,
            "message_origins": tuple(origins),
            "capability_catalog": catalog,
            "capability_catalog_origin": catalog_origin,
            "sequence_protocol_catalog": sequence_catalog,
            "sequence_protocol_catalog_origin": sequence_origin,
        }
        payload["storage_format"] = "prompt_snapshot.v3"
        payload["module_descriptors"] = [
            {
                **module.model_dump(
                    mode="json",
                    exclude={"rendered_content", "rendered_block"},
                ),
                "rendered_content_characters": len(module.rendered_content),
                "rendered_block_characters": len(module.rendered_block),
            }
            for module in snapshot.modules
        ]
        if reuse is not None:
            stored_messages = payload["messages"]
            references: list[dict[str, Any] | None] = [None] * len(stored_messages)
            for index, message in enumerate(messages):
                if index >= len(prior_messages) or message != prior_messages[index]:
                    continue
                source_snapshot_id, source_index = prior_origins[index]
                stored_messages[index] = None
                references[index] = {
                    "source_snapshot_id": source_snapshot_id,
                    "source_index": source_index,
                }
            if any(reference is not None for reference in references):
                payload["message_references"] = references
            if catalog == reuse["capability_catalog"]:
                payload.pop("capability_catalog")
                payload["capability_catalog_reference"] = reuse[
                    "capability_catalog_origin"
                ]
            if sequence_catalog == reuse["sequence_protocol_catalog"]:
                payload.pop("sequence_protocol_catalog")
                payload["sequence_protocol_catalog_reference"] = reuse[
                    "sequence_protocol_catalog_origin"
                ]
        return payload, reuse_candidate

    def _remember(
        self,
        run_id: str,
        reuse_candidate: dict[str, Any],
    ) -> None:
        self._latest_by_run[run_id] = reuse_candidate
        self._latest_by_run.move_to_end(run_id)
        while len(self._latest_by_run) > self._REUSE_RUN_LIMIT:
            self._latest_by_run.popitem(last=False)

    def _resolve_storage_references(self, payload: dict) -> dict:
        message_refs = payload.get("message_references")
        catalog_ref = payload.get("capability_catalog_reference")
        sequence_ref = payload.get("sequence_protocol_catalog_reference")
        source_ids = {
            str(reference["source_snapshot_id"])
            for reference in (message_refs or ())
            if reference is not None
        }
        for reference in (catalog_ref, sequence_ref):
            if reference is not None:
                source_ids.add(str(reference))
        if not source_ids:
            return payload
        placeholders = ", ".join("?" for _ in source_ids)
        rows = self._database.read_all(
            f"SELECT * FROM prompt_snapshots WHERE snapshot_id IN ({placeholders})",
            tuple(sorted(source_ids)),
        )
        sources: dict[str, dict] = {}
        for row in rows:
            source = self._codec.decode(
                codec=row["payload_codec"],
                payload=bytes(row["payload"]),
                sha256=row["payload_sha256"],
            )
            sources[str(row["snapshot_id"])] = source
        if set(sources) != source_ids:
            raise ValueError("prompt snapshot reference source is missing")
        restored = dict(payload)
        if message_refs is not None:
            messages = list(restored["messages"])
            for index, reference in enumerate(message_refs):
                if reference is None:
                    continue
                source = sources[str(reference["source_snapshot_id"])]
                source_messages = source.get("messages")
                source_index = int(reference["source_index"])
                if (
                    not isinstance(source_messages, list)
                    or source_index >= len(source_messages)
                    or source_messages[source_index] is None
                ):
                    raise ValueError("prompt message reference is not flat")
                messages[index] = source_messages[source_index]
            restored["messages"] = messages
            restored.pop("message_references", None)
        if catalog_ref is not None:
            catalog = sources[str(catalog_ref)].get("capability_catalog")
            if catalog is None:
                raise ValueError("prompt capability catalog reference is not flat")
            restored["capability_catalog"] = catalog
            restored.pop("capability_catalog_reference", None)
        if sequence_ref is not None:
            source = sources[str(sequence_ref)]
            if "sequence_protocol_catalog" not in source:
                raise ValueError("prompt sequence catalog reference is not flat")
            restored["sequence_protocol_catalog"] = source[
                "sequence_protocol_catalog"
            ]
            restored.pop("sequence_protocol_catalog_reference", None)
        return restored

    @staticmethod
    def _restore_compact_payload(payload: dict) -> dict:
        restored = dict(payload)
        storage_format = restored.pop("storage_format", None)
        descriptors = restored.pop("module_descriptors")
        messages = restored["messages"]
        first_content = messages[0]["content"]
        system_prompt = first_content[0]["text"]
        modules = []
        cursor = 0
        for descriptor in descriptors:
            descriptor = dict(descriptor)
            module_id = PromptModuleId(descriptor["module_id"])
            begin = f"=== BEGIN BEICHEN MODULE: {module_id.value} ===\n"
            end = f"\n=== END BEICHEN MODULE: {module_id.value} ==="
            if storage_format == "prompt_snapshot.v3":
                content_characters = int(
                    descriptor.pop("rendered_content_characters")
                )
                block_characters = int(descriptor.pop("rendered_block_characters"))
                rendered_block = system_prompt[cursor : cursor + block_characters]
                rendered_content = rendered_block[
                    len(begin) : len(begin) + content_characters
                ]
                cursor += block_characters
                if cursor < len(system_prompt):
                    if system_prompt[cursor : cursor + 2] != "\n\n":
                        raise ValueError("prompt module separator is invalid")
                    cursor += 2
            else:
                start = system_prompt.find(begin, cursor)
                if start < 0:
                    raise ValueError(
                        f"prompt module start is missing: {module_id.value}"
                    )
                content_start = start + len(begin)
                content_end = system_prompt.find(end, content_start)
                if content_end < 0:
                    raise ValueError(f"prompt module end is missing: {module_id.value}")
                rendered_content = system_prompt[content_start:content_end]
                rendered_block = system_prompt[start : content_end + len(end)]
                cursor = content_end + len(end)
            if rendered_block != f"{begin}{rendered_content}{end}":
                raise ValueError(f"prompt module framing is invalid: {module_id.value}")
            modules.append(
                RenderedPromptModule.model_validate(
                    {
                        **descriptor,
                        "rendered_content": rendered_content,
                        "rendered_block": rendered_block,
                    }
                ).model_dump(mode="json")
            )
        if cursor != len(system_prompt):
            raise ValueError("prompt module lengths do not cover the system prompt")
        restored["system_prompt"] = system_prompt
        restored["modules"] = modules
        return restored
