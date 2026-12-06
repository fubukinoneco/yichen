from __future__ import annotations

import json
import hashlib
from datetime import datetime, timezone
from typing import Annotated, Any, Literal
from uuid import uuid4

from pydantic import BaseModel, ConfigDict, StringConstraints


SCHEMA_VERSION: Literal["1.0"] = "1.0"

EventId = Annotated[str, StringConstraints(pattern=r"^evt_[0-9a-f]{32}$")]
ResponseId = Annotated[str, StringConstraints(pattern=r"^resp_[0-9a-f]{32}$")]
AttachmentId = Annotated[str, StringConstraints(pattern=r"^att_[0-9a-f]{32}$")]
RunId = Annotated[str, StringConstraints(pattern=r"^run_[0-9a-f]{32}$")]
LogicalWorkThreadId = Annotated[
    str,
    StringConstraints(pattern=r"^lwt_[0-9a-f]{32}$"),
]
InvocationId = Annotated[str, StringConstraints(pattern=r"^inv_[0-9a-f]{32}$")]
ToolCallId = Annotated[str, StringConstraints(pattern=r"^call_[0-9a-f]{32}$")]
ExecutionId = Annotated[str, StringConstraints(pattern=r"^exec_[0-9a-f]{32}$")]
WaitId = Annotated[str, StringConstraints(pattern=r"^wait_[0-9a-f]{32}$")]
ScheduleId = Annotated[str, StringConstraints(pattern=r"^sched_[0-9a-f]{32}$")]
SnapshotId = Annotated[str, StringConstraints(pattern=r"^snap_[0-9a-f]{32}$")]
TraceRecordId = Annotated[str, StringConstraints(pattern=r"^trc_[0-9a-f]{32}$")]


class ContractModel(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal["1.0"] = SCHEMA_VERSION


def utc_now() -> datetime:
    return datetime.now(timezone.utc)


def ensure_utc(value: datetime) -> datetime:
    if value.tzinfo is None or value.utcoffset() is None:
        raise ValueError("datetime must include timezone information")
    return value.astimezone(timezone.utc)


def ensure_json_serializable(value: Any, *, field_name: str) -> Any:
    try:
        json.dumps(value, ensure_ascii=False)
    except (TypeError, ValueError) as exc:
        raise ValueError(f"{field_name} must be JSON serializable") from exc
    return value


def _new_id(prefix: str) -> str:
    return f"{prefix}_{uuid4().hex}"


def new_event_id() -> EventId:
    return _new_id("evt")


def new_response_id() -> ResponseId:
    return _new_id("resp")


def response_id_for_emission(run_id: RunId, emission_key: str) -> ResponseId:
    if not emission_key.strip():
        raise ValueError("emission_key cannot be empty")
    digest = hashlib.sha256(
        f"{run_id}\0{emission_key}".encode("utf-8")
    ).hexdigest()[:32]
    return f"resp_{digest}"


def new_attachment_id() -> AttachmentId:
    return _new_id("att")


def new_run_id() -> RunId:
    return _new_id("run")


def new_logical_work_thread_id() -> LogicalWorkThreadId:
    return _new_id("lwt")


def new_invocation_id() -> InvocationId:
    return _new_id("inv")


def new_tool_call_id() -> ToolCallId:
    return _new_id("call")


def new_execution_id() -> ExecutionId:
    return _new_id("exec")


def new_wait_id() -> WaitId:
    return _new_id("wait")


def new_schedule_id() -> ScheduleId:
    return _new_id("sched")


def new_snapshot_id() -> SnapshotId:
    return _new_id("snap")


def new_trace_record_id() -> TraceRecordId:
    return _new_id("trc")
