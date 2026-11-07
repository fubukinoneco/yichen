from __future__ import annotations

from .contracts import (
    FinalLedgerRecord,
    TaskOriginEnvelope,
    canonical_sha256,
)


def task_ref_scope_payload(
    *,
    origin: TaskOriginEnvelope,
    task_port_ref: str,
) -> dict[str, object]:
    return {
        "owner_namespace": origin.owner.owner_namespace,
        "owner_id": origin.owner.owner_id,
        "origin_kind": origin.origin_kind.value,
        "caller_ref": origin.caller_ref,
        "task_port_ref": task_port_ref,
    }


def public_task_ref(
    *,
    origin: TaskOriginEnvelope,
    task_port_ref: str,
    execution_id: str,
) -> str:
    return "task:" + canonical_sha256(
        {
            "kind": "workbench-standard-task-ref.v1",
            **task_ref_scope_payload(origin=origin, task_port_ref=task_port_ref),
            "execution_id": execution_id,
        }
    )


def final_public_task_ref(record: FinalLedgerRecord) -> str:
    synthetic_origin = TaskOriginEnvelope(
        envelope_kind="trusted_task_origin",
        origin_kind=record.origin_kind,
        owner=record.owner,
        caller_ref=record.caller_ref,
        authenticated=True,
        authentication_context_ref="durable-final-projection",
        beichen_consultation_allowed=False,
    )
    return public_task_ref(
        origin=synthetic_origin,
        task_port_ref=record.task_port_ref,
        execution_id=record.task_execution_id,
    )


__all__ = [
    "final_public_task_ref",
    "public_task_ref",
    "task_ref_scope_payload",
]
