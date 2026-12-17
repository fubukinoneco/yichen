from __future__ import annotations

import hashlib
import json
import threading
from collections.abc import Callable
from datetime import datetime
from typing import Any, Protocol
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError

from ..contracts import (
    ContextFragment,
    ContextQuery,
)
from ..governance.capabilities import (
    PROPOSAL_VIEW_OPERATION,
    _proposal_model_projection,
)
from ..governance.contracts import ProposalKind, ProposalState
from .notebook_v3 import (
    ActiveStatusSnapshot,
    SQLiteNotebookV3Repository,
    ThreadLedgerRef,
)


COGNITION_QUERY_MAX_UTF8_BYTES = 4_096
_COGNITION_QUERY_OMISSION_MARKER = "\n[中段按字节确定性省略]\n"
_NOTEBOOK_GOVERNANCE_PROPOSAL_LIMIT = 32


class CognitionHostBridge(Protocol):
    def request(
        self,
        run_id: str,
        operation: str,
        payload: dict[str, object],
    ) -> dict[str, object]: ...


def _recovery_cache_is_active(checker: Callable[[], bool] | None) -> bool:
    """Fail closed when the recovery-isolation state cannot be inspected."""

    if checker is None:
        return False
    try:
        return bool(checker())
    except Exception:
        return True


class WaitingAgentTaskReader(Protocol):
    """Read only Beichen's local asynchronous-task wait projection."""

    def list_waiting_tasks(self, *, limit: int = 128) -> tuple[Any, ...]:
        ...


class HostCognitionContextProvider:
    provider_id = "xingshi.host_cognition"

    def __init__(
        self,
        bridge: CognitionHostBridge,
        *,
        fast_map_limit: int = 4,
        relationship_limit: int = 0,
        byte_limit: int = 12_000,
        recovery_active: Callable[[], bool] | None = None,
    ) -> None:
        if not 1 <= fast_map_limit <= 4:
            raise ValueError("cognition candidate limit must be between 1 and 4")
        if not 0 <= relationship_limit <= 64:
            raise ValueError("legacy relationship limit must be between 0 and 64")
        if not 1_024 <= byte_limit <= 40_960:
            raise ValueError("cognition context byte limit is invalid")
        self._bridge = bridge
        self._fast_map_limit = fast_map_limit
        self._byte_limit = byte_limit
        self._recovery_active = recovery_active
        self._state_lock = threading.Lock()
        self._last_error_code: str | None = None

    def query(self, query: ContextQuery) -> list[ContextFragment]:
        """Surface read failures to the composite's conversation fail-open boundary."""

        if _recovery_cache_is_active(self._recovery_active):
            with self._state_lock:
                self._last_error_code = None
            return []
        query_text = (query.query_text or "").strip()
        if not query_text:
            with self._state_lock:
                self._last_error_code = None
            return []
        try:
            projected_query, projection_receipt = _project_cognition_query_text(query_text)
            response = self._bridge.request(
                str(query.run_id),
                "xingshi.cognition.context",
                {
                    "query_text": projected_query,
                    "source_adapter": query.source_adapter,
                    "source_instance_id": query.source_instance_id,
                    "actor_kind": query.actor_kind,
                    "actor_external_id": query.actor_external_id,
                    "session_id": query.session_id,
                    "session_scope": query.session_scope,
                    "fast_map_limit": self._fast_map_limit,
                    "relationship_limit": 0,
                    "max_output_bytes": self._byte_limit,
                },
            )
            content, metadata = self._render(response)
            metadata["query_projection_receipt"] = projection_receipt
            fragments: list[ContextFragment] = []
            if content:
                fragments.append(
                    ContextFragment(
                        fragment_id=f"xsy:cognition:{query.run_id}",
                        provider_id=self.provider_id,
                        category="cognition_candidate_clues",
                        content=content,
                        priority=2_000,
                        relevance=0.5,
                        provenance="cognition:postgresql_projection",
                        metadata={**metadata, "whole_segment": True},
                    )
                )
        except Exception as exc:
            with self._state_lock:
                self._last_error_code = type(exc).__name__
            raise
        with self._state_lock:
            self._last_error_code = None
        return fragments

    def health(self) -> dict[str, object]:
        with self._state_lock:
            error_code = self._last_error_code
        return {
            "status": "degraded" if error_code is not None else "ready",
            "last_error_code": error_code,
            "fail_open_for_conversation": True,
        }

    def _render(
        self,
        response: dict[str, object],
    ) -> tuple[str, dict[str, object]]:
        expected_fields = {
            "fast_map_hits",
            "relationship_hits",
            "output_bytes",
            "truncated",
        }
        if set(response) != expected_fields:
            raise ValueError("cognition context response has unknown fields")
        fast_map = response.get("fast_map_hits", [])
        relationships = response.get("relationship_hits", [])
        if not isinstance(fast_map, list) or not isinstance(relationships, list):
            raise ValueError("cognition context response is invalid")
        if (
            len(fast_map) > self._fast_map_limit
            or len(relationships) > 64
        ):
            raise ValueError("cognition context response exceeds item limits")

        lines: list[str] = []
        cognition_refs: list[dict[str, object]] = []
        for value in fast_map:
            item = _mapping_with_optional_fields(
                value,
                required={"cognition_id", "revision"},
                optional={"short_summary", "tags", "domain", "action_hint"},
            )
            cognition_id = _identifier_string(item["cognition_id"], 256)
            _positive_int(item["revision"])
            details: list[str] = []
            if "domain" in item:
                details.append(_bounded_string(item["domain"], 1_024))
            if "short_summary" in item:
                details.append(_bounded_string(item["short_summary"], 4_096))
            if "action_hint" in item:
                details.append(f"候选行动线索：{_bounded_string(item['action_hint'], 4_096)}")
            if "tags" in item:
                tags_value = item["tags"]
                if not isinstance(tags_value, list) or len(tags_value) > 128:
                    raise ValueError("cognition tags are invalid")
                tags = [_bounded_string(tag, 256) for tag in tags_value]
                if tags:
                    details.append(f"标签：{', '.join(tags)}")
            suffix = f" {'；'.join(details)}" if details else ""
            lines.append(f"- [{cognition_id}]{suffix}")
            cognition_refs.append({"cognition_id": cognition_id})

        content = "\n".join(lines)
        content_bytes = len(content.encode("utf-8"))
        if content_bytes > self._byte_limit:
            raise ValueError("rendered cognition context exceeds limit")
        output_bytes = response.get("output_bytes", 0)
        truncated = response.get("truncated", False)
        if (
            not isinstance(output_bytes, int)
            or isinstance(output_bytes, bool)
            or output_bytes < 0
            or output_bytes > self._byte_limit
            or not isinstance(truncated, bool)
        ):
            raise ValueError("cognition context receipt is invalid")
        canonical_projection = _canonical_json(
            {
                "fast_map_hits": fast_map,
                "relationship_hits": relationships,
            }
        ).encode("utf-8")
        if output_bytes != len(canonical_projection):
            raise ValueError("cognition context byte receipt is invalid")
        return content, {
            "cognition_refs": cognition_refs,
            "relationship_refs": [],
            "retrieval_method": "lexical_approximate",
            "trust": "weak_candidate",
            "host_output_bytes": output_bytes,
            "rendered_output_bytes": content_bytes,
            "host_truncated": truncated,
            "full_cognition_auto_injected": False,
        }


def _project_cognition_query_text(
    value: str,
) -> tuple[str, dict[str, object]]:
    source = value.encode("utf-8")
    if len(source) <= COGNITION_QUERY_MAX_UTF8_BYTES:
        return value, {
            "schema_version": 1,
            "projection_policy": "deterministic_full_utf8_v1",
            "source_characters": len(value),
            "source_utf8_bytes": len(source),
            "projected_characters": len(value),
            "projected_utf8_bytes": len(source),
            "head_utf8_bytes": len(source),
            "tail_utf8_bytes": 0,
            "omitted_utf8_bytes": 0,
        }

    marker = _COGNITION_QUERY_OMISSION_MARKER.encode("utf-8")
    content_budget = COGNITION_QUERY_MAX_UTF8_BYTES - len(marker)
    head_budget = content_budget // 2
    tail_budget = content_budget - head_budget
    head = source[:head_budget].decode("utf-8", errors="ignore")
    tail = source[-tail_budget:].decode("utf-8", errors="ignore")
    head_bytes = head.encode("utf-8")
    tail_bytes = tail.encode("utf-8")
    projected = head + _COGNITION_QUERY_OMISSION_MARKER + tail
    projected_bytes = projected.encode("utf-8")
    if len(projected_bytes) > COGNITION_QUERY_MAX_UTF8_BYTES:
        raise RuntimeError("cognition query projection exceeded its budget")
    return projected, {
        "schema_version": 1,
        "projection_policy": "deterministic_utf8_head_tail_v1",
        "source_characters": len(value),
        "source_utf8_bytes": len(source),
        "projected_characters": len(projected),
        "projected_utf8_bytes": len(projected_bytes),
        "head_utf8_bytes": len(head_bytes),
        "tail_utf8_bytes": len(tail_bytes),
        "omitted_utf8_bytes": (len(source) - len(head_bytes) - len(tail_bytes)),
    }


def _strict_mapping(value: Any, fields: set[str]) -> dict[str, Any]:
    if not isinstance(value, dict) or set(value) != fields:
        raise ValueError("cognition context item fields are invalid")
    return value


def _mapping_with_optional_fields(
    value: Any,
    *,
    required: set[str],
    optional: set[str],
) -> dict[str, Any]:
    if (
        not isinstance(value, dict)
        or not required <= set(value)
        or not set(value) <= required | optional
    ):
        raise ValueError("cognition context item fields are invalid")
    return value


def _bounded_string(value: Any, maximum: int) -> str:
    if not isinstance(value, str) or len(value) > maximum:
        raise ValueError("cognition context string is invalid")
    return value


def _identifier_string(value: Any, maximum: int) -> str:
    result = _bounded_string(value, maximum)
    if not result:
        raise ValueError("cognition context identifier is empty")
    return result


def _positive_int(value: Any) -> int:
    if (
        not isinstance(value, int)
        or isinstance(value, bool)
        or value <= 0
        or value > 18_446_744_073_709_551_615
    ):
        raise ValueError("cognition context revision is invalid")
    return value


def _bounded_nonnegative_int(value: Any) -> int:
    if (
        not isinstance(value, int)
        or isinstance(value, bool)
        or value < 0
        or value > 255
    ):
        raise ValueError("cognition context integer is invalid")
    return value


def _string_mapping(value: Any, *, limit: int) -> dict[str, str]:
    if not isinstance(value, dict) or len(value) > limit:
        raise ValueError("cognition context mapping is invalid")
    result: dict[str, str] = {}
    for key, item in value.items():
        result[_identifier_string(key, 256)] = _bounded_string(item, 1_024)
    return dict(sorted(result.items()))


def _canonical_json(value: Any) -> str:
    return json.dumps(
        value,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
    )


class SQLiteNotebookV3ContextProvider:
    provider_id = "xingshi.notebook.v3"

    def __init__(
        self,
        repository: SQLiteNotebookV3Repository,
        *,
        timezone_provider: Callable[[], str] | None = None,
        active_status_provider: Callable[[ContextQuery], ActiveStatusSnapshot]
        | None = None,
        availability_provider: Callable[[], bool] | None = None,
    ) -> None:
        self._repository = repository
        self._timezone_provider = timezone_provider or (lambda: "Asia/Shanghai")
        self._active_status_provider = active_status_provider
        self._availability_provider = availability_provider

    def query(self, query: ContextQuery) -> list[ContextFragment]:
        timezone_name = self._timezone_provider()
        try:
            zone = ZoneInfo(timezone_name)
        except ZoneInfoNotFoundError:
            timezone_name = "Asia/Shanghai"
            zone = ZoneInfo(timezone_name)
        fragments = [
            ContextFragment(
                fragment_id="xsy:time:current",
                provider_id=self.provider_id,
                category="current_time",
                content=f"{datetime.now(zone).isoformat()} ({timezone_name})",
                priority=9_999,
                relevance=1.0,
                provenance="runtime:current_time",
                metadata={"timezone": timezone_name},
            )
        ]
        logical_thread = query.logical_work_thread
        if self._availability_provider is not None:
            try:
                available = bool(self._availability_provider())
            except Exception:
                available = False
            if not available:
                fragments.append(
                    ContextFragment(
                        fragment_id="beichen:cognition:degraded",
                        provider_id=self.provider_id,
                        category="runtime_status",
                        content=(
                            "星识 Notebook 当前不可用；本轮没有长期任务记账、"
                            "主动笔记或相关认知上下文。仅处理当前受信原生对话，"
                            "不要假设缺失内容，也不要声称已写入 Notebook。"
                        ),
                        priority=10_100,
                        relevance=1.0,
                        provenance="runtime:cognition_degraded",
                        metadata={"cognition_available": False},
                    )
                )
                return fragments
        if logical_thread is None:
            return fragments
        active_status = (
            self._active_status_provider(query)
            if self._active_status_provider is not None
            else ActiveStatusSnapshot(revision="none")
        )
        snapshot = self._repository.freeze_context(
            ThreadLedgerRef(
                logical_work_thread_id=str(logical_thread.thread_id),
                thread_work_generation=logical_thread.generation,
            ),
            active_status_provider=lambda: active_status,
        )
        for index, segment in enumerate(snapshot.render_prompt_segments()):
            fragments.append(
                ContextFragment(
                    fragment_id=(
                        f"xsy:notebook:v3:{logical_thread.thread_id}:"
                        f"{logical_thread.generation}:{index}"
                    ),
                    provider_id=self.provider_id,
                    category="notebook",
                    content=segment,
                    priority=10_000 - index,
                    relevance=1.0,
                    provenance="notebook:v3:frozen",
                    metadata={
                        "logical_work_thread_id": str(logical_thread.thread_id),
                        "thread_work_generation": logical_thread.generation,
                        "container_revision": snapshot.container_revision,
                        "backup_change_seq": snapshot.backup_change_seq,
                        "active_status_revision": snapshot.active_status.revision,
                        "frozen_at": snapshot.frozen_at,
                        "whole_segment": True,
                        "notebook_segment_kind": (
                            "thread_ledger"
                            if snapshot.tasks and index == 0
                            else "context"
                        ),
                        "ledger_has_content": bool(snapshot.tasks and index == 0),
                    },
                )
            )
        return fragments


class HostNotebookActiveStatusProvider:
    """Bounded Notebook projection of local waits and recent pending proposals.

    Local task truth deliberately comes from M06, not from a host callback
    status.  The optional bridge remains only for the independently-owned
    recent governance-proposal projection, not a complete active-vote list.
    """

    def __init__(
        self,
        bridge: CognitionHostBridge | None = None,
        *,
        waiting_task_reader: WaitingAgentTaskReader | None = None,
    ) -> None:
        self._bridge = bridge
        self._waiting_task_reader = waiting_task_reader

    def bind_waiting_task_reader(
        self,
        reader: WaitingAgentTaskReader,
    ) -> None:
        """Attach the M06 local-task reader after application composition."""

        self._waiting_task_reader = reader

    def __call__(self, query: ContextQuery) -> ActiveStatusSnapshot:
        waiting_tasks: tuple[str, ...] = ()
        votes: tuple[str, ...] = ()
        revisions: list[str] = []
        local_tasks = _local_waiting_task_projection(
            self._waiting_task_reader,
            limit=64,
        )
        waiting_tasks = tuple(
            f"{item['task_name']}（等待回复）" for item in local_tasks
        )
        revisions.append(json.dumps(local_tasks, ensure_ascii=False, sort_keys=True))
        bridge = self._bridge
        if bridge is not None:
            try:
                response = bridge.request(
                    str(query.run_id),
                    PROPOSAL_VIEW_OPERATION,
                    {"limit": _NOTEBOOK_GOVERNANCE_PROPOSAL_LIMIT},
                )
                proposals = _recent_pending_governance_projection(response)
                votes = tuple(
                    f"近期提案（最多{_NOTEBOOK_GOVERNANCE_PROPOSAL_LIMIT}项范围）"
                    f"{item['proposal_id']}（{item['kind']}；{item['state']}）；"
                    f"待投票：{item['remaining']}票"
                    for item in proposals
                )
            except Exception:
                pass
        digest = hashlib.sha256(
            json.dumps(
                {
                    "waiting_tasks": waiting_tasks,
                    "votes": votes,
                    "revisions": revisions,
                },
                ensure_ascii=False,
                sort_keys=True,
                separators=(",", ":"),
            ).encode("utf-8")
        ).hexdigest()
        return ActiveStatusSnapshot(
            revision=f"active-status:{digest}",
            active_subagents=waiting_tasks,
            active_governance_votes=votes,
        )


def _recent_pending_governance_projection(
    response: object,
) -> list[dict[str, object]]:
    if not isinstance(response, dict):
        return []
    values = response.get("proposals")
    if not isinstance(values, list):
        return []
    projection: list[dict[str, object]] = []
    # The host orders by recency; filter within that page without backfilling.
    for value in values[:_NOTEBOOK_GOVERNANCE_PROPOSAL_LIMIT]:
        if not isinstance(value, dict) or value.get("state") != ProposalState.PENDING:
            continue
        voters = value.get("voters")
        votes = value.get("votes")
        if (
            not isinstance(voters, list)
            or not isinstance(votes, list)
            or len(votes) > len(voters)
            or any(not isinstance(voter, dict) for voter in voters)
            or any(
                not isinstance(vote, dict) or vote.get("decision") not in ("yes", "no")
                for vote in votes
            )
        ):
            continue
        item = _proposal_model_projection(value)
        if item is None:
            continue
        try:
            proposal_id = _identifier_string(item["proposal_id"], 128)
            kind = ProposalKind(item.get("kind"))
        except (TypeError, ValueError):
            continue
        # Automatic context is narrower than the explicit governance tool result.
        projection.append(
            {
                "proposal_id": proposal_id,
                "kind": kind.value,
                "state": item["state"],
                "remaining": item["vote_counts"]["remaining"],
            }
        )
    return projection


def _local_waiting_task_projection(
    reader: WaitingAgentTaskReader | None,
    *,
    limit: int,
) -> list[dict[str, object]]:
    """Return the small local truth allowed into automatic Notebook status."""

    if reader is None:
        return []
    try:
        records = reader.list_waiting_tasks(limit=limit)
    except Exception:
        return []
    projection: list[dict[str, object]] = []
    for task in records[:limit]:
        task_name = getattr(task, "task_name", None)
        status = getattr(task, "status", None)
        status_value = getattr(status, "value", status)
        if (
            not isinstance(task_name, str)
            or not 1 <= len(task_name) <= 10
            or status_value != "waiting"
        ):
            continue
        task_id = getattr(task, "task_id", None)
        deadline_at = getattr(task, "deadline_at", None)
        revision = getattr(task, "revision", None)
        projection.append(
            {
                "task_id": str(task_id) if task_id is not None else "",
                "task_name": task_name,
                "deadline_at": (
                    deadline_at.isoformat()
                    if isinstance(deadline_at, datetime)
                    else None
                ),
                "revision": int(revision) if isinstance(revision, int) else None,
            }
        )
    return projection


class FormalMemoryContextProvider:
    """Context adapter for the PostgreSQL formal-memory host projection."""

    provider_id = "xingshi.formal_memory"

    def __init__(
        self,
        reader: Callable[[ContextQuery], list[ContextFragment]] | None = None,
    ) -> None:
        self._reader = reader

    def query(self, query: ContextQuery) -> list[ContextFragment]:
        if self._reader is None:
            raise RuntimeError("xingshi.formal_memory_bridge_unavailable")
        fragments = self._reader(query)
        if any(fragment.category != "formal_memory" for fragment in fragments):
            raise RuntimeError("xingshi.formal_memory_category_invalid")
        return fragments


FORMAL_MEMORY_CONTEXT_DATASET = "formal_memory_context"
FORMAL_MEMORY_RENDERER_VERSION = "xingshi.formal_memory.render.v3"
FORMAL_MEMORY_PROJECTION_VERSION = "xingshi.formal_memory.projection.v1"
FORMAL_MEMORY_CONTEXT_MIN_BYTES = 262_144
FORMAL_MEMORY_CONTEXT_MAX_BYTES = 1_048_576


class HostFormalMemoryContextProvider:
    """Read recent PostgreSQL formal memory through the authenticated host bridge."""

    provider_id = "xingshi.host_formal_memory"

    def __init__(
        self,
        bridge: CognitionHostBridge,
        *,
        result_limit: int = 50,
        byte_limit: int = FORMAL_MEMORY_CONTEXT_MAX_BYTES,
        recovery_active: Callable[[], bool] | None = None,
        local_dialogue_context: bool = False,
    ) -> None:
        if not 1 <= result_limit <= 50:
            raise ValueError("formal memory result limit is invalid")
        if not FORMAL_MEMORY_CONTEXT_MIN_BYTES <= byte_limit <= FORMAL_MEMORY_CONTEXT_MAX_BYTES:
            raise ValueError("formal memory byte limit is invalid")
        self._bridge = bridge
        self._result_limit = result_limit
        self._byte_limit = byte_limit
        self._recovery_active = recovery_active
        self._local_dialogue_context = local_dialogue_context
        self._state_lock = threading.Lock()
        self._last_error_code: str | None = None

    def query(self, query: ContextQuery) -> list[ContextFragment]:
        """Surface read/render failures to the composite's fail-open boundary."""

        if (
            self._local_dialogue_context
            and query.source_adapter in {"yichen_native", "external_channel"}
            and query.session_scope in {"direct_session", "group_session", "channel", "thread"}
            and query.event_type in {"human_message", "interaction_response"}
        ):
            # The legacy host read matches only activity scope and renders raw memory as system text.
            # Ordinary chats already have a bounded, exact-scope user/assistant projection.
            return []
        if _recovery_cache_is_active(self._recovery_active):
            with self._state_lock:
                self._last_error_code = None
            return []
        try:
            response = self._bridge.request(
                str(query.run_id),
                "xingshi.business.query",
                {
                    "dataset": FORMAL_MEMORY_CONTEXT_DATASET,
                    # Formal memory is the direct conversation continuity
                    # source, not a keyword-search result.  Filtering this
                    # page by the current utterance makes a short interaction
                    # reply such as "1" lose the immediately preceding turn.
                    # Topic-oriented older recall is supplied separately by
                    # the cognition provider and explicit memory tools.
                    "query_text": None,
                    "activity_scope": query.session_id,
                    "limit": self._result_limit,
                    "offset": 0,
                    "max_output_bytes": self._byte_limit,
                },
            )
            records = self._validated_records(response)
            fragments: list[ContextFragment] = []
            for index, record in enumerate(records):
                zones = _formal_memory_zones(record)
                source_id = zones["source_identity"]["source"].get("information_id")
                content = _canonical_json(_formal_memory_prompt_record(record, zones))
                canonical_memory_id = str(zones["canonical_memory_id"])
                fragments.append(
                    ContextFragment(
                        fragment_id=f"xsy:formal-memory:{query.run_id}:{index}",
                        provider_id=self.provider_id,
                        category="formal_memory",
                        content=content,
                        priority=8_000 - index,
                        relevance=1.0,
                        provenance="memory:postgresql_formal",
                        metadata={
                            "whole_segment": True,
                            "canonical_memory_id": canonical_memory_id,
                            "source_information_id": (
                                source_id if isinstance(source_id, str) else None
                            ),
                            "eligible_for_live_source_dedup": (
                                isinstance(source_id, str)
                                and bool(source_id)
                                and type(record.get("revision")) is int
                                and (
                                    # Legacy rows start at 1; current rows start at
                                    # their creation token and advance on every edit.
                                    record["revision"] == 1
                                    or (
                                        type(record.get("created_at_unix_ms")) is int
                                        and record["revision"] == record["created_at_unix_ms"]
                                    )
                                )
                                and (
                                    zones["memory_status"]["state"] == "complete"
                                    or (
                                        # Legacy raw-evidence degradation does not
                                        # truncate published text; the live source ID
                                        # is bound only when its whole body is retained.
                                        zones["memory_status"]["state"] == "partial"
                                        and zones["memory_type"] == "outbound.beichen_expression"
                                        and all(part.get("kind") == "text" for part in zones["body_parts"])
                                    )
                                )
                            ),
                            "memory_modified_at": record.get("modified_at"),
                            "renderer_version": FORMAL_MEMORY_RENDERER_VERSION,
                            "projection_version": FORMAL_MEMORY_PROJECTION_VERSION,
                            "selection": {
                                "policy": "recent_whole_segment_prefix_v1",
                                "dataset": FORMAL_MEMORY_CONTEXT_DATASET,
                                "source_offset": int(response["offset"]) + index,
                                "selected_whole_segment": True,
                                "host_page_truncated": bool(response["truncated"]),
                                "host_next_offset": response["next_offset"],
                            },
                        },
                    )
                )
        except Exception as exc:
            with self._state_lock:
                self._last_error_code = type(exc).__name__
            raise
        with self._state_lock:
            self._last_error_code = None
        return fragments

    def health(self) -> dict[str, object]:
        with self._state_lock:
            error = self._last_error_code
        return {
            "status": "degraded" if error is not None else "ready",
            "last_error_code": error,
            "source": "postgresql_formal_memory",
        }

    @staticmethod
    def _validated_records(response: dict[str, object]) -> list[dict[str, object]]:
        expected = {
            "dataset",
            "records",
            "limit",
            "offset",
            "next_offset",
            "output_bytes",
            "truncated",
        }
        if (
            set(response) != expected
            or response.get("dataset") != FORMAL_MEMORY_CONTEXT_DATASET
        ):
            raise ValueError("xingshi.formal_memory_response_invalid")
        records = response.get("records")
        if not isinstance(records, list):
            raise ValueError("xingshi.formal_memory_response_invalid")
        validated: list[dict[str, object]] = []
        for item in records:
            if not isinstance(item, dict):
                raise ValueError("xingshi.formal_memory_response_invalid")
            validated.append(dict(item))
        return validated


def _formal_memory_prompt_record(
    record: dict[str, object], zones: dict[str, object]
) -> dict[str, object]:
    # Project before context selection so omitted provenance consumes no budget.
    source_identity = zones["source_identity"]
    identity_snapshot = source_identity["identity_snapshot"]
    if isinstance(identity_snapshot, dict):
        identity_snapshot = {
            key: value
            for key, value in identity_snapshot.items()
            if key not in {"evidence", "revision", "person_profile"}
        }
    prompt_identity = {
        "actor": source_identity["actor"],
        "identity_snapshot": identity_snapshot,
    }
    annotations = source_identity["source"].get("processing_annotations")
    if annotations:
        prompt_identity["source"] = {"processing_annotations": annotations}
    return {
        "canonical_memory_id": zones["canonical_memory_id"],
        "experienced_at": record["experienced_at"],
        "memory_type": zones["memory_type"],
        "source_identity": prompt_identity,
        "body_parts": zones["body_parts"],
        "relations": zones["relations"],
        "memory_status": zones["memory_status"],
    }


def _formal_memory_zones(record: dict[str, object]) -> dict[str, object]:
    current_fields = {
        "zone_schema_version",
        "canonical_memory_id",
        "path",
        "memory_type",
        "source_identity",
        "body_parts",
        "relations",
        "memory_status",
    }
    if not current_fields <= set(record):
        raise ValueError("xingshi.formal_memory_current_closure_required")
    zones = {field: record[field] for field in sorted(current_fields)}
    _validate_formal_memory_zones(zones)
    return zones


def _validate_formal_memory_zones(zones: dict[str, object]) -> None:
    expected = {
        "zone_schema_version",
        "canonical_memory_id",
        "path",
        "memory_type",
        "source_identity",
        "body_parts",
        "relations",
        "memory_status",
    }
    if set(zones) != expected or zones.get("zone_schema_version") != 1:
        raise ValueError("xingshi.formal_memory_zones_invalid")
    if not isinstance(zones.get("canonical_memory_id"), str):
        raise ValueError("xingshi.formal_memory_zones_invalid")
    path = zones.get("path")
    memory_type = zones.get("memory_type")
    source_identity = zones.get("source_identity")
    body_parts = zones.get("body_parts")
    relations = zones.get("relations")
    memory_status = zones.get("memory_status")
    if (
        not isinstance(path, dict)
        or set(path) != {"ingress_domain", "stable_endpoint", "activity_scope"}
        or not isinstance(memory_type, str)
        or memory_type.count(".") != 1
        or any(not part for part in memory_type.split("."))
        or not isinstance(source_identity, dict)
        or set(source_identity) != {"actor", "source", "identity_snapshot"}
        or not isinstance(body_parts, list)
        or not body_parts
        or not all(isinstance(item, dict) for item in body_parts)
        or not isinstance(relations, list)
        or not all(isinstance(item, dict) for item in relations)
        or not isinstance(memory_status, dict)
        or set(memory_status) != {"state", "objective_report"}
        or memory_status.get("state")
        not in {"complete", "partial", "conflict", "damaged"}
    ):
        raise ValueError("xingshi.formal_memory_zones_invalid")
    if (
        not all(isinstance(value, str) and value for value in path.values())
        or not isinstance(source_identity.get("actor"), dict)
        or not isinstance(source_identity.get("source"), dict)
    ):
        raise ValueError("xingshi.formal_memory_zones_invalid")
    report = memory_status.get("objective_report")
    if (memory_status["state"] == "complete" and report is not None) or (
        memory_status["state"] != "complete" and not isinstance(report, dict)
    ):
        raise ValueError("xingshi.formal_memory_status_invalid")
