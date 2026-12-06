from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import tempfile
import threading
import zipfile
from collections.abc import Mapping
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, NoReturn
from uuid import uuid4

from pydantic import ValidationError

from ..contracts import utc_now
from ..errors import (
    HUB_XINGSHI_DESIGN_WORKSPACE_DENIED,
    HUB_XINGSHI_DESIGN_WORKSPACE_INVALID,
    HUB_XINGSHI_DESIGN_WORKSPACE_NOT_RUNNING,
    HUB_XINGSHI_DESIGN_WORKSPACE_UNKNOWN,
    HubRuntimeError,
)
from .design_models import (
    XingshiDesignWorkspaceState,
    XsyDataNature,
    XsyDocumentDeclaration,
    XsyDocumentFormat,
    XsyStorageBackend,
    XsyTableDeclaration,
    XsyTableRecord,
    YanxianAnnotationBox,
    YanxianEdge,
    YanxianGraphDraft,
    YanxianGraphStatus,
    YanxianNode,
    YanxianNodeType,
    YanxianPortDataType,
    YanxianPosition,
    YanxianPublishedGraph,
    YanxianValidationResult,
    YanxianViewGroup,
    xsy_canonical_hash,
)

WORKSPACE_LAYOUT_VERSION = 5
CURRENT_MEMORY_TABLE_NAME = "current_memory_entries"
XINGSHI_FORMAL_DEFAULT_DESIGN_ID = "builtin_xingshi_formal_current_v1"
CURRENT_FORMAL_GRAPH_CONTRACT_VERSION = 4
CURRENT_FORMAL_DATABASE_MIGRATION_VERSION = 6
CURRENT_FORMAL_BACKUP_SCHEMA_VERSION = 2
_CURRENT_FORMAL_BUILTIN_TIME = datetime(2026, 9, 2, tzinfo=timezone.utc)
CURRENT_FORMAL_WRITE_NODE_IDS = (
    "daily_event_write",
    "daily_cognition_write",
    "daily_relationship_write",
    "weekly_journal_write",
    "monthly_journal_write",
    "yearly_journal_write",
)
_GOVERNANCE_PROPOSAL_ID_PATTERN = re.compile(
    r"^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$"
)
_SHA256_PATTERN = re.compile(r"^[0-9a-f]{64}$")
ACTIVE_NODE_TYPES = (
    YanxianNodeType.FIELD_SELECT,
    YanxianNodeType.FREE,
    YanxianNodeType.FIELD_CLASSIFY,
    YanxianNodeType.FIELD_SUMMARY,
    YanxianNodeType.FIELD_TRANSFORM,
    YanxianNodeType.FIELD_FILTER,
    YanxianNodeType.STORAGE,
    YanxianNodeType.TIME_TRIGGER,
    YanxianNodeType.TABLE_IO,
    YanxianNodeType.FILE_READ,
    YanxianNodeType.FIELD_COMPARE,
    YanxianNodeType.FIELD_SCORE,
    YanxianNodeType.FIELD_JUDGE,
    YanxianNodeType.TABLE_WRITE,
    YanxianNodeType.TABLE_READ,
    YanxianNodeType.LLM_ANALYSIS,
    YanxianNodeType.MEMORY_QUERY,
    YanxianNodeType.TOOL_CALL,
)


NODE_CATALOG = {
    YanxianNodeType.FIELD_SELECT: {
        "name": "筛选节点",
        "description": "只传递选中的字段，未选中的字段不会继续向后传递。",
    },
    YanxianNodeType.FREE: {
        "name": "自由节点",
        "description": "通过自然语言描述，由 LLM 帮助构建当前节点的处理方式。",
    },
    YanxianNodeType.FIELD_CLASSIFY: {
        "name": "分类节点",
        "description": "设置一个或多个字段与描述，由 LLM 按要求填写分类结果。",
    },
    YanxianNodeType.FIELD_SUMMARY: {
        "name": "总结节点",
        "description": "选择一个或多个字段，按要求总结并写入指定字段。",
    },
    YanxianNodeType.FIELD_TRANSFORM: {
        "name": "变换节点",
        "description": "不改变内容，只按一对一映射替换字段名称。",
    },
    YanxianNodeType.FIELD_FILTER: {
        "name": "过滤节点",
        "description": "选中的字段不传递，其他字段继续向后传递。",
    },
    YanxianNodeType.STORAGE: {
        "name": "存储节点",
        "description": "作为终端节点，把传入字段按命名和时间保存到本地。",
    },
    YanxianNodeType.TIME_TRIGGER: {
        "name": "时间节点",
        "description": "定义节点链自动触发时间、间隔、单次触发和执行顺序。",
    },
    YanxianNodeType.TABLE_IO: {
        "name": "表读取和写入节点",
        "description": "读取或写入表；读写权限由表声明控制。",
    },
    YanxianNodeType.FILE_READ: {
        "name": "读取节点",
        "description": "读取用户指定文件内容，并写入指定字段供后续节点使用。",
    },
    YanxianNodeType.FIELD_COMPARE: {
        "name": "比较节点",
        "description": "选择两个字段组，由 LLM 按要求比较。",
    },
    YanxianNodeType.FIELD_SCORE: {
        "name": "评价节点",
        "description": "选择一个或多个字段，由 LLM 按要求打分。",
    },
    YanxianNodeType.FIELD_JUDGE: {
        "name": "判断节点",
        "description": "选择字段后按要求判断分流或丢弃。",
    },
    YanxianNodeType.TABLE_WRITE: {
        "name": "表写入节点",
        "description": "通过北辰中枢标准流程调用LLM，向指定表写入记录。",
    },
    YanxianNodeType.TABLE_READ: {
        "name": "表读取节点",
        "description": "通过北辰中枢标准流程调用LLM，从指定表读取记录。",
    },
    YanxianNodeType.LLM_ANALYSIS: {
        "name": "LLM分析节点",
        "description": "通过北辰中枢标准流程调用LLM进行分析，不直接写入表。",
    },
    YanxianNodeType.MEMORY_QUERY: {
        "name": "记忆查询节点",
        "description": "通过北辰中枢标准流程查询正式记忆，并保持完整片段边界。",
    },
    YanxianNodeType.TOOL_CALL: {
        "name": "工具调用节点",
        "description": "通过北辰中枢标准流程调用外部工具。",
    },
}


class XingshiDesignWorkspace:
    component_name = "xingshi_design_workspace"

    def __init__(self, path: str | Path) -> None:
        self.path = Path(path)
        self._runtime_bindings: dict[str, dict[str, Any]] = {}
        self._lock = threading.RLock()
        self._started = False
        self._state = XingshiDesignWorkspaceState()
        self._last_error: str | None = None

    def start(self) -> None:
        with self._lock:
            if self._started:
                return
            self.path.parent.mkdir(parents=True, exist_ok=True)
            self._state = self._load()
            changed = self._ensure_current_formal_design_locked()
            self._started = True
            if changed or not self.path.exists():
                self._write_locked()

    def stop(self) -> None:
        with self._lock:
            self._started = False

    def inspect_upgrade(self) -> dict[str, Any]:
        """Assess startup reconciliation without starting owners or writing data."""
        with self._lock:
            previous = self._state
            previous_error = self._last_error
            try:
                self._state = self._load()
                loaded = self._state
                history = self._formal_graph_history_locked()
                current = history[-1]
                # History has already verified the complete native model and
                # permits replacement only for an untouched, ungoverned root.
                default_refresh = (
                    len(loaded.published_graphs) == 1
                    and not loaded.published_graphs[0].has_governance_provenance
                    and loaded.published_graphs[0] != history[0]
                )
                rejected_graphs = sum(
                    graph not in history
                    and not default_refresh
                    for graph in loaded.published_graphs
                )
                canonical = current.draft_snapshot.model_copy(
                    update={"status": YanxianGraphStatus.DRAFT}
                )
                rejected_drafts = sum(
                    index > 0
                    or (draft != canonical and not default_refresh)
                    for index, draft in enumerate(loaded.drafts)
                )
                known_tables = {
                    table.table_name for table in _current_formal_tables()
                }
                custom_tables = sum(
                    table.table_name not in known_tables for table in loaded.tables
                )
                known_documents = {
                    document.doc_id for document in [_current_formal_manual()]
                }
                custom_documents = sum(
                    document.doc_id not in known_documents
                    for document in loaded.documents
                )
                reasons = []
                for count, reason in (
                    (rejected_graphs, "xingshi.upgrade.unsupported_published_chain"),
                    (rejected_drafts, "xingshi.upgrade.unpreserved_draft"),
                    (custom_tables, "xingshi.upgrade.unpreserved_table_declaration"),
                    (custom_documents, "xingshi.upgrade.unpreserved_document"),
                    (len(loaded.records), "xingshi.upgrade.unpreserved_design_records"),
                ):
                    if count:
                        reasons.append(reason)
                return {
                    "supported": not reasons,
                    "block_reasons": reasons,
                    "layout_version": loaded.workspace_layout_version,
                    "published_graphs": len(loaded.published_graphs),
                    "preserved_published_graphs": len(history),
                    "unpreserved_drafts": rejected_drafts,
                    "unpreserved_table_declarations": custom_tables,
                    "unpreserved_documents": custom_documents,
                    "unpreserved_design_records": len(loaded.records),
                    "default_projection_refresh": default_refresh,
                    "default_projection_refresh_reason": (
                        "formal_v4_autonomous_task_and_native_projection"
                        if default_refresh else None
                    ),
                    "previous_builtin_graph_hash": (
                        loaded.published_graphs[0].graph_hash
                        if default_refresh else None
                    ),
                    "selected_graph_hash": current.graph_hash,
                    "selected_graph_version": current.version,
                }
            finally:
                self._state = previous
                self._last_error = previous_error

    def health(self) -> Mapping[str, Any]:
        with self._lock:
            return {
                "status": (
                    "healthy"
                    if self._started and self._last_error is None
                    else "degraded"
                    if self._started
                    else "stopped"
                ),
                "path": str(self.path),
                "revision": self._state.revision,
                "tables": len(self._state.tables),
                "documents": len(self._state.documents),
                "records": len(self._state.records),
                "drafts": len(self._state.drafts),
                "published_graphs": len(self._state.published_graphs),
                "last_error": self._last_error,
            }

    def migration_snapshot(self) -> dict[str, Any]:
        """Read the whole owned design state, not the canvas projection."""
        with self._lock:
            self._require_started()
            state = self._state.model_dump(mode="json")
            return {
                "schema_version": 1,
                "owner": self.component_name,
                "revision": self._state.revision,
                "sha256": xsy_canonical_hash(state),
                "captured_at": utc_now().isoformat(),
                "state": state,
            }

    def snapshot(self, draft_id: str | None = None) -> dict[str, Any]:
        self._require_started()
        with self._lock:
            del draft_id
            selected = self._selected_draft_locked()
            state = self._state.model_dump(mode="json")
            state["drafts"] = (
                [selected.model_dump(mode="json")] if selected is not None else []
            )
            # The canvas is a current-state projection.  Recovery lineage stays
            # behind the owner boundary and is not exposed as another graph.
            current_published = self._formal_graph_history_locked()[-1]
            if current_published is not None:
                state["published_graphs"] = [
                    current_published.model_dump(mode="json")
                ]
            else:
                state["published_graphs"] = [
                    item.model_dump(mode="json")
                    for item in self._state.published_graphs
                    if selected is not None and item.source_draft_id == selected.draft_id
                ]
            return {
                "state": state,
                "manual": self.manual(),
                "node_types": [item.value for item in ACTIVE_NODE_TYPES],
                "node_catalog": [
                    {
                        "node_type": item.value,
                        **NODE_CATALOG[item],
                    }
                    for item in ACTIVE_NODE_TYPES
                ],
                "data_natures": [item.value for item in XsyDataNature],
                "memory_interface": self._memory_interface_locked(),
                "table_summaries": self._table_summaries_locked(),
                "source_table_summaries": self._source_table_summaries_locked(),
                "document_summaries": self._document_summaries_locked(),
                "draft_summaries": [selected.summary()] if selected is not None else [],
                "selected_draft": (
                    selected.model_dump(mode="json") if selected else None
                ),
                "runtime_status": self._runtime_status_locked(selected),
            }

    def register_runtime_binding(
        self,
        *,
        design_id: str,
        binding_id: str,
        node_ids: list[str],
        runtime_ready: bool,
    ) -> None:
        with self._lock:
            self._runtime_bindings[binding_id] = {
                "binding_id": binding_id,
                "design_id": design_id,
                "node_ids": sorted(set(node_ids)),
                "runtime_ready": runtime_ready,
            }

    def published_graph_for_design(
        self,
        design_id: str,
    ) -> YanxianPublishedGraph | None:
        self._require_started()
        with self._lock:
            if design_id != XINGSHI_FORMAL_DEFAULT_DESIGN_ID:
                return None
            return self._formal_graph_history_locked()[-1]

    def validate_and_publish_governed_candidate(
        self,
        candidate_payload: Mapping[str, Any],
        *,
        expected_base_graph_hash: str,
        proposal_id: str,
        candidate_sha256: str,
        governance_revision: int,
    ) -> YanxianPublishedGraph:
        """Atomically install one frozen, governance-approved formal graph body.

        The candidate is a ``YanxianGraphDraft`` JSON body. Identity, status,
        revisions and published metadata remain workspace-owned, so a replay of
        the same immutable proposal returns the original published graph.
        """

        self._require_started()
        if _SHA256_PATTERN.fullmatch(expected_base_graph_hash) is None:
            raise ValueError("xingshi.formal.canvas_base_revision_invalid")
        if _GOVERNANCE_PROPOSAL_ID_PATTERN.fullmatch(proposal_id) is None:
            raise ValueError("xingshi.formal.canvas_proposal_id_invalid")
        if _SHA256_PATTERN.fullmatch(candidate_sha256) is None:
            raise ValueError("xingshi.formal.canvas_candidate_sha256_invalid")
        if not isinstance(governance_revision, int) or isinstance(
            governance_revision, bool
        ) or governance_revision < 1:
            raise ValueError("xingshi.formal.canvas_governance_revision_invalid")

        with self._lock:
            history = self._formal_graph_history_locked()
            existing = next(
                (
                    graph
                    for graph in history
                    if graph.governance_proposal_id == proposal_id
                ),
                None,
            )
            if existing is not None:
                if (
                    existing.governance_candidate_sha256 != candidate_sha256
                    or existing.governance_base_graph_hash
                    != expected_base_graph_hash
                    or existing.governance_revision != governance_revision
                ):
                    raise ValueError("xingshi.formal.canvas_proposal_binding_conflict")
                return existing

            current = history[-1]
            if current.graph_hash != expected_base_graph_hash:
                raise ValueError("xingshi.formal.canvas_base_revision_mismatch")
            try:
                candidate = YanxianGraphDraft.model_validate(candidate_payload)
            except ValidationError as error:
                raise ValueError("xingshi.formal.canvas_candidate_invalid") from error

            now = utc_now()
            draft = candidate.model_copy(
                update={
                    "draft_id": current.source_draft_id,
                    "status": YanxianGraphStatus.DRAFT,
                    "revision": current.draft_snapshot.revision + 1,
                    "created_at": current.draft_snapshot.created_at,
                    "updated_at": now,
                }
            )
            validation = self._validate_draft_locked(draft)
            if not validation.valid:
                raise ValueError("xingshi.formal.canvas_candidate_invalid")
            snapshot = draft.model_copy(
                update={
                    "status": YanxianGraphStatus.PUBLISHED,
                    "updated_at": now,
                }
            )
            published = YanxianPublishedGraph(
                graph_id=_stable_xsy_id(
                    "xpub",
                    f"governed:{proposal_id}:{candidate_sha256}",
                ),
                source_draft_id=draft.draft_id,
                title=draft.title,
                version=current.version + 1,
                enabled=current.enabled,
                trigger_conditions=list(current.trigger_conditions),
                graph_hash=xsy_canonical_hash(snapshot.model_dump(mode="json")),
                draft_snapshot=snapshot,
                published_at=now,
                governance_proposal_id=proposal_id,
                governance_candidate_sha256=candidate_sha256,
                governance_base_graph_hash=current.graph_hash,
                governance_revision=governance_revision,
            )
            if not self._formal_graph_is_exact_locked(published):
                raise ValueError("xingshi.formal.canvas_binding_invalid")

            self._replace_state_locked(
                drafts=[draft],
                published_graphs=[published, *self._state.published_graphs],
            )
            return published

    def _runtime_status_locked(
        self,
        selected: YanxianGraphDraft | None,
    ) -> dict[str, Any]:
        if selected is None:
            return {
                "published": False,
                "runtime_ready": False,
                "binding_status": "unbound",
                "designs": [],
            }
        if _draft_has_builtin_design(selected, XINGSHI_FORMAL_DEFAULT_DESIGN_ID):
            published = self._formal_graph_history_locked()[-1]
        else:
            published = max(
                (
                    graph
                    for graph in self._state.published_graphs
                    if graph.source_draft_id == selected.draft_id
                ),
                key=lambda item: item.version,
                default=None,
            )
        nodes_by_design: dict[str, set[str]] = {}
        for node in selected.nodes:
            design_id = node.metadata.get("builtin_design")
            if isinstance(design_id, str) and design_id:
                nodes_by_design.setdefault(design_id, set()).add(node.node_id)
        design_statuses: list[dict[str, Any]] = []
        for design_id, node_ids in sorted(nodes_by_design.items()):
            bindings = [
                dict(binding)
                for binding in self._runtime_bindings.values()
                if binding["design_id"] == design_id
            ]
            bound_nodes = {
                node_id
                for binding in bindings
                if binding["runtime_ready"]
                for node_id in binding["node_ids"]
            }
            ready = bool(node_ids) and node_ids.issubset(bound_nodes)
            binding_status = (
                "ready" if ready else "partially_bound" if bound_nodes else "unbound"
            )
            design_statuses.append(
                {
                    "design_id": design_id,
                    "runtime_ready": ready,
                    "binding_status": binding_status,
                    "bound_node_ids": sorted(bound_nodes & node_ids),
                    "unbound_node_ids": sorted(node_ids - bound_nodes),
                    "bindings": bindings,
                }
            )
        runtime_ready = bool(design_statuses) and all(
            item["runtime_ready"] for item in design_statuses
        )
        binding_status = (
            "ready"
            if runtime_ready
            else "partially_bound"
            if any(item["binding_status"] != "unbound" for item in design_statuses)
            else "unbound"
        )
        return {
            "published": published is not None,
            "published_graph_id": (
                published.graph_id if published is not None else None
            ),
            "published_graph_version": (
                published.version if published is not None else None
            ),
            "published_graph_hash": (
                published.graph_hash if published is not None else None
            ),
            "runtime_ready": runtime_ready,
            "binding_status": binding_status,
            "designs": design_statuses,
        }

    def _formal_graph_history_locked(self) -> list[YanxianPublishedGraph]:
        """Return the verified formal chain from the built-in root to last-good."""

        current_draft = _current_formal_draft()
        current_root = _current_formal_published_graph(current_draft)
        native_roots = [
            graph for graph in self._state.published_graphs
            if not graph.has_governance_provenance
        ]
        if len(native_roots) != 1:
            self._raise_invalid("The formal graph must have exactly one native root.")
        root = native_roots[0]
        if root != current_root and root not in _prior_formal_native_roots(current_draft):
            self._raise_invalid("The formal graph native root is not recognized.")
        if not any(graph.has_governance_provenance for graph in self._state.published_graphs):
            if root != current_root and self._state.drafts != [
                root.draft_snapshot.model_copy(update={"status": YanxianGraphStatus.DRAFT})
            ]:
                self._raise_invalid("The prior native root has unpreserved draft content.")
            return [current_root]

        # Approved descendants stay bound to the exact persisted native root.
        # A new built-in prompt must never reinterpret their approval or hash.
        history = [root]
        current = root
        candidates = [
            graph for graph in self._state.published_graphs
            if graph.has_governance_provenance
            and _draft_has_builtin_design(
                graph.draft_snapshot, XINGSHI_FORMAL_DEFAULT_DESIGN_ID,
            )
        ]
        while True:
            successors = [
                graph for graph in candidates
                if graph.version == current.version + 1
                and graph.governance_base_graph_hash == current.graph_hash
                and self._formal_graph_is_exact_locked(graph)
            ]
            if len(successors) > 1:
                self._raise_invalid("The formal graph has ambiguous approved successors.")
            if not successors:
                break
            current = successors[0]
            history.append(current)
        return history

    @staticmethod
    def _formal_graph_is_exact_locked(graph: YanxianPublishedGraph) -> bool:
        if (
            graph.source_draft_id != graph.draft_snapshot.draft_id
            or graph.draft_snapshot.status != YanxianGraphStatus.PUBLISHED
            or graph.graph_hash
            != xsy_canonical_hash(graph.draft_snapshot.model_dump(mode="json"))
        ):
            return False
        try:
            from .formal_analysis import formal_binding_snapshot

            formal_binding_snapshot(graph)
        except ValueError:
            return False
        return True

    def manual(self) -> dict[str, Any]:
        return {
            "title": "星识云图工作手册",
            "content": (
                "星识云图只把内置当前正式图绑定到运行时。运行时只执行已发布且散列"
                "匹配的版本；画布只展示当前状态，不展示恢复链或其他设计版本。"
                "M01 的十类合法记录都已是北辰实际可见的输出或经历，由确定性接入器"
                "直接写入正式记忆，随后按"
                "每日事件、每日认知与临时知识、每日关系与社会组织、周记、月记、年记"
                "的固定顺序整理。正式表使用 PostgreSQL 固定逻辑表和自动时间分区。"
            ),
            "node_building": (
                "页面只显示唯一正式图，不提供模拟副本或直接编辑。图式替换必须消费"
                "不可变 JSON 提案和有效治理批准回执；适配器未就绪时失败关闭。"
            ),
            "edge_building": (
                "连线是正式图式的只读投影。新建、删除或修改连线都必须写入同一份精确"
                "JSON 申请，审批后由治理脚本原样应用，不再让 LLM 二次重写。"
            ),
            "time_node": (
                "默认图的时间节点已经绑定北辰星识云图正式任务组，支持心跳、漏跑补偿、"
                "幂等重试、断点续跑、热重载和有界停止。用户新增的自定义时间节点仍只生成"
                "自动任务草案，正式注册必须经过核心管理员确认。"
            ),
            "channel_policy": (
                "星识云图不建立独立 LLM 对话渠道。设计讨论、JSON 提案与投票提醒都经北辰"
                "主对话和治理模块流转，画布仅消费正式状态。"
            ),
            "memory_policy": (
                "正式记忆直接使用 M01 标准化后的信息结构。纯系统 trace、lease、retry"
                " 与 telemetry 从不进入 M01，只由模块一运行证据合同记录。"
                "上下文组装从正式记忆读取完整片段，不设置过渡记忆表。"
            ),
            "preparation_stage": (
                "整理任务等待用户无交互十五分钟后串行运行，失败不会推进完成标记；"
                "补写按最早缺口逐项执行。增量阅读仅在所有整理写入停止后进行，并在读取"
                "期间短暂冻结正式记忆写入。"
            ),
            "node_types": [
                NODE_CATALOG[item] | {"node_type": item.value}
                for item in ACTIVE_NODE_TYPES
            ],
            "principles": [
                "all_legal_m01_experiences_route_directly_to_formal_memory",
                "pure_runtime_evidence_never_enters_m01",
                "no_intermediate_memory_table",
                "interpretive_tables_are_written_only_by_standard_beichen_flows",
                "only_approved_immutable_json_can_replace_the_formal_graph",
                "published_graph_hash_is_the_runtime_boundary",
                "runtime_binding_and_receipts_must_be_real_before_ready",
                "postgresql_parent_tables_use_automatic_time_partitions",
                "monthly_backup_waits_for_postgresql_and_notebook_receipts",
            ],
        }

    def list_tables(self) -> tuple[XsyTableDeclaration, ...]:
        self._require_started()
        with self._lock:
            return tuple(sorted(self._state.tables, key=lambda item: item.table_name))

    def get_table(self, table_name: str) -> XsyTableDeclaration:
        self._require_started()
        with self._lock:
            table = self._table_locked(table_name)
            return table

    def get_published_graph(self, graph_id: str) -> YanxianPublishedGraph:
        self._require_started()
        with self._lock:
            graph = next(
                (
                    item
                    for item in self._state.published_graphs
                    if item.graph_id == graph_id
                ),
                None,
            )
            if graph is None:
                self._raise_unknown("Published Yanxian graph was not found.")
            if graph.has_governance_provenance and (
                graph.source_draft_id == _stable_xsy_id("xgraph", XINGSHI_FORMAL_DEFAULT_DESIGN_ID)
                or graph.draft_snapshot.draft_id == _stable_xsy_id("xgraph", XINGSHI_FORMAL_DEFAULT_DESIGN_ID)
                or _draft_has_builtin_design(graph.draft_snapshot, XINGSHI_FORMAL_DEFAULT_DESIGN_ID)
            ) and graph not in self._formal_graph_history_locked():
                self._raise_unknown("The approved formal graph is outside the verified history.")
            return graph

    def export_design_zip(
        self,
        graph_id: str,
        target_directory: str | Path,
    ) -> Path:
        self._require_started()
        with self._lock:
            graph = self.get_published_graph(graph_id)
            package = _xingshi_design_package(graph)
        output_root = Path(target_directory)
        output_root.mkdir(parents=True, exist_ok=True)
        target = _next_available_path(
            output_root / f"{_safe_package_name(graph.graph_id)}.zip"
        )
        temporary = Path(
            tempfile.mkdtemp(
                prefix=f".{target.stem}.zip.",
                dir=str(output_root),
            )
        )
        try:
            material_root = temporary / "material"
            material_root.mkdir(parents=True, exist_ok=True)
            for relative_path, payload in package.items():
                path = material_root / relative_path
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(payload, encoding="utf-8", newline="\n")
            temporary_zip = temporary / "package.zip"
            with zipfile.ZipFile(
                temporary_zip,
                mode="w",
                compression=zipfile.ZIP_DEFLATED,
            ) as archive:
                for path in sorted(
                    item for item in material_root.rglob("*") if item.is_file()
                ):
                    archive.write(path, path.relative_to(material_root).as_posix())
            os.replace(temporary_zip, target)
        except Exception as exc:
            raise HubRuntimeError(
                HUB_XINGSHI_DESIGN_WORKSPACE_INVALID,
                "The Xingshi design ZIP could not be exported.",
            ) from exc
        finally:
            if temporary.exists():
                shutil.rmtree(temporary, ignore_errors=True)
        return target

    def upsert_table(self, payload: Mapping[str, Any]) -> XsyTableDeclaration:
        self._require_started()
        with self._lock:
            candidate = self._table_from_payload(payload)
            existing = [
                item
                for item in self._state.tables
                if item.table_name != candidate.table_name
            ]
            self._replace_state_locked(tables=[*existing, candidate])
            return candidate

    def delete_table(self, table_name: str) -> XsyTableDeclaration:
        self._require_started()
        with self._lock:
            removed = self._table_locked(table_name)
            used_by_nodes = [
                node.node_id
                for draft in self._state.drafts
                for node in draft.nodes
                if node.target_table == table_name
            ]
            if used_by_nodes:
                raise HubRuntimeError(
                    HUB_XINGSHI_DESIGN_WORKSPACE_DENIED,
                    "The table is referenced by Yanxian nodes.",
                    details={"nodes": used_by_nodes},
                )
            tables = [
                item for item in self._state.tables if item.table_name != table_name
            ]
            records = [
                item for item in self._state.records if item.table_name != table_name
            ]
            self._replace_state_locked(tables=tables, records=records)
            return removed

    def query_records(
        self,
        table_name: str,
        *,
        contains_text: str | None = None,
        limit: int = 50,
        offset: int = 0,
    ) -> list[XsyTableRecord]:
        self._require_started()
        self.get_table(table_name)
        needle = (contains_text or "").strip().lower()
        with self._lock:
            records = [
                item for item in self._state.records if item.table_name == table_name
            ]
            if needle:
                records = [
                    item
                    for item in records
                    if needle in item.summary.lower()
                    or needle in json.dumps(item.content, ensure_ascii=False).lower()
                ]
            bounded_offset = max(0, offset)
            bounded_limit = max(1, min(limit, 200))
            return sorted(records, key=lambda item: item.updated_at, reverse=True)[
                bounded_offset : bounded_offset + bounded_limit
            ]

    def read_record(self, record_id: str) -> XsyTableRecord:
        self._require_started()
        with self._lock:
            record = self._record_locked(record_id)
            return record

    def record_table_name(self, record_id: str) -> str:
        self._require_started()
        with self._lock:
            return self._record_locked(record_id).table_name

    def copy_record_ref(self, record_id: str) -> dict[str, Any]:
        record = self.read_record(record_id)
        return {
            "ref_type": "xsy_table_record",
            "table_name": record.table_name,
            "record_id": record.record_id,
            "summary": record.summary,
        }

    def insert_record(
        self,
        *,
        table_name: str,
        summary: str,
        content: Mapping[str, Any],
        source_ref: str | None = None,
        require_llm_edit: bool = False,
    ) -> XsyTableRecord:
        self._require_started()
        with self._lock:
            table = self._table_locked(table_name)
            self._assert_table_writable(table, require_llm_edit=require_llm_edit)
            record = XsyTableRecord(
                table_name=table_name,
                summary=summary.strip(),
                content=dict(content),
                source_ref=source_ref,
            )
            self._replace_state_locked(records=[*self._state.records, record])
            return record

    def update_record(
        self,
        *,
        record_id: str,
        summary: str | None = None,
        content: Mapping[str, Any] | None = None,
        require_llm_edit: bool = False,
    ) -> XsyTableRecord:
        self._require_started()
        with self._lock:
            record = self._record_locked(record_id)
            table = self._table_locked(record.table_name)
            self._assert_table_writable(table, require_llm_edit=require_llm_edit)
            updated = record.model_copy(
                update={
                    "summary": record.summary if summary is None else summary.strip(),
                    "content": record.content if content is None else dict(content),
                    "updated_at": utc_now(),
                }
            )
            records = [
                updated if item.record_id == record_id else item
                for item in self._state.records
            ]
            self._replace_state_locked(records=records)
            return updated

    def delete_record(
        self,
        record_id: str,
        *,
        require_llm_edit: bool = False,
    ) -> XsyTableRecord:
        self._require_started()
        with self._lock:
            record = self._record_locked(record_id)
            table = self._table_locked(record.table_name)
            self._assert_table_writable(table, require_llm_edit=require_llm_edit)
            records = [
                item for item in self._state.records if item.record_id != record_id
            ]
            self._replace_state_locked(records=records)
            return record

    def list_documents(self) -> tuple[XsyDocumentDeclaration, ...]:
        self._require_started()
        with self._lock:
            return tuple(sorted(self._state.documents, key=lambda item: item.title))

    def get_document(self, doc_id: str) -> XsyDocumentDeclaration:
        self._require_started()
        with self._lock:
            return self._document_locked(doc_id)

    def upsert_document(
        self,
        payload: Mapping[str, Any],
    ) -> XsyDocumentDeclaration:
        self._require_started()
        with self._lock:
            base = dict(payload)
            if "doc_id" in base and base["doc_id"]:
                current = self._document_locked(str(base["doc_id"]))
                base = {
                    **current.model_dump(mode="python"),
                    **base,
                    "version": current.version + 1,
                    "updated_at": utc_now(),
                }
            document = XsyDocumentDeclaration.model_validate(base)
            documents = [
                item for item in self._state.documents if item.doc_id != document.doc_id
            ]
            self._replace_state_locked(documents=[*documents, document])
            return document

    def list_drafts(self) -> tuple[YanxianGraphDraft, ...]:
        self._require_started()
        with self._lock:
            selected = self._selected_draft_locked()
            return (selected,) if selected is not None else ()

    def get_draft(self, draft_id: str) -> YanxianGraphDraft:
        self._require_started()
        with self._lock:
            selected = self._selected_draft_locked()
            if selected is None or draft_id != selected.draft_id:
                self._deny_multiple_designs()
            return selected

    def create_draft(
        self,
        *,
        title: str,
        purpose: str = "",
    ) -> YanxianGraphDraft:
        del title, purpose
        self._deny_multiple_designs()

    def delete_draft(self, draft_id: str) -> YanxianGraphDraft:
        del draft_id
        self._deny_multiple_designs()

    def save_draft_as(
        self,
        draft_id: str,
        *,
        title: str,
    ) -> YanxianGraphDraft:
        del draft_id, title
        self._deny_multiple_designs()

    def replace_draft_snapshot(
        self,
        draft_id: str,
        payload: Mapping[str, Any],
        *,
        tables: list[Mapping[str, Any]] | None = None,
    ) -> YanxianGraphDraft:
        self._require_started()
        with self._lock:
            existing = self._draft_locked(draft_id)
            table_values = list(self._state.tables)
            for table_payload in tables or []:
                table = self._table_from_payload(dict(table_payload))
                table_values = [
                    item for item in table_values if item.table_name != table.table_name
                ]
                table_values.append(table)
            values = dict(payload)
            values["draft_id"] = draft_id
            values.setdefault("title", existing.title)
            values.setdefault("purpose", existing.purpose)
            values.setdefault("created_at", existing.created_at)
            values["revision"] = existing.revision + 1
            values["updated_at"] = utc_now()
            draft = YanxianGraphDraft.model_validate(values)
            drafts = [
                draft if item.draft_id == draft_id else item
                for item in self._state.drafts
            ]
            self._replace_state_locked(tables=table_values, drafts=drafts)
            return draft

    def save_draft_snapshot_as(
        self,
        payload: Mapping[str, Any],
        *,
        title: str,
        tables: list[Mapping[str, Any]] | None = None,
    ) -> YanxianGraphDraft:
        del payload, title, tables
        self._deny_multiple_designs()

    def upsert_node(
        self,
        draft_id: str,
        payload: Mapping[str, Any],
    ) -> YanxianGraphDraft:
        self._require_started()
        with self._lock:
            draft = self._draft_locked(draft_id)
            node_payload = _normalize_node_payload(payload)
            if not node_payload.get("node_id"):
                node_payload["node_id"] = self._unique_node_id_locked(
                    draft,
                    str(node_payload.get("title") or "node"),
                )
            existing = next(
                (
                    item
                    for item in draft.nodes
                    if item.node_id == node_payload["node_id"]
                ),
                None,
            )
            if existing is not None:
                node_payload = {
                    **existing.model_dump(mode="python"),
                    **node_payload,
                    "version": existing.version + 1,
                }
            else:
                node_payload = self._node_defaults(node_payload, len(draft.nodes))
            node = YanxianNode.model_validate(node_payload)
            nodes = [item for item in draft.nodes if item.node_id != node.node_id]
            return self._replace_draft_locked(
                draft.model_copy(update={"nodes": [*nodes, node]})
            )

    def move_node(
        self,
        draft_id: str,
        *,
        node_id: str,
        position: Mapping[str, Any],
    ) -> YanxianGraphDraft:
        self._require_started()
        with self._lock:
            draft = self._draft_locked(draft_id)
            moved = False
            nodes: list[YanxianNode] = []
            for node in draft.nodes:
                if node.node_id == node_id:
                    nodes.append(
                        node.model_copy(
                            update={
                                "position": YanxianPosition.model_validate(position)
                            }
                        )
                    )
                    moved = True
                else:
                    nodes.append(node)
            if not moved:
                self._raise_unknown("Yanxian node was not found.")
            return self._replace_draft_locked(draft.model_copy(update={"nodes": nodes}))

    def delete_node(self, draft_id: str, *, node_id: str) -> YanxianGraphDraft:
        self._require_started()
        with self._lock:
            draft = self._draft_locked(draft_id)
            target = next(
                (item for item in draft.nodes if item.node_id == node_id), None
            )
            if target is None:
                self._raise_unknown("Yanxian node was not found.")
            if target.node_type == YanxianNodeType.CHAT_BOX:
                raise HubRuntimeError(
                    HUB_XINGSHI_DESIGN_WORKSPACE_DENIED,
                    "The Xingshi chat box node cannot be deleted.",
                )
            nodes = [item for item in draft.nodes if item.node_id != node_id]
            edges = [
                item
                for item in draft.edges
                if item.from_node != node_id and item.to_node != node_id
            ]
            return self._replace_draft_locked(
                draft.model_copy(update={"nodes": nodes, "edges": edges})
            )

    def connect_edge(
        self,
        draft_id: str,
        payload: Mapping[str, Any],
    ) -> YanxianGraphDraft:
        self._require_started()
        with self._lock:
            draft = self._draft_locked(draft_id)
            edge = YanxianEdge.model_validate(payload)
            self._validate_edge_ports(draft, edge)
            for current in draft.edges:
                if (
                    current.from_node == edge.from_node
                    and current.from_port == edge.from_port
                    and current.to_node == edge.to_node
                    and current.to_port == edge.to_port
                ):
                    return draft
            edges = [item for item in draft.edges if item.edge_id != edge.edge_id]
            return self._replace_draft_locked(
                draft.model_copy(update={"edges": [*edges, edge]})
            )

    def build_edge(
        self,
        draft_id: str,
        *,
        edge_id: str,
        build_prompt: str,
        build_cache: str,
    ) -> YanxianGraphDraft:
        self._require_started()
        with self._lock:
            draft = self._draft_locked(draft_id)
            edges: list[YanxianEdge] = []
            found = False
            for edge in draft.edges:
                if edge.edge_id != edge_id:
                    edges.append(edge)
                    continue
                found = True
                edges.append(
                    edge.model_copy(
                        update={
                            "build_status": "built",
                            "build_prompt": build_prompt[:8192],
                            "build_cache": build_cache[:65536],
                            "built_at": utc_now(),
                        }
                    )
                )
            if not found:
                self._raise_unknown("Yanxian edge was not found.")
            return self._replace_draft_locked(draft.model_copy(update={"edges": edges}))

    def delete_edge(self, draft_id: str, *, edge_id: str) -> YanxianGraphDraft:
        self._require_started()
        with self._lock:
            draft = self._draft_locked(draft_id)
            edges = [item for item in draft.edges if item.edge_id != edge_id]
            if len(edges) == len(draft.edges):
                self._raise_unknown("Yanxian edge was not found.")
            return self._replace_draft_locked(draft.model_copy(update={"edges": edges}))

    def upsert_annotation(
        self,
        draft_id: str,
        payload: Mapping[str, Any],
    ) -> YanxianGraphDraft:
        self._require_started()
        with self._lock:
            draft = self._draft_locked(draft_id)
            box = YanxianAnnotationBox.model_validate(payload)
            annotations = [
                item
                for item in draft.annotations
                if item.annotation_id != box.annotation_id
            ]
            return self._replace_draft_locked(
                draft.model_copy(update={"annotations": [*annotations, box]})
            )

    def delete_annotation(
        self,
        draft_id: str,
        *,
        annotation_id: str,
    ) -> YanxianGraphDraft:
        self._require_started()
        with self._lock:
            draft = self._draft_locked(draft_id)
            annotations = [
                item
                for item in draft.annotations
                if item.annotation_id != annotation_id
            ]
            if len(annotations) == len(draft.annotations):
                self._raise_unknown("Yanxian annotation was not found.")
            return self._replace_draft_locked(
                draft.model_copy(update={"annotations": annotations})
            )

    def upsert_view_group(
        self,
        draft_id: str,
        payload: Mapping[str, Any],
    ) -> YanxianGraphDraft:
        self._require_started()
        with self._lock:
            draft = self._draft_locked(draft_id)
            group = YanxianViewGroup.model_validate(payload)
            groups = [
                item for item in draft.view_groups if item.view_id != group.view_id
            ]
            return self._replace_draft_locked(
                draft.model_copy(update={"view_groups": [*groups, group]})
            )

    def validate_draft(self, draft_id: str) -> YanxianValidationResult:
        self._require_started()
        with self._lock:
            draft = self._draft_locked(draft_id)
            return self._validate_draft_locked(draft)

    def publish_draft(self, draft_id: str) -> YanxianPublishedGraph:
        self._require_started()
        with self._lock:
            draft = self._draft_locked(draft_id)
            validation = self._validate_draft_locked(draft)
            if not validation.valid:
                raise HubRuntimeError(
                    HUB_XINGSHI_DESIGN_WORKSPACE_INVALID,
                    "Yanxian graph draft is not valid.",
                    details=validation.model_dump(mode="json"),
                )
            snapshot = draft.model_copy(
                update={
                    "status": YanxianGraphStatus.PUBLISHED,
                    "updated_at": utc_now(),
                }
            )
            graph_hash = xsy_canonical_hash(snapshot.model_dump(mode="json"))
            version = 1 + sum(
                1
                for item in self._state.published_graphs
                if item.source_draft_id == draft_id
            )
            published = YanxianPublishedGraph(
                source_draft_id=draft_id,
                title=draft.title,
                version=version,
                graph_hash=graph_hash,
                draft_snapshot=snapshot,
            )
            self._replace_state_locked(
                published_graphs=[published, *self._state.published_graphs]
            )
            return published

    def refresh_node_review(
        self,
        draft_id: str,
        *,
        node_id: str,
    ) -> YanxianGraphDraft:
        self._require_started()
        with self._lock:
            draft = self._draft_locked(draft_id)
            incoming = [edge for edge in draft.edges if edge.to_node == node_id]
            outgoing = [edge for edge in draft.edges if edge.from_node == node_id]
            nodes = []
            found = False
            for node in draft.nodes:
                if node.node_id != node_id:
                    nodes.append(node)
                    continue
                found = True
                cache = {
                    "node_id": node.node_id,
                    "node_type": node.node_type.value,
                    "target_table": node.target_table,
                    "target_document": node.target_document,
                    "incoming": [
                        {
                            "from_node": edge.from_node,
                            "from_port": edge.from_port,
                            "to_port": edge.to_port,
                            "data_type": edge.data_type.value,
                        }
                        for edge in incoming
                    ],
                    "outgoing": [
                        {
                            "to_node": edge.to_node,
                            "from_port": edge.from_port,
                            "to_port": edge.to_port,
                            "data_type": edge.data_type.value,
                        }
                        for edge in outgoing
                    ],
                    "parameters": [
                        {
                            "param_id": item.param_id,
                            "control": item.control.value,
                            "current_value": item.current_value,
                        }
                        for item in node.parameters
                    ],
                }
                nodes.append(
                    node.model_copy(
                        update={
                            "review_cache": json.dumps(
                                cache,
                                ensure_ascii=False,
                                indent=2,
                            ),
                            "last_review_at": utc_now(),
                        }
                    )
                )
            if not found:
                self._raise_unknown("Yanxian node was not found.")
            return self._replace_draft_locked(draft.model_copy(update={"nodes": nodes}))

    def store_node_test_result(
        self,
        draft_id: str,
        *,
        node_id: str,
        output: str,
    ) -> YanxianGraphDraft:
        self._require_started()
        with self._lock:
            draft = self._draft_locked(draft_id)
            nodes = []
            found = False
            for node in draft.nodes:
                if node.node_id != node_id:
                    nodes.append(node)
                    continue
                found = True
                nodes.append(
                    node.model_copy(
                        update={
                            "test_output_cache": output[:65536],
                            "last_test_run_at": utc_now(),
                        }
                    )
                )
            if not found:
                self._raise_unknown("Yanxian node was not found.")
            return self._replace_draft_locked(draft.model_copy(update={"nodes": nodes}))

    def store_node_build_result(
        self,
        draft_id: str,
        *,
        node_id: str,
        build_prompt: str,
        build_cache: str,
        code_text: str | None = None,
    ) -> YanxianGraphDraft:
        self._require_started()
        with self._lock:
            draft = self._draft_locked(draft_id)
            nodes = []
            found = False
            for node in draft.nodes:
                if node.node_id != node_id:
                    nodes.append(node)
                    continue
                found = True
                updates: dict[str, Any] = {
                    "build_prompt": build_prompt[:65536],
                    "build_cache": build_cache[:65536],
                    "build_locked": False,
                    "version": node.version + 1,
                }
                if code_text is not None:
                    updates["code_text"] = code_text[:65536]
                nodes.append(node.model_copy(update=updates))
            if not found:
                self._raise_unknown("Yanxian node was not found.")
            return self._replace_draft_locked(draft.model_copy(update={"nodes": nodes}))

    def _load(self) -> XingshiDesignWorkspaceState:
        if not self.path.exists():
            return _default_state()
        try:
            payload = json.loads(self.path.read_text(encoding="utf-8"))
            layout_version = payload.get("workspace_layout_version")
            if layout_version != WORKSPACE_LAYOUT_VERSION:
                raise HubRuntimeError(
                    HUB_XINGSHI_DESIGN_WORKSPACE_INVALID,
                    "The Xingshi design workspace layout version is unsupported.",
                    details={
                        "actual_layout_version": layout_version,
                        "supported_layout_version": WORKSPACE_LAYOUT_VERSION,
                    },
                )
            return XingshiDesignWorkspaceState.model_validate(payload)
        except (OSError, json.JSONDecodeError, ValidationError) as exc:
            self._last_error = type(exc).__name__
            raise HubRuntimeError(
                HUB_XINGSHI_DESIGN_WORKSPACE_INVALID,
                "The Xingshi design workspace file is invalid.",
            ) from exc

    def _ensure_current_formal_design_locked(self) -> bool:
        previous = self._state
        formal_history = self._formal_graph_history_locked()
        current_graph = formal_history[-1]
        canonical = current_graph.draft_snapshot.model_copy(
            update={"status": YanxianGraphStatus.DRAFT}
        )
        # Keep the verified chain so a later corrupted candidate falls back to
        # the preceding last-good graph instead of silently changing runtime.
        # Retain unselected approval facts too. In particular, a sole damaged
        # descendant still anchors its prior native root on the next restart.
        published_graphs = (
            list(previous.published_graphs)
            if any(graph.has_governance_provenance for graph in previous.published_graphs)
            else list(reversed(formal_history))
        )

        candidate = XingshiDesignWorkspaceState.model_validate(
            {
                **previous.model_dump(mode="python"),
                "workspace_layout_version": WORKSPACE_LAYOUT_VERSION,
                "tables": _current_formal_tables(),
                "documents": [_current_formal_manual()],
                "records": [],
                "drafts": [canonical],
                "published_graphs": published_graphs,
            }
        )
        if _current_formal_state_equivalent(previous, candidate):
            return False
        self._state = candidate.model_copy(
            update={
                "revision": previous.revision + 1,
                "updated_at": utc_now(),
            }
        )
        return True

    def _write_locked(self) -> None:
        temporary = self.path.with_name(f".{self.path.name}.{uuid4().hex}.tmp")
        try:
            with temporary.open("w", encoding="utf-8", newline="\n") as file:
                json.dump(
                    self._state.model_dump(mode="json"),
                    file,
                    ensure_ascii=False,
                    indent=2,
                )
                file.write("\n")
                file.flush()
                os.fsync(file.fileno())
            os.replace(temporary, self.path)
            self._last_error = None
        except OSError as exc:
            self._last_error = type(exc).__name__
            raise HubRuntimeError(
                HUB_XINGSHI_DESIGN_WORKSPACE_INVALID,
                "The Xingshi design workspace file could not be saved.",
            ) from exc
        finally:
            temporary.unlink(missing_ok=True)

    def _replace_state_locked(self, **updates: Any) -> None:
        payload = {
            **self._state.model_dump(mode="python"),
            **updates,
            "revision": self._state.revision + 1,
            "updated_at": utc_now(),
        }
        self._state = XingshiDesignWorkspaceState.model_validate(payload)
        self._write_locked()

    def _replace_draft_locked(self, draft: YanxianGraphDraft) -> YanxianGraphDraft:
        updated = draft.model_copy(
            update={
                "revision": draft.revision + 1,
                "updated_at": utc_now(),
            }
        )
        drafts = [
            updated if item.draft_id == updated.draft_id else item
            for item in self._state.drafts
        ]
        self._replace_state_locked(drafts=drafts)
        return updated

    def _selected_draft_locked(
        self,
        *,
        draft_id: str | None = None,
    ) -> YanxianGraphDraft | None:
        if draft_id:
            return self._draft_locked(draft_id)
        if not self._state.drafts:
            return None
        current = next(
            (
                draft
                for draft in self._state.drafts
                if _draft_has_builtin_design(
                    draft,
                    XINGSHI_FORMAL_DEFAULT_DESIGN_ID,
                )
            ),
            None,
        )
        if current is not None:
            return current
        return sorted(
            self._state.drafts,
            key=lambda item: item.updated_at,
            reverse=True,
        )[0]

    def _memory_interface_locked(self) -> dict[str, Any]:
        return {
            "status": "formal_memory_direct",
            "table_name": "formal_memory_records",
            "system_log_owner": "module1_runtime_evidence",
            "system_log_query": "restricted_diagnostic_port",
            "source": "m01_experience_journal",
            "tools": ["xingshi.business.query"],
            "whole_segments_only": True,
            "intermediate_table": None,
        }

    def _source_table_summaries_locked(self) -> list[dict[str, Any]]:
        return []

    def _table_summaries_locked(self) -> list[dict[str, Any]]:
        return [
            {
                "table_name": item.table_name,
                "display_name": item.display_name,
                "data_nature": item.data_nature.value,
                "is_evidence_layer": item.is_evidence_layer,
                "llm_query_enabled": item.llm_query_enabled,
                "llm_edit_enabled": item.llm_edit_enabled,
                "is_test_table": item.is_test_table,
                "logical_views": item.logical_views,
            }
            for item in sorted(self._state.tables, key=lambda value: value.table_name)
        ]

    def _document_summaries_locked(self) -> list[dict[str, Any]]:
        return [
            {
                "doc_id": item.doc_id,
                "title": item.title,
                "doc_format": item.doc_format.value,
                "llm_read_enabled": item.llm_read_enabled,
                "llm_edit_enabled": item.llm_edit_enabled,
                "version": item.version,
            }
            for item in sorted(self._state.documents, key=lambda value: value.title)
        ]

    def _table_from_payload(
        self,
        payload: Mapping[str, Any],
    ) -> XsyTableDeclaration:
        values = _normalize_table_payload(payload)
        existing = None
        if values.get("table_name"):
            existing = next(
                (
                    item
                    for item in self._state.tables
                    if item.table_name == values["table_name"]
                ),
                None,
            )
        if existing is not None:
            values = {
                **existing.model_dump(mode="python"),
                **values,
                "updated_at": utc_now(),
            }
        return XsyTableDeclaration.model_validate(values)

    def _node_defaults(
        self,
        payload: dict[str, Any],
        index: int,
    ) -> dict[str, Any]:
        payload = _normalize_node_payload(payload)
        node_type = YanxianNodeType(str(payload.get("node_type", "free")))
        catalog = NODE_CATALOG.get(node_type)
        if catalog is not None:
            payload.setdefault("title", catalog["name"])
            payload.setdefault("description", catalog["description"])
        payload.setdefault("position", {"x": 80 + index * 40, "y": 80 + index * 40})
        payload.setdefault("input_ports", _default_input_ports(node_type))
        payload.setdefault("output_ports", _default_output_ports(node_type))
        payload.setdefault("parameters", _default_parameters(node_type))
        payload.setdefault("manual", _default_node_manual(node_type))
        payload.setdefault("code_text", _default_node_code_text(node_type))
        payload.setdefault("prompt_template", _default_node_prompt(node_type))
        return payload

    def _validate_draft_locked(
        self,
        draft: YanxianGraphDraft,
    ) -> YanxianValidationResult:
        errors: list[str] = []
        warnings: list[str] = []
        operational_nodes = [
            item for item in draft.nodes if item.node_type != YanxianNodeType.CHAT_BOX
        ]
        node_ids = {item.node_id for item in operational_nodes}
        if not draft.nodes:
            warnings.append("graph_has_no_nodes")
        if not operational_nodes:
            warnings.append("graph_has_no_executable_nodes")
        for edge in draft.edges:
            try:
                self._validate_edge_ports(draft, edge)
            except HubRuntimeError as exc:
                errors.append(f"edge_{edge.edge_id}:{exc.message}")
        incoming = {edge.to_node for edge in draft.edges}
        outgoing = {edge.from_node for edge in draft.edges}
        if operational_nodes and not (node_ids - incoming):
            errors.append("graph_has_no_entry_node")
        if operational_nodes and not (node_ids - outgoing):
            errors.append("graph_has_no_exit_node")
        for node in draft.nodes:
            if not node.description.strip():
                warnings.append(f"node_{node.node_id}_missing_description")
            if node.node_type == YanxianNodeType.TABLE_IO and node.target_table:
                table = self._table_locked(node.target_table)
                automation_only_write = bool(node.metadata.get("automation_only_write"))
                if (
                    table.is_evidence_layer or not table.llm_edit_enabled
                ) and not automation_only_write:
                    errors.append(f"node_{node.node_id}_cannot_write_target_table")
        return YanxianValidationResult(
            valid=not errors, errors=errors, warnings=warnings
        )

    def _validate_edge_ports(
        self,
        draft: YanxianGraphDraft,
        edge: YanxianEdge,
    ) -> None:
        nodes = {item.node_id: item for item in draft.nodes}
        from_node = nodes.get(edge.from_node)
        to_node = nodes.get(edge.to_node)
        from_table = self._table_endpoint_locked(edge.from_node)
        to_table = self._table_endpoint_locked(edge.to_node)
        if from_node is None and from_table is None:
            self._raise_invalid("Edge source must reference an existing node or table.")
        if to_node is None and to_table is None:
            self._raise_invalid("Edge target must reference an existing node or table.")
        if edge.to_node == f"table:{CURRENT_MEMORY_TABLE_NAME}":
            self._raise_invalid("Current memory table is read-only source only.")
        if from_node is not None and from_node.node_type == YanxianNodeType.CHAT_BOX:
            self._raise_invalid("The Xingshi chat box node cannot be connected.")
        if to_node is not None and to_node.node_type == YanxianNodeType.CHAT_BOX:
            self._raise_invalid("The Xingshi chat box node cannot be connected.")
        from_type = (
            YanxianPortDataType.RECORD_LIST
            if from_table is not None
            else self._node_port_type(from_node, edge.from_port, output=True)
        )
        to_type = (
            YanxianPortDataType.RECORD_LIST
            if to_table is not None
            else self._node_port_type(to_node, edge.to_port, output=False)
        )
        if edge.from_node.startswith("table:") and edge.from_port != "output":
            self._raise_invalid("Table source port must be output.")
        if edge.to_node.startswith("table:") and edge.to_port != "input":
            self._raise_invalid("Table target port must be input.")
        source_matches = (
            from_type == YanxianPortDataType.JSON or from_type == edge.data_type
        )
        target_matches = (
            to_type == YanxianPortDataType.JSON or to_type == edge.data_type
        )
        if not source_matches or not target_matches:
            self._raise_invalid("Edge port data types do not match.")

    def _table_endpoint_locked(self, endpoint_id: str) -> XsyTableDeclaration | None:
        if not endpoint_id.startswith("table:"):
            return None
        table_name = endpoint_id.split(":", 1)[1]
        return self._table_locked(table_name)

    def _node_port_type(
        self,
        node: YanxianNode | None,
        port_id: str,
        *,
        output: bool,
    ) -> YanxianPortDataType:
        if node is None:
            self._raise_invalid("Edge endpoint node was not found.")
        ports = node.output_ports if output else node.input_ports
        port = next((item for item in ports if item.port_id == port_id), None)
        if port is None:
            self._raise_invalid("Edge ports must reference declared node ports.")
        return port.data_type

    def _table_locked(self, table_name: str) -> XsyTableDeclaration:
        table = next(
            (item for item in self._state.tables if item.table_name == table_name),
            None,
        )
        if table is None:
            self._raise_unknown("Xingshi table declaration was not found.")
        return table

    def _record_locked(self, record_id: str) -> XsyTableRecord:
        record = next(
            (item for item in self._state.records if item.record_id == record_id),
            None,
        )
        if record is None:
            self._raise_unknown("Xingshi table record was not found.")
        return record

    def _document_locked(self, doc_id: str) -> XsyDocumentDeclaration:
        document = next(
            (item for item in self._state.documents if item.doc_id == doc_id),
            None,
        )
        if document is None:
            self._raise_unknown("Xingshi document was not found.")
        return document

    def _draft_locked(self, draft_id: str) -> YanxianGraphDraft:
        draft = next(
            (item for item in self._state.drafts if item.draft_id == draft_id),
            None,
        )
        if draft is None:
            self._raise_unknown("Yanxian graph draft was not found.")
        return draft

    def _deny_multiple_designs(self) -> NoReturn:
        self._require_started()
        raise HubRuntimeError(
            HUB_XINGSHI_DESIGN_WORKSPACE_DENIED,
            "Xingshi Graph exposes one formal design; alternate drafts, direct "
            "editing, copying, and deletion are disabled.",
        )

    def _unique_node_id_locked(
        self,
        draft: YanxianGraphDraft,
        title: str,
    ) -> str:
        existing = {item.node_id for item in draft.nodes}
        base = _slug_for(title)
        if base not in existing:
            return base
        index = 2
        while f"{base}_{index}" in existing:
            index += 1
        return f"{base}_{index}"

    @staticmethod
    def _assert_table_writable(
        table: XsyTableDeclaration,
        *,
        require_llm_edit: bool,
    ) -> None:
        if table.is_evidence_layer and require_llm_edit:
            raise HubRuntimeError(
                HUB_XINGSHI_DESIGN_WORKSPACE_DENIED,
                "LLM tools cannot modify evidence layer tables.",
            )
        if require_llm_edit and not table.llm_edit_enabled:
            raise HubRuntimeError(
                HUB_XINGSHI_DESIGN_WORKSPACE_DENIED,
                "The table declaration does not allow LLM edits.",
            )
        if not table.user_edit_enabled:
            raise HubRuntimeError(
                HUB_XINGSHI_DESIGN_WORKSPACE_DENIED,
                "The table declaration does not allow user edits.",
            )

    def _require_started(self) -> None:
        with self._lock:
            if self._started:
                return
        raise HubRuntimeError(
            HUB_XINGSHI_DESIGN_WORKSPACE_NOT_RUNNING,
            "The Xingshi design workspace is not running.",
        )

    @staticmethod
    def _raise_unknown(message: str) -> NoReturn:
        raise HubRuntimeError(HUB_XINGSHI_DESIGN_WORKSPACE_UNKNOWN, message)

    @staticmethod
    def _raise_invalid(message: str) -> NoReturn:
        raise HubRuntimeError(HUB_XINGSHI_DESIGN_WORKSPACE_INVALID, message)


def _slug_for(value: str) -> str:
    slug = re.sub(r"[^a-z0-9_]+", "_", value.lower()).strip("_")
    slug = re.sub(r"_+", "_", slug)
    if not slug or not slug[0].isalpha():
        slug = f"node_{slug or 'item'}"
    return slug[:96]


def _normalize_table_payload(payload: Mapping[str, Any]) -> dict[str, Any]:
    values = dict(payload)
    nature_aliases = {
        "archive": XsyDataNature.EVIDENCE.value,
        "archived": XsyDataNature.EVIDENCE.value,
        "derived": XsyDataNature.INTERPRETIVE.value,
        "extract": XsyDataNature.INTERPRETIVE.value,
        "extracted": XsyDataNature.INTERPRETIVE.value,
        "knowledge": XsyDataNature.INTERPRETIVE.value,
        "index": XsyDataNature.MAPPING.value,
        "tag": XsyDataNature.MAPPING.value,
        "view": XsyDataNature.MAPPING.value,
        "config": XsyDataNature.CONFIGURATION.value,
        "system_log": XsyDataNature.LOG.value,
        "runtime_log": XsyDataNature.LOG.value,
    }
    raw_nature = values.get("data_nature")
    if raw_nature is not None:
        nature = str(raw_nature).strip()
        values["data_nature"] = nature_aliases.get(nature.lower(), nature)

    if values.get("data_nature") == XsyDataNature.EVIDENCE.value:
        values["is_evidence_layer"] = True
        values["llm_edit_enabled"] = False
    elif values.get("is_evidence_layer"):
        values["llm_edit_enabled"] = False

    field_items: Any = values.get("recommended_fields")
    if field_items is None:
        field_items = values.pop("fields", None)
    else:
        values.pop("fields", None)
    if field_items is None:
        field_items = values.pop("columns", None)
    else:
        values.pop("columns", None)
    if field_items is not None:
        values["recommended_fields"] = _normalize_recommended_fields(field_items)
    return values


def _normalize_recommended_fields(value: Any) -> list[dict[str, Any]]:
    if not isinstance(value, list):
        return [{"name": str(value)}] if str(value).strip() else []
    fields: list[dict[str, Any]] = []
    for item in value:
        if isinstance(item, Mapping):
            fields.append(dict(item))
        elif str(item).strip():
            fields.append({"name": str(item).strip()})
    return fields


def _normalize_node_payload(payload: Mapping[str, Any]) -> dict[str, Any]:
    values = dict(payload)
    values["node_type"] = _normalize_node_type(values.get("node_type"))

    if not values.get("title"):
        for key in ("label", "name"):
            if values.get(key):
                values["title"] = str(values[key])
                break
    if not values.get("description") and values.get("instruction"):
        values["description"] = str(values["instruction"])
    if values.get("prompt") and not values.get("prompt_template"):
        values["prompt_template"] = str(values["prompt"])
    if values.get("instruction") and not values.get("build_prompt"):
        values["build_prompt"] = str(values["instruction"])
    if values.get("code") and not values.get("code_text"):
        values["code_text"] = str(values["code"])
    if values.get("table_name") and not values.get("target_table"):
        values["target_table"] = str(values["table_name"])
    if values.get("doc_id") and not values.get("target_document"):
        values["target_document"] = str(values["doc_id"])

    parameter_updates = _node_parameter_updates(values)
    if parameter_updates:
        node_type = YanxianNodeType(str(values["node_type"]))
        values["parameters"] = _merge_parameter_values(
            values.get("parameters"),
            node_type=node_type,
            updates=parameter_updates,
        )

    allowed = set(YanxianNode.model_fields)
    metadata = (
        values.get("metadata") if isinstance(values.get("metadata"), dict) else {}
    )
    llm_supplied: dict[str, Any] = {}
    normalized: dict[str, Any] = {}
    for key, value in values.items():
        if key in allowed:
            normalized[key] = value
        elif value is not None and value != "":
            llm_supplied[key] = value
    if llm_supplied:
        normalized["metadata"] = {
            **dict(metadata),
            "llm_supplied": llm_supplied,
        }
    return normalized


def _normalize_node_type(value: Any) -> str:
    raw = str(value or YanxianNodeType.FREE.value).strip()
    aliases = {
        "select": YanxianNodeType.FIELD_SELECT.value,
        "field_select_node": YanxianNodeType.FIELD_SELECT.value,
        "筛选节点": YanxianNodeType.FIELD_SELECT.value,
        "filter": YanxianNodeType.FIELD_FILTER.value,
        "过滤节点": YanxianNodeType.FIELD_FILTER.value,
        "free_node": YanxianNodeType.FREE.value,
        "自由节点": YanxianNodeType.FREE.value,
        "classify": YanxianNodeType.FIELD_CLASSIFY.value,
        "分类节点": YanxianNodeType.FIELD_CLASSIFY.value,
        "summary": YanxianNodeType.FIELD_SUMMARY.value,
        "summarize": YanxianNodeType.FIELD_SUMMARY.value,
        "总结节点": YanxianNodeType.FIELD_SUMMARY.value,
        "transform": YanxianNodeType.FIELD_TRANSFORM.value,
        "变换节点": YanxianNodeType.FIELD_TRANSFORM.value,
        "store": YanxianNodeType.STORAGE.value,
        "storage_node": YanxianNodeType.STORAGE.value,
        "存储节点": YanxianNodeType.STORAGE.value,
        "time": YanxianNodeType.TIME_TRIGGER.value,
        "time_node": YanxianNodeType.TIME_TRIGGER.value,
        "时间节点": YanxianNodeType.TIME_TRIGGER.value,
        "table": YanxianNodeType.TABLE_IO.value,
        "table_io_node": YanxianNodeType.TABLE_IO.value,
        "表读取和写入节点": YanxianNodeType.TABLE_IO.value,
        "file": YanxianNodeType.FILE_READ.value,
        "file_read_node": YanxianNodeType.FILE_READ.value,
        "读取节点": YanxianNodeType.FILE_READ.value,
        "compare": YanxianNodeType.FIELD_COMPARE.value,
        "比较节点": YanxianNodeType.FIELD_COMPARE.value,
        "score": YanxianNodeType.FIELD_SCORE.value,
        "evaluate": YanxianNodeType.FIELD_SCORE.value,
        "评价节点": YanxianNodeType.FIELD_SCORE.value,
        "judge": YanxianNodeType.FIELD_JUDGE.value,
        "判断节点": YanxianNodeType.FIELD_JUDGE.value,
    }
    return aliases.get(raw.lower(), aliases.get(raw, raw))


def _node_parameter_updates(values: Mapping[str, Any]) -> dict[str, str]:
    node_type = _normalize_node_type(values.get("node_type"))
    prompt = _first_text(
        values,
        ("prompt", "instruction", "task_rule", "rule", "criteria", "description_rule"),
    )
    updates: dict[str, str] = {}
    if node_type in {
        YanxianNodeType.FIELD_SELECT.value,
        YanxianNodeType.FIELD_FILTER.value,
    }:
        fields = _first_field_list(
            values,
            ("fields", "selected_fields", "output_fields", "input_fields"),
        )
        if fields:
            updates["fields"] = "\n".join(fields)
    elif node_type == YanxianNodeType.FIELD_CLASSIFY.value:
        fields = _first_field_list(values, ("target_fields", "output_fields", "fields"))
        if fields:
            updates["target_fields"] = "\n".join(fields)
        if prompt:
            updates["classification_rule"] = prompt
    elif node_type == YanxianNodeType.FIELD_SUMMARY.value:
        source_fields = _first_field_list(
            values, ("source_fields", "input_fields", "fields")
        )
        target_fields = _first_field_list(
            values, ("target_field", "target_fields", "output_fields")
        )
        if source_fields:
            updates["source_fields"] = "\n".join(source_fields)
        if target_fields:
            updates["target_field"] = target_fields[0]
        if prompt:
            updates["summary_rule"] = prompt
    elif node_type == YanxianNodeType.FIELD_TRANSFORM.value:
        field_map = (
            values.get("field_map") or values.get("mappings") or values.get("mapping")
        )
        if field_map is not None:
            updates["field_map"] = _field_value_text(field_map)
    elif node_type == YanxianNodeType.STORAGE.value:
        if values.get("storage_name"):
            updates["storage_name"] = str(values["storage_name"])
        if values.get("storage_path"):
            updates["storage_path"] = str(values["storage_path"])
    elif node_type == YanxianNodeType.TIME_TRIGGER.value:
        if values.get("trigger_mode"):
            updates["trigger_mode"] = str(values["trigger_mode"])
        if values.get("schedule_rule"):
            updates["schedule_rule"] = str(values["schedule_rule"])
        if prompt:
            updates["task_manual"] = prompt
    elif node_type == YanxianNodeType.TABLE_IO.value:
        if values.get("table_name") or values.get("target_table"):
            updates["table_name"] = str(
                values.get("table_name") or values.get("target_table")
            )
        if values.get("operation"):
            updates["operation"] = str(values["operation"])
    elif node_type == YanxianNodeType.FILE_READ.value:
        if values.get("file_path"):
            updates["file_path"] = str(values["file_path"])
        target_fields = _first_field_list(
            values, ("target_field", "output_fields", "fields")
        )
        if target_fields:
            updates["target_field"] = target_fields[0]
    elif node_type in {
        YanxianNodeType.FIELD_COMPARE.value,
        YanxianNodeType.FIELD_SCORE.value,
        YanxianNodeType.FIELD_JUDGE.value,
    }:
        fields = _first_field_list(values, ("source_fields", "input_fields", "fields"))
        if fields:
            updates["source_fields"] = "\n".join(fields)
        if prompt:
            updates["task_rule"] = prompt
    elif node_type == YanxianNodeType.FREE.value and prompt:
        updates["task_rule"] = prompt
    return updates


def _first_text(values: Mapping[str, Any], keys: tuple[str, ...]) -> str:
    for key in keys:
        value = values.get(key)
        if value is not None and str(value).strip():
            return str(value).strip()
    return ""


def _first_field_list(values: Mapping[str, Any], keys: tuple[str, ...]) -> list[str]:
    for key in keys:
        value = values.get(key)
        fields = _field_value_list(value)
        if fields:
            return fields
    return []


def _field_value_list(value: Any) -> list[str]:
    if value is None:
        return []
    if isinstance(value, str):
        raw_items = re.split(r"[\n,;；，]+", value)
    elif isinstance(value, list | tuple | set):
        raw_items = list(value)
    else:
        raw_items = [value]
    result: list[str] = []
    for item in raw_items:
        if isinstance(item, Mapping):
            item_value = item.get("name") or item.get("field") or item.get("field_name")
        else:
            item_value = item
        text = str(item_value).strip()
        if text and text not in result:
            result.append(text)
    return result


def _field_value_text(value: Any) -> str:
    if isinstance(value, Mapping):
        return "\n".join(f"{key} -> {item}" for key, item in value.items())
    if isinstance(value, list | tuple | set):
        lines = []
        for item in value:
            if isinstance(item, Mapping):
                left = item.get("from") or item.get("source") or item.get("old")
                right = item.get("to") or item.get("target") or item.get("new")
                if left and right:
                    lines.append(f"{left} -> {right}")
                else:
                    lines.append(json.dumps(dict(item), ensure_ascii=False))
            else:
                lines.append(str(item))
        return "\n".join(lines)
    return str(value)


def _merge_parameter_values(
    value: Any,
    *,
    node_type: YanxianNodeType,
    updates: Mapping[str, str],
) -> list[dict[str, Any]]:
    if isinstance(value, list) and value:
        parameters = [dict(item) for item in value if isinstance(item, Mapping)]
    else:
        parameters = _default_parameters(node_type)
    for param_id, current_value in updates.items():
        found = False
        for item in parameters:
            if item.get("param_id") != param_id:
                continue
            item["current_value"] = current_value
            found = True
            break
        if not found:
            parameters.append(
                {
                    "param_id": param_id,
                    "name": param_id,
                    "control": "textarea",
                    "current_value": current_value,
                }
            )
    return parameters


def _default_input_ports(node_type: YanxianNodeType) -> list[dict[str, Any]]:
    if node_type in {YanxianNodeType.TIME_TRIGGER, YanxianNodeType.CHAT_BOX}:
        return []
    return [
        {
            "port_id": "input",
            "name": "输入",
            "direction": "input",
            "data_type": "JSON",
            "required": node_type
            not in {YanxianNodeType.TABLE_IO, YanxianNodeType.FILE_READ},
            "allow_multiple": True,
            "description": "从上游节点或表传入的字段集合。",
        }
    ]


def _default_output_ports(node_type: YanxianNodeType) -> list[dict[str, Any]]:
    if node_type in {YanxianNodeType.CHAT_BOX, YanxianNodeType.STORAGE}:
        return []
    if node_type == YanxianNodeType.FIELD_JUDGE:
        return [
            {
                "port_id": "true",
                "name": "通过",
                "direction": "output",
                "data_type": "JSON",
                "allow_multiple": True,
            },
            {
                "port_id": "false",
                "name": "不通过",
                "direction": "output",
                "data_type": "JSON",
                "allow_multiple": True,
            },
            {
                "port_id": "discard",
                "name": "丢弃",
                "direction": "output",
                "data_type": "JSON",
                "allow_multiple": False,
            },
        ]
    if node_type == YanxianNodeType.TABLE_IO:
        data_type = "RecordList"
    else:
        data_type = "JSON"
    return [
        {
            "port_id": "output",
            "name": "输出",
            "direction": "output",
            "data_type": data_type,
            "allow_multiple": True,
            "description": "传递给下游节点或表的字段集合。",
        }
    ]


def _default_parameters(node_type: YanxianNodeType) -> list[dict[str, Any]]:
    if node_type in {YanxianNodeType.FIELD_SELECT, YanxianNodeType.FIELD_FILTER}:
        return [
            {
                "param_id": "fields",
                "name": "字段列表",
                "control": "textarea",
                "required": False,
                "default_value": "",
                "current_value": "",
                "description": "每行一个字段名。筛选节点只传递这些字段；过滤节点排除这些字段。",
            },
        ]
    if node_type == YanxianNodeType.FIELD_CLASSIFY:
        return [
            {
                "param_id": "target_fields",
                "name": "分类字段",
                "control": "textarea",
                "description": "每行一个输出字段，LLM 按描述填入分类结果。",
            },
            {
                "param_id": "classification_rule",
                "name": "分类要求",
                "control": "prompt",
                "description": "描述分类标准、可选值和填写要求。",
            },
        ]
    if node_type == YanxianNodeType.FIELD_SUMMARY:
        return [
            {
                "param_id": "source_fields",
                "name": "来源字段",
                "control": "textarea",
                "description": "需要总结的字段，每行一个。",
            },
            {
                "param_id": "target_field",
                "name": "目标字段",
                "control": "text",
                "description": "总结结果写入的字段。",
            },
            {
                "param_id": "summary_rule",
                "name": "总结要求",
                "control": "prompt",
                "description": "描述总结风格、长度和保留重点。",
            },
        ]
    if node_type == YanxianNodeType.FIELD_TRANSFORM:
        return [
            {
                "param_id": "field_map",
                "name": "字段映射",
                "control": "textarea",
                "description": "一行一个映射，例如 old_field -> new_field。内容不变，只改字段名。",
            }
        ]
    if node_type == YanxianNodeType.STORAGE:
        return [
            {
                "param_id": "storage_name",
                "name": "存储命名",
                "control": "text",
                "description": "文件名前缀。实际文件名为命名加时间。",
            },
            {
                "param_id": "storage_path",
                "name": "存储位置",
                "control": "text",
                "description": "本地存储目录。正式运行前必须由核心管理员确认。",
            },
        ]
    if node_type == YanxianNodeType.TIME_TRIGGER:
        return [
            {
                "param_id": "trigger_mode",
                "name": "触发方式",
                "control": "select",
                "default_value": "interval",
                "current_value": "interval",
                "options": [
                    "interval",
                    "daily",
                    "fixed_date",
                    "weekly",
                    "monthly",
                    "after_first_weekly_journal_of_month",
                    "single",
                ],
                "description": "interval 为间隔，fixed_date 为固定日期，single 为单次触发。",
            },
            {
                "param_id": "schedule_rule",
                "name": "时间规则",
                "control": "prompt",
                "description": "用自然语言或标准规则描述触发时间，例如每周一 12:00。",
            },
            {
                "param_id": "task_manual",
                "name": "自动任务说明",
                "control": "prompt",
                "description": "供确定性任务注册器读取的任务说明，正式注册前必须校验。",
            },
        ]
    if node_type == YanxianNodeType.TABLE_IO:
        return [
            {
                "param_id": "table_name",
                "name": "表名",
                "control": "text",
                "required": False,
                "description": "读取或写入的表声明名称。",
            },
            {
                "param_id": "operation",
                "name": "操作",
                "control": "select",
                "default_value": "read",
                "current_value": "read",
                "options": ["read", "write"],
                "description": "测试阶段只允许受控读写测试表；证据层不可写。",
            },
        ]
    if node_type == YanxianNodeType.FILE_READ:
        return [
            {
                "param_id": "file_path",
                "name": "文件路径",
                "control": "text",
                "description": "需要读取的自定义文件路径。",
            },
            {
                "param_id": "target_field",
                "name": "写入字段",
                "control": "text",
                "description": "文件内容写入的字段名。",
            },
        ]
    if node_type in {
        YanxianNodeType.FIELD_COMPARE,
        YanxianNodeType.FIELD_SCORE,
        YanxianNodeType.FIELD_JUDGE,
    }:
        return [
            {
                "param_id": "source_fields",
                "name": "字段组",
                "control": "textarea",
                "description": "需要处理的字段。比较节点可用空行分隔两个字段组。",
            },
            {
                "param_id": "task_rule",
                "name": "处理要求",
                "control": "prompt",
                "description": "描述比较、评价或判断的标准和输出格式。",
            },
        ]
    if node_type == YanxianNodeType.FREE:
        return [
            {
                "param_id": "task_rule",
                "name": "自由构建要求",
                "control": "prompt",
                "description": "描述这个节点应当如何处理输入并产生输出。",
            }
        ]
    if node_type == YanxianNodeType.TABLE_WRITE:
        return [
            {
                "param_id": "table_name",
                "name": "目标表名",
                "control": "text",
                "required": True,
                "description": "LLM通过北辰中枢标准流程写入的目标表声明名称。",
            },
            {
                "param_id": "operation",
                "name": "操作",
                "control": "select",
                "default_value": "write",
                "current_value": "write",
                "options": ["write"],
                "description": "LLM通过北辰中枢标准流程向目标表写入记录。",
            },
        ]
    if node_type == YanxianNodeType.TABLE_READ:
        return [
            {
                "param_id": "table_name",
                "name": "源表名",
                "control": "text",
                "required": True,
                "description": "LLM通过北辰中枢标准流程读取的源表声明名称。",
            },
            {
                "param_id": "operation",
                "name": "操作",
                "control": "select",
                "default_value": "read",
                "current_value": "read",
                "options": ["read"],
                "description": "LLM通过北辰中枢标准流程从源表读取记录。",
            },
        ]
    if node_type == YanxianNodeType.LLM_ANALYSIS:
        return [
            {
                "param_id": "task_rule",
                "name": "分析要求",
                "control": "prompt",
                "description": "描述LLM应如何分析输入数据，不直接写入表。",
            },
        ]
    if node_type == YanxianNodeType.MEMORY_QUERY:
        return [
            {
                "param_id": "query_rule",
                "name": "查询要求",
                "control": "prompt",
                "description": "描述LLM应如何查询短时记忆或长期记忆。",
            },
        ]
    if node_type == YanxianNodeType.TOOL_CALL:
        return [
            {
                "param_id": "tool_name",
                "name": "工具名称",
                "control": "text",
                "description": "LLM通过北辰中枢标准流程调用的工具名称。",
            },
            {
                "param_id": "tool_params",
                "name": "工具参数",
                "control": "textarea",
                "description": "LLM调用工具时传递的参数。",
            },
        ]
    return []


def _default_node_manual(node_type: YanxianNodeType) -> str:
    return (
        f"{NODE_CATALOG.get(node_type, {}).get('name', node_type.value)}模板。"
        "节点只能处理自己的输入、参数、提示词和输出；除非用户明确要求，"
        "不得修改其他节点、表、连线或短时记忆。"
    )


def _default_node_code_text(node_type: YanxianNodeType) -> str:
    templates = {
        YanxianNodeType.FIELD_SELECT: (
            "输入：Record/JSON 字段集合。\n"
            "处理：只保留参数 fields 中列出的字段。\n"
            "输出：保留后的字段集合；字段缺失时留空并记录到测试输出。"
        ),
        YanxianNodeType.FIELD_FILTER: (
            "输入：Record/JSON 字段集合。\n"
            "处理：排除参数 fields 中列出的字段。\n"
            "输出：剩余字段集合；不改变字段内容。"
        ),
        YanxianNodeType.FIELD_TRANSFORM: (
            "输入：Record/JSON 字段集合。\n"
            "处理：按 field_map 一对一改字段名，不改字段值。\n"
            "输出：字段名规范化后的记录。"
        ),
        YanxianNodeType.STORAGE: (
            "输入：Record/JSON 字段集合。\n"
            "处理：按 storage_path 与 storage_name 生成本地文件名。\n"
            "输出：终端节点；正式运行前必须确认写入路径和权限。"
        ),
        YanxianNodeType.TIME_TRIGGER: (
            "输入：无。\n"
            "处理：根据 trigger_mode 与 schedule_rule 生成自动化任务草案。\n"
            "输出：触发参数；正式注册必须由核心管理员确认。"
        ),
        YanxianNodeType.TABLE_IO: (
            "输入：RecordList 或查询参数。\n"
            "处理：通过表声明读写表，不直接操作底层数据库。\n"
            "输出：读取结果或写入草案；证据层只允许自动化或用户专用工具写入。"
        ),
        YanxianNodeType.FILE_READ: (
            "输入：文件路径参数。\n"
            "处理：读取文件并写入 target_field；大文件应分片或只读摘要。\n"
            "输出：包含 target_field 的记录。"
        ),
        YanxianNodeType.FIELD_CLASSIFY: (
            "输入：Record/JSON 字段集合。\n"
            "处理：根据 target_fields 和 classification_rule 填写分类字段。\n"
            "输出：原记录加分类字段。"
        ),
        YanxianNodeType.FIELD_SUMMARY: (
            "输入：Record/JSON 字段集合。\n"
            "处理：只总结 source_fields 到 target_field。\n"
            "输出：原记录加总结字段；禁止改写未声明字段。"
        ),
        YanxianNodeType.FIELD_COMPARE: (
            "输入：两个字段组。\n"
            "处理：按 task_rule 比较相同、差异、冲突和置信度。\n"
            "输出：比较结果字段。"
        ),
        YanxianNodeType.FIELD_SCORE: (
            "输入：一个或多个字段。\n"
            "处理：按 task_rule 评分并说明依据。\n"
            "输出：score 与 reason。"
        ),
        YanxianNodeType.FIELD_JUDGE: (
            "输入：一个或多个字段。\n"
            "处理：按 task_rule 判断通过、分流或丢弃。\n"
            "输出：true/false/discard 三类端口。"
        ),
        YanxianNodeType.FREE: (
            "输入：任意 Record/JSON。\n"
            "处理：由用户自然语言要求决定，但必须声明输入、输出、失败策略。\n"
            "输出：由构建结果定义。"
        ),
    }
    return templates.get(node_type, "")


def _default_node_prompt(node_type: YanxianNodeType) -> str:
    if node_type in {
        YanxianNodeType.FIELD_CLASSIFY,
        YanxianNodeType.FIELD_SUMMARY,
        YanxianNodeType.FIELD_COMPARE,
        YanxianNodeType.FIELD_SCORE,
        YanxianNodeType.FIELD_JUDGE,
        YanxianNodeType.FREE,
    }:
        return (
            "仅处理当前节点输入。严格按参数中的字段和规则输出；"
            "不得修改节点外对象，不得改写证据层短时记忆。"
        )
    return ""


def _stable_xsy_id(prefix: str, key: str) -> str:
    digest = hashlib.sha256(key.encode("utf-8")).hexdigest()[:32]
    return f"{prefix}_{digest}"


def _xingshi_design_package(graph: YanxianPublishedGraph) -> dict[str, str]:
    manifest = {
        "package_kind": "xingshi_graph_design",
        "graph_id": graph.graph_id,
        "title": graph.title,
        "version": graph.version,
        "graph_hash": graph.graph_hash,
        "contains_personal_data": False,
        "excluded_content": [
            "records",
            "memory_entries",
            "notebook_records",
            "notebook_revision_events",
            "prompt_snapshots",
            "trace_logs",
        ],
    }
    design = {
        "graph": graph.model_dump(mode="json"),
        "table_policy": "declarations_not_included_create_locally",
        "data_policy": "no_records_or_memory_exported",
    }
    return {
        "manifest.json": json.dumps(
            manifest,
            ensure_ascii=False,
            indent=2,
            sort_keys=True,
        )
        + "\n",
        "design.json": json.dumps(
            design,
            ensure_ascii=False,
            indent=2,
            sort_keys=True,
        )
        + "\n",
        "README.md": (
            f"# {graph.title}\n\n"
            "This ZIP contains an Xingshi graph design only. It does not "
            "include memory files, table records, prompt snapshots, traces, "
            "or user data. Import tools must create local tables separately.\n"
        ),
    }


def _safe_package_name(value: str) -> str:
    normalized = re.sub(r"[^A-Za-z0-9_.-]+", "_", value).strip("._")
    return normalized or "xingshi_graph_design"


def _next_available_path(path: Path) -> Path:
    if not path.exists():
        return path
    suffix = path.suffix
    stem = path.stem if suffix else path.name
    for index in range(1, 10_000):
        candidate = path.with_name(f"{stem}({index}){suffix}")
        if not candidate.exists():
            return candidate
    raise HubRuntimeError(
        HUB_XINGSHI_DESIGN_WORKSPACE_INVALID,
        "A unique Xingshi design package path could not be selected.",
    )


def _draft_has_builtin_design(draft: YanxianGraphDraft, design_id: str) -> bool:
    return any(node.metadata.get("builtin_design") == design_id for node in draft.nodes)


def _current_formal_bindings() -> dict[str, dict[str, str | None]]:
    # Keep the published canvas and the executable binding contract on one source.
    from .formal_analysis import (
        XINGSHI_FORMAL_DEFAULT_DESIGN_ID as analysis_design_id,
        XINGSHI_FORMAL_DEFAULT_NODE_BINDINGS,
    )

    if analysis_design_id != XINGSHI_FORMAL_DEFAULT_DESIGN_ID:
        raise RuntimeError("xingshi formal design identity drift")
    return XINGSHI_FORMAL_DEFAULT_NODE_BINDINGS


def _current_formal_node_specs() -> dict[str, tuple[str, str]]:
    return {
        "daily_event_trigger": (
            "每日事件调度",
            "每日 00:05 到期，由协调器按固定次序和静默窗口启动事件整理。",
        ),
        "daily_event_source_group": (
            "每日事件来源冻结",
            "冻结截止点并读取 M01 已直写的正式记忆；系统日志不进入人格记忆。",
        ),
        "daily_event_write": (
            "每日事件写入",
            "一个完整北辰长程任务自主阅读、查询、暂存并形成事件或无改动结果。",
        ),
        "daily_cognition_trigger": (
            "每日认知与临时知识调度",
            "每日 00:05 到期，在每日事件完成后启动认知与临时知识整理。",
        ),
        "daily_cognition_source_group": (
            "每日认知来源冻结",
            "固定本任务完整正式记忆来源；不预分类、不生成语义候选或查询计划。",
        ),
        "daily_cognition_write": (
            "每日认知与临时知识写入",
            "一个完整北辰长程任务自主阅读、查询、暂存、复查并结束认知与临时知识整理。",
        ),
        "daily_relationship_trigger": (
            "每日关系与社会组织调度",
            "每日 00:05 到期，在前两项每日整理完成后启动。",
        ),
        "daily_relationship_source_group": (
            "每日关系来源冻结",
            "固定本任务完整正式记忆来源；不预枚举人物、关系或组织候选。",
        ),
        "daily_relationship_write": (
            "每日关系与社会组织写入",
            "一个完整北辰长程任务谨慎整理人物、定向关系、组织和已确认成员。",
        ),
        "weekly_archive_trigger": (
            "周整理调度",
            "每周一 00:10 到期；协调器按全局次序串行调度，但数据来源不依赖每日三链。",
        ),
        "weekly_source_group": (
            "周记来源冻结",
            "按本链独立水位冻结并读取本周全部正式记忆，不读取任何每日整理结果表。",
        ),
        "weekly_journal_write": (
            "周记写入",
            "一个完整北辰长程任务自主使用本周正式记忆并写入周记。",
        ),
        "monthly_journal_trigger": (
            "月记调度",
            "每月一日 00:20 到期，并等待同截止点更早次序任务完成。",
        ),
        "monthly_journal_write": (
            "月记写入",
            "一个完整北辰长程任务阅读目标月周记并按需回看上一月记后写入月记。",
        ),
        "yearly_journal_trigger": (
            "年记调度",
            "每年一月一日 00:30 到期，并等待同截止点更早次序任务完成。",
        ),
        "yearly_journal_write": (
            "年记写入",
            "一个完整北辰长程任务形成归属今年的年记，回顾去年并展望今年。",
        ),
        "monthly_backup_trigger": (
            "月度增量备份调度",
            "每月二日 02:00 到期，只在正式整理链没有写任务时启动。",
        ),
        "monthly_backup_execute": (
            "PostgreSQL 与 Notebook 备份屏障",
            "分别取得 PostgreSQL 增量备份与 Notebook 增量备份回执；两者均验证后完成。",
        ),
    }


def _current_formal_task_prompt(node_id: str) -> str:
    from .formal_task_guidance import (
        FORMAL_JOURNAL_GUIDANCE,
        FORMAL_TASK_COMMON_GUIDANCE,
    )

    goal = _current_formal_task_goal(node_id)
    if not goal:
        return ""
    prompt = FORMAL_TASK_COMMON_GUIDANCE + "\n\n本次目标：" + goal
    if node_id in {"weekly_journal_write", "monthly_journal_write", "yearly_journal_write"}:
        prompt += "\n\n" + FORMAL_JOURNAL_GUIDANCE
    return prompt


def _current_formal_task_goal(node_id: str) -> str:
    from .formal_task_guidance import formal_task_goal

    kind = {
        "daily_event_write": "daily_event",
        "daily_cognition_write": "daily_cognition_and_temporary_knowledge",
        "daily_relationship_write": "daily_relationship_and_organization",
        "weekly_journal_write": "weekly_journal",
        "monthly_journal_write": "monthly_journal",
        "yearly_journal_write": "yearly_journal",
    }.get(node_id)
    return formal_task_goal(kind) if kind is not None else ""


def _current_formal_node(node_id: str, index: int) -> YanxianNode:
    binding = _current_formal_bindings()[node_id]
    title, description = _current_formal_node_specs()[node_id]
    operation = str(binding["operation"])
    executor = str(binding["executor"])
    is_trigger = node_id.endswith("_trigger")
    is_source = node_id.endswith("_source_group")
    is_host_tool = executor == "desktop_host" and not is_trigger
    node_type = (
        YanxianNodeType.TIME_TRIGGER
        if is_trigger
        else YanxianNodeType.TABLE_READ
        if is_source
        else YanxianNodeType.TOOL_CALL
        if is_host_tool
        else YanxianNodeType.LLM_ANALYSIS
    )
    schedule = {
        "daily_event_trigger": "daily 00:05 Asia/Hong_Kong",
        "daily_cognition_trigger": "daily 00:05 Asia/Hong_Kong",
        "daily_relationship_trigger": "daily 00:05 Asia/Hong_Kong",
        "weekly_archive_trigger": "monday 00:10 Asia/Hong_Kong",
        "monthly_journal_trigger": "day-1 00:20 Asia/Hong_Kong",
        "yearly_journal_trigger": "january-1 00:30 Asia/Hong_Kong",
        "monthly_backup_trigger": "day-2 02:00 Asia/Hong_Kong",
    }.get(node_id)
    order = {
        "daily_event_trigger": 1,
        "daily_cognition_trigger": 2,
        "daily_relationship_trigger": 3,
        "weekly_archive_trigger": 4,
        "monthly_journal_trigger": 5,
        "yearly_journal_trigger": 6,
        "monthly_backup_trigger": 7,
    }.get(node_id)
    metadata: dict[str, Any] = {
        "builtin_design": XINGSHI_FORMAL_DEFAULT_DESIGN_ID,
        "builtin_version": CURRENT_FORMAL_GRAPH_CONTRACT_VERSION,
        "runtime_executor": executor,
        "runtime_operation": operation,
        "runtime_step_kind": binding["step_kind"],
        "completion_marker_rule": "advance_only_after_durable_success_receipt",
        "resume_rule": "oldest_incomplete_period_first",
    }
    if schedule is not None:
        metadata.update(
            {
                "schedule": schedule,
                "organizer_order": order,
                "quiet_period_seconds": (
                    0 if node_id == "monthly_backup_trigger" else 900
                ),
                "single_writer": True,
                "user_activity_resets_quiet_period": (
                    node_id != "monthly_backup_trigger"
                ),
                "automatic_processing_gate": (
                    "xingshi_automatic_processing_enabled"
                ),
                "automatic_processing_default": False,
                "manual_run_bypasses_automatic_gate": True,
            }
        )
    if is_source:
        metadata.update(
            {
                "source": "formal_memory_records",
                "formal_memory_origin": "m01_experience_journal_direct_ingestion",
                "formal_memory_table": "formal_memory_records",
                "m01_system_log_inserted_count": 0,
                "system_log_boundary": (
                    "independent_runtime_trace_lease_retry_telemetry_only"
                ),
                "whole_records_only": True,
                "independent_watermark": True,
            }
        )
    if node_id == "weekly_source_group":
        metadata.update(
            {
                "source_tables": ["formal_memory_records"],
                "excluded_source_tables": [
                    "event_records",
                    "cognition_records",
                    "temporary_knowledge_records",
                    "relationship_records",
                    "social_organizations",
                    "social_organization_memberships",
                ],
                "coverage": "weekly_chain_own_formal_memory_interval",
                "requires_all_organizer_writes_idle": True,
                "formal_memory_read_freeze": True,
                "unfreeze_after_snapshot": True,
            }
        )
    target_tables = {
        "daily_event_write": ["event_records"],
        "daily_cognition_write": [
            "cognition_records",
            "temporary_knowledge_records",
        ],
        "daily_relationship_write": [
            "relationship_records",
            "social_organizations",
            "social_organization_memberships",
        ],
        "weekly_journal_write": ["weekly_journals"],
        "monthly_journal_write": ["monthly_journals"],
        "yearly_journal_write": ["yearly_journals"],
    }.get(node_id)
    if target_tables is not None:
        metadata.update(
            {
                "target_tables": target_tables,
                "agent_runner": "AgentRunner",
                "model_task": True,
                "model_task_cardinality": "one_per_write_chain",
                "task_boundary": "one_beichen_logical_thread_one_long_running_task",
                "semantic_planning_owner": "beichen",
                "source_read_strategy_owner": "beichen",
                "business_query_strategy_owner": "beichen",
                "staging_strategy_owner": "beichen",
                "final_review_owner": "beichen",
                "framework_duties": [
                    "freeze_initial_source",
                    "limit_task_tool_catalog",
                    "persist_logical_thread_and_ledger",
                    "validate_structural_contract",
                    "commit_atomically_after_finish",
                    "advance_receipts_and_watermark_after_commit",
                    "rebuild_deterministic_mappings",
                ],
                "visible_tool_classes": [
                    "formal_frozen_source_read",
                    "formal_task_stage",
                    "formal_task_review",
                    "formal_task_finish",
                    "notebook_ledger",
                    "task_relevant_business_read_only",
                ],
                "excluded_tools": ["xingshi_mutate_business"],
                "task_input_contract": (
                    "frozen_source_plus_fillable_table_forms_with_fields_existing_rows_"
                    "business_ids_and_allowed_operations"
                ),
                "business_output_contract": "tool_calls_only_no_final_response_json",
                "field_constraints_owner": "task_bound_table_form_tools",
                "ledger_policy": "autonomous_task_bound_working_memory",
                "host_semantic_candidates": False,
                "host_model_subtasks": False,
            }
        )
    if node_id in {
        "daily_event_source_group",
        "daily_cognition_source_group",
        "daily_relationship_source_group",
    }:
        metadata.update(
            {
                "source_tables": ["formal_memory_records"],
                "watermark_scope": node_id.removesuffix("_source_group"),
            }
        )
    if node_id == "monthly_journal_write":
        metadata.update(
            {
                "direct_source_tables": ["weekly_journals"],
                "coverage_watermark_source": "weekly_journals",
                "prior_monthly_journal_use": "plan_continuity_only",
            }
        )
    if node_id == "daily_cognition_write":
        metadata["visible_tool_classes"].extend(
            [
                "formal_reflection_form_read",
                "formal_reflection_form_stage",
            ]
        )
        metadata["reflection_contract"] = {
            "scope": "same_daily_cognition_long_task",
            "input": (
                "host_prepared_due_evidence_and_current_reference_form"
            ),
            "no_independent_model_run": True,
            "allowed_business_scope": "self_reflection_reference_only",
            "governance": "fixed_typed_9_10_proposal_only",
            "finish": (
                "when_due_require_structurally_valid_handling_including_no_change;"
                "when_not_due_or_empty_require_no_reflection_action"
            ),
            "forbidden_generic_tools": [
                "notebook_active_note_set",
                "notebook_active_note_clear",
                "beichen_governance_proposal_design",
            ],
        }
    if node_id == "yearly_journal_write":
        metadata.update(
            {
                "direct_source_tables": ["monthly_journals"],
                "coverage_watermark_source": "monthly_journals",
                "excluded_source_tables": [
                    "formal_memory_records",
                    "weekly_journals",
                    "yearly_journals",
                ],
            }
        )
    if node_id == "monthly_backup_execute":
        metadata.update(
            {
                "backup_mode": "verified_anchor_then_append_only_delta",
                "postgresql_receipt_required": True,
                "notebook_receipt_required": True,
                "completion_barrier": "both_receipts_verified",
                "restore_chain_required": True,
            }
        )
    prompt = (
        _current_formal_task_prompt(node_id)
        if executor == "beichen_standard_flow"
        else ""
    )
    code_lines = [
        f"executor = {executor}",
        f"operation = {operation}",
        "commit = desktop_host_atomic_transaction",
        "completion = durable_receipt_then_period_marker",
    ]
    if executor == "beichen_standard_flow":
        code_lines.extend(
            [
                "agent_runner = AgentRunner",
                "task_boundary = one_beichen_logical_thread_one_long_running_task",
                "semantic_planning = beichen_owned",
                "source_read_and_staging = beichen_tool_calls",
                "host_model_subtasks = prohibited",
            ]
        )
    if node_id == "monthly_backup_execute":
        code_lines.extend(
            [
                "postgresql_backup = verified_incremental_chain",
                "notebook_backup = verified_incremental_chain",
                "barrier = postgresql_receipt && notebook_receipt",
            ]
        )
    return YanxianNode(
        node_id=node_id,
        node_type=node_type,
        title=title,
        description=description,
        code_text="\n".join(code_lines),
        prompt_template=prompt,
        input_ports=_default_input_ports(node_type),
        output_ports=_default_output_ports(node_type),
        failure_policy="stop_without_advancing_period_marker",
        manual=(
            "This node is runtime-owned. Its executor, operation, step kind, "
            "and completion rule must match the host binding."
        ),
        position={"x": 100 + (index % 7) * 300, "y": 120 + (index // 7) * 230},
        metadata=metadata,
    )


def _current_formal_edges() -> list[YanxianEdge]:
    bindings = _current_formal_bindings()
    available_nodes = set(bindings)

    def node_available(node_id: str) -> bool:
        return node_id in available_nodes

    chains = [
        ("daily_event_trigger", "daily_event_source_group"),
        ("daily_event_source_group", "daily_event_write"),
        ("daily_cognition_trigger", "daily_cognition_source_group"),
        ("daily_cognition_source_group", "daily_cognition_write"),
        ("daily_relationship_trigger", "daily_relationship_source_group"),
        ("daily_relationship_source_group", "daily_relationship_write"),
        ("weekly_archive_trigger", "weekly_source_group"),
        ("weekly_source_group", "weekly_journal_write"),
        ("monthly_journal_trigger", "monthly_journal_write"),
        ("yearly_journal_trigger", "yearly_journal_write"),
        ("monthly_backup_trigger", "monthly_backup_execute"),
    ]
    transitions = [
        YanxianEdge(
            edge_id=_stable_xsy_id("xedge", f"current:{source}:{target}"),
            from_node=source,
            from_port="output",
            to_node=target,
            to_port="input",
            data_type=YanxianPortDataType.JSON,
            label="verified runtime transition",
            build_status="built",
            build_prompt="Built-in runtime transition; immutable after approval.",
            build_cache="binding-contract-v4",
            built_at=_CURRENT_FORMAL_BUILTIN_TIME,
        )
        for source, target in chains
        if node_available(source) and node_available(target)
    ]
    source_groups = {
        "daily_event_write": "daily_event_source_group",
        "daily_cognition_write": "daily_cognition_source_group",
        "daily_relationship_write": "daily_relationship_source_group",
        "weekly_journal_write": "weekly_source_group",
    }
    direct_sources = {
        "daily_event_write": "table:formal_memory_records",
        "daily_cognition_write": "table:formal_memory_records",
        "daily_relationship_write": "table:formal_memory_records",
        "weekly_journal_write": "table:formal_memory_records",
        "monthly_journal_write": "table:weekly_journals",
        "yearly_journal_write": "table:monthly_journals",
    }
    target_tables = {
        "daily_event_write": ("event_records",),
        "daily_cognition_write": (
            "cognition_records",
            "temporary_knowledge_records",
        ),
        "daily_relationship_write": (
            "relationship_records",
            "social_organizations",
            "social_organization_memberships",
        ),
        "weekly_journal_write": ("weekly_journals",),
        "monthly_journal_write": ("monthly_journals",),
        "yearly_journal_write": ("yearly_journals",),
    }
    lineage: list[tuple[str, str, str]] = []
    for write_node in CURRENT_FORMAL_WRITE_NODE_IDS:
        if not node_available(write_node):
            continue
        source_node = source_groups.get(write_node)
        if source_node is not None and node_available(source_node):
            lineage.append(
                (direct_sources[write_node], source_node, "direct source")
            )
        else:
            lineage.append(
                (direct_sources[write_node], write_node, "direct source")
            )
        lineage.extend(
            (write_node, f"table:{table_name}", "atomic target")
            for table_name in target_tables[write_node]
        )
    lineage_edges = [
        YanxianEdge(
            edge_id=_stable_xsy_id("xedge", f"current:{source}:{target}"),
            from_node=source,
            from_port="output",
            to_node=target,
            to_port="input",
            data_type=YanxianPortDataType.RECORD_LIST,
            label=label,
            allow_multicast=source
            in {
                "table:formal_memory_records",
                "daily_cognition_write",
                "daily_relationship_write",
            },
            build_status="built",
            build_prompt="Authoritative table lineage; no second execution path.",
            build_cache="binding-contract-v4",
            built_at=_CURRENT_FORMAL_BUILTIN_TIME,
        )
        for source, target, label in lineage
    ]
    return [*transitions, *lineage_edges]


def _current_formal_draft() -> YanxianGraphDraft:
    nodes = [
        _current_formal_node(node_id, index)
        for index, node_id in enumerate(_current_formal_bindings())
    ]
    edges = _current_formal_edges()
    node_ids = [node.node_id for node in nodes]
    edge_ids = [edge.edge_id for edge in edges]
    annotations = [
        YanxianAnnotationBox(
            annotation_id=_stable_xsy_id("xanno", "current:m01-direct-ingestion"),
            title="M01 直接接入边界",
            text=(
                "M01 十类合法记录均已是北辰实际可见经历，确定性接入器全部直接写入"
                "正式记忆。纯系统 trace、lease、retry 与 telemetry 从不进入 M01，"
                "由模块一运行证据服务负责；上下文组装不经过中间表。"
            ),
            position={"x": 100, "y": 1100},
            size={"width": 920, "height": 120},
            border_color="#0f766e",
            included_nodes=[
                node_id
                for node_id in (
                    "daily_event_source_group",
                    "daily_cognition_source_group",
                    "daily_relationship_source_group",
                    "weekly_source_group",
                    *CURRENT_FORMAL_WRITE_NODE_IDS,
                )
                if node_id in node_ids
            ],
            included_tables=["formal_memory_records"],
        ),
        YanxianAnnotationBox(
            annotation_id=_stable_xsy_id("xanno", "current:organizer-order"),
            title="整理协调与补写",
            text=(
                "同一截止点严格按每日事件、每日认知与临时知识、每日关系与社会组织、"
                "周记、月记、年记的次序串行运行。只有与北辰发生的直接交互才重置"
                "十五分钟；群消息等未触发直接交互的背景信息不重置。"
                "失败不推进完成标记，补写始终从最早缺口开始。次序不是数据依赖："
                "每日三链和周记链各自维护水位。"
            ),
            position={"x": 1050, "y": 1100},
            size={"width": 920, "height": 120},
            border_color="#b45309",
            included_nodes=[
                node_id for node_id in node_ids if node_id.endswith("_trigger")
            ],
        ),
        YanxianAnnotationBox(
            annotation_id=_stable_xsy_id("xanno", "current:storage-backup"),
            title="存储、分区与备份屏障",
            text=(
                "正式数据使用 PostgreSQL 固定逻辑父表和自动时间分区。月度备份先建立"
                "验证锚点，之后只追加新变化；必须同时验证 PostgreSQL 与 Notebook"
                " 回执，任一失败都不得完成任务。"
            ),
            position={"x": 100, "y": 1250},
            size={"width": 1870, "height": 120},
            border_color="#3157d5",
            included_nodes=[
                node_id
                for node_id in ("monthly_backup_trigger", "monthly_backup_execute")
                if node_id in node_ids
            ],
            included_tables=["backup_receipts"],
        ),
        YanxianAnnotationBox(
            annotation_id=_stable_xsy_id("xanno", "current:six-write-chains"),
            title="六条独立整理链",
            text=(
                "事件链：正式记忆到事件；认知链：正式记忆到认知与临时知识；社会链："
                "正式记忆到人物关系、组织与成员；日记链：正式记忆到周记，再由周记到"
                "月记、月记到年记。月记仅以周记计算覆盖水位，上一月记只用于计划连续性；"
                "年记仅以月记为直接来源。六个 write 节点各代表一个完整北辰长程任务，"
                "由 AgentRunner 启动一个模型任务；阅读、查询、暂存与复查都是同一任务内"
                "自主工具调用，不是宿主拆分的模型步骤。"
            ),
            position={"x": 100, "y": 1400},
            size={"width": 1870, "height": 140},
            border_color="#7c3aed",
            included_nodes=[
                node_id
                for node_id in [
                    *CURRENT_FORMAL_WRITE_NODE_IDS,
                    "daily_event_source_group",
                    "daily_cognition_source_group",
                    "daily_relationship_source_group",
                    "weekly_source_group",
                ]
                if node_id in node_ids
            ],
            included_tables=[
                "formal_memory_records",
                "event_records",
                "cognition_records",
                "temporary_knowledge_records",
                "relationship_records",
                "social_organizations",
                "social_organization_memberships",
                "weekly_journals",
                "monthly_journals",
                "yearly_journals",
            ],
        ),
        YanxianAnnotationBox(
            annotation_id=_stable_xsy_id("xanno", "current:automatic-gate"),
            title="星识云图自动化整理开关",
            text=(
                "开关默认关闭，只阻止自动整理计划生成与领取；关闭时仍可要求北辰中枢"
                "手动整理。正式记忆接入、查询、修复、手动运行以及初始化核心管理员写入"
                "均不受开关影响。关闭时暂停未开始的自动计划，运行中的任务不被强制取消。"
            ),
            position={"x": 100, "y": 1560},
            size={"width": 1870, "height": 120},
            border_color="#be123c",
            included_nodes=[
                node_id for node_id in node_ids if node_id.endswith("_trigger")
            ],
            included_tables=["formal_settings"],
        ),
    ]
    view = YanxianViewGroup(
        view_id=_stable_xsy_id("xview", "current:formal-runtime"),
        name="模块二当前正式运行图",
        description=(
            "唯一获得运行绑定的内置图；节点集合与主机 binding contract 完全一致。"
        ),
        included_tables=[table.table_name for table in _current_formal_tables()],
        included_documents=[_current_formal_manual().doc_id],
        included_nodes=node_ids,
        included_edges=edge_ids,
        canvas_position={"x": 40, "y": 40},
        size={"width": 1980, "height": 1720},
        color="#3157d5",
        user_notes="The canvas exposes only the six current runtime write chains.",
    )
    return YanxianGraphDraft(
        draft_id=_stable_xsy_id("xgraph", XINGSHI_FORMAL_DEFAULT_DESIGN_ID),
        title="模块二当前正式运行图",
        purpose=(
            "M01 直接接入、六条各自独立的北辰长程整理链及 PostgreSQL 与 Notebook "
            "月度增量备份的已发布运行架构。"
        ),
        revision=CURRENT_FORMAL_GRAPH_CONTRACT_VERSION,
        nodes=nodes,
        edges=edges,
        annotations=annotations,
        view_groups=[view],
        max_loop_count=8,
        notes=(
            "Runtime-owned canonical draft. Direct edits do not execute; only an "
            "approved immutable JSON replacement may produce a new published hash."
        ),
        created_at=_CURRENT_FORMAL_BUILTIN_TIME,
        updated_at=_CURRENT_FORMAL_BUILTIN_TIME,
    )


def _current_formal_published_graph(
    draft: YanxianGraphDraft,
) -> YanxianPublishedGraph:
    snapshot = draft.model_copy(update={"status": YanxianGraphStatus.PUBLISHED})
    return YanxianPublishedGraph(
        graph_id=_stable_xsy_id("xpub", XINGSHI_FORMAL_DEFAULT_DESIGN_ID),
        source_draft_id=draft.draft_id,
        title=draft.title,
        version=CURRENT_FORMAL_GRAPH_CONTRACT_VERSION,
        enabled=True,
        trigger_conditions=["formal_organizer_due_and_quiet"],
        graph_hash=xsy_canonical_hash(snapshot.model_dump(mode="json")),
        draft_snapshot=snapshot,
        published_at=_CURRENT_FORMAL_BUILTIN_TIME,
    )


_FORMAL_V4_PRIOR_TASK_COMMON = (
    "这是一次需要连续执行多个步骤的星识正式整理短期任务。AgentRunner 只为这一条整理链启动一个"
    "模型任务。框架已经冻结并提供本次任务允许使用的初始来源、目标表单视图和成体系"
    "工具。请在同一个逻辑工作线程、同一个北辰任务内完成本次整理。直接用 "
    "xsy_ledger_write 写入本任务；研究取得关键进展、阶段变化或结果变化时仍用该工具按需更新。"
    "账本只管理本次正在执行的工作，不承载长期规划。如何安排具体阅读、"
    "查询、重读和填写仍由你自行决定。被直接对话打断"
    "后仍在这个任务中接续。当前模型会话可能带有普通对话或先前任务的工作上下文；"
    "它可以帮助理解任务，但不自动成为本次整理的记忆事实，也不能凭残留印象直接填表。"
    "需要使用其中线索时，应主动通过星识只读查询回到记忆库核对具体记录。冻结初始来源"
    "与本任务工具实际返回的记忆或业务记录可以作为填写依据；同一整理任务已经取得的"
    "工具结果在被打断后继续有效，无需屏蔽上下文本身。来源不清或新旧内容矛盾时应谨慎，"
    "不能把推测写成明确事实。\n\n"
    "可参考已经成功链路的工作方法：先通读来源，形成值得处理的线索后再按需复读或"
    "查询旧表，依据表单中的必填/选填说明填写，遇到矛盾先核对，填写后查看草案。"
    "这是建议而不是宿主检查表；你可以按实际内容调整顺序、合并阶段或省略无必要动作。\n\n"
    "表单和工具会呈现可处理的业务字段、现存业务条目与可用操作。请直接在任务内"
    "填写或撤回草案，不要只在最终答复中描述整理结果。填写后先查看并修正整体草案，"
    "再按任务账末尾由系统固定提供的必要收尾步骤复查和总结；发现截断、不完整或尚未"
    "完成时，按需更新任务账并继续。确认完整后调用正式结束工具；结束成功后，只有存在"
    "尚未记入的新增结果时才按需更新，不要为了重复声明完成增加一轮 write，再按动态收尾要求"
    "清空账本。清理成功后的下一轮"
    "只自然报告业务结果，不出现工具名、来源别名或内部 ID、记账和提交机制，也不说明覆盖缺口、材料状态"
    "或未来扩展与回填。没有"
    "业务改动也是合法结果，但不能把未完成冒充完成。\n\n"
)
_FORMAL_V4_PRIOR_YEARLY_GOAL = (
    "本次目标：按月份顺序完整阅读目标年的月记，写出有依据的年度回顾、新年感想、"
    "祝福或宽泛心愿。不要强制制定年度计划。月记是年度结构主线；必要时可以主动"
    "查询周记、正式记忆、前一年记或其他星识业务记录，核对线索并补充有依据的内容，"
    "但要保留层级、来源和不确定性边界，不让普通上文或未核对印象代替记忆库研究。"
    "建议逐月体会变化、必要时复读关键月份、写完后整体回看；"
    "具体方法可自由调整。本期年记是任务的必需产物，必须填写一条对应期间的年记，"
    "不能以空草案结束。"
)
_FORMAL_V4_PRIOR_TASK_GOALS = {
    "daily_event_write": (
        "本次目标：整理每日事件表。事件是值得以后快速回想的重要经历索引，不是对话"
        "流水账；测试、问候、链路检查和普通问答通常无需登记。由你判断是否新建或"
        "修订事件；条目的摘要和精确来源引用是最小核心，备注与重要性评分按需填写。"
        "建议通读后先辨认"
        "值得记录的经历，必要时复读相邻来源并查询相近旧事件，填写后再看整体草案；"
        "这些只是可调整的方法建议。"
    ),
    "daily_cognition_write": (
        "本次目标：在同一个任务中整理认知与临时知识。建议先完整理解经历，再判断它属于"
        "可修正的认识，还是仅按序追加的知识性材料。形成或修改认知时，先把候选写入"
        "临时认知工作台，并为它分别填写同义、近义、反义或反向检索词以及检索标签；"
        "标签宜使用较宽的主题、领域或方法线索，不只重复候选原句，以补充其他三路措辞过于具体的召回盲区。"
        "工具会分别执行四路检索，按认知 ID 聚合去重但保留命中通道，并附回完整旧认知"
        "和业务 ID。请从第一条候选开始联合审查新旧内容，必要时修改检索词并刷新结果，"
        "也可自主使用任务内相关认知查询复查，"
        "再决定新增、改写、合并、拆分、调整、退役或保持不变，目标是形成尽量统一且不"
        "自相矛盾的当前认知，而不是默认用新内容取代旧内容。临时候选可以最终 no_change，"
        "不要求全部写入正式表。顺序和次数仍可自由调整。临时知识不自动"
        "迁移、合并或规划去向。本次任务范围还包含输入表单中"
        "显示的到期自我反思；你可自行安排何时处理，使用专用表单记录处理结果，"
        "需要长期调整时提交治理申请。"
    ),
    "daily_relationship_write": (
        "本次目标：只在来源出现明确且有持续意义的人物、关系或组织变化时整理社会"
        "关系。关系表达统一理解为数学元变量 `A --[R]--> B`：A 是当前记录主体，B 是"
        "关系对象，R 是有来源支持的单向关系；这只是格式示例，不是任何真实姓名或"
        "关系事实。准入门槛应高，尽可能少建档、少改动；发现矛盾、指代不清或可疑"
        "推断时先重读来源和旧记录，仍不明确就不写。正文中讨论软件组件、系统诊断、"
        "框架或代码，并不自动构成人物关系证据。组织及成员也只在明确确认时暂存；只有"
        "来源明确说明成员已经离开或关系失效时才移除，不保留假空成员行。建议通读后只为"
        "明确变化查询对应旧记录，少量填写后查看整体草案；这是"
        "可调整的方法建议。账号与人物的对应关系以表单中已经确认的信息为准，不从"
        "姓名或昵称猜测。"
        "人物的定向关系平时只在表单中新增、修改或删除确有变化的关系；"
        "省略边字段表示全部保留，只有明确填写空的完整边列表才表示清空全部出边。"
    ),
    "weekly_journal_write": (
        "本次目标：仅以本周冻结的正式记忆为直接材料写周记。先完整阅读，再以自己的"
        "角度自由思考和升华；不要求逐项复述事件，也不读取每日事件、认知、临时知识、"
        "关系或组织结果作为替代来源。可以参考已经验证的周记多角度方法，在阅读中"
        "分别留意重要经历、认识变化和人际变化，再按全局时间顺序复看是否遗漏，以"
        "帮助周记思考；这些角度可自由调整，且本任务只填写周记表，不越权改写日表。"
        "本期周记是任务的必需产物，必须填写一条对应期间的周记，不能以空草案结束。"
    ),
    "monthly_journal_write": (
        "本次目标：阅读目标月全部已纳入范围的周记，按需读取上一月记以承接计划，并写出"
        "标题和月度正文。确有可复盘的旧计划或需要形成新计划时，可分别填写上月计划回顾"
        "和下月计划；没有就省略，不要虚构，也不把计划变成强制待办。建议按周顺序体会"
        "本月变化，再按需要对照旧计划，填写后整体回看；具体方法可自由调整。本期月记"
        "是任务的必需产物，必须填写一条对应期间的月记，不能以空草案结束。"
    ),
    "yearly_journal_write": (
        "本次目标：年记归属今年，按实际可用的去年月记和具体记忆回顾去年并展望今年，写出有依据的年度回顾、新年感想、"
        "祝福或宽泛心愿。不要强制制定年度计划。月记是年度结构主线；必要时可以主动"
        "查询周记、正式记忆、前一年记或其他星识业务记录，核对线索并补充有依据的内容，"
        "但要保留层级、来源和不确定性边界，不让普通上文或未核对印象代替记忆库研究。"
        "建议逐月体会变化、必要时复读关键月份、写完后整体回看；"
        "具体方法可自由调整。本期年记是任务的必需产物，必须填写一条对应期间的年记，"
        "不能以空草案结束。"
    ),
}
_FORMAL_V4_INVENTORY_ADDITIONS = frozenset({
    "formal_memory_history_heads",
    "formal_memory_migration_candidates",
    "formal_memory_migration_sources",
})
_FORMAL_V4_PRIOR_NATIVE_ROOTS = (
    (False, False, "d5ba2ce1e033361ee6993817a66b90878945b76f09aecd3d57d9da7e7a31c3f8"),
    (True, False, "e28414e886335cd68611bd73e81068e6f68775ff35daccf7e481a071bff78242"),
    (True, True, "e89ceedf833ec2feddcbd454fbfe9e5ca5f73e22a90d830478fa8fc4cfe66bf2"),
)


# Independently reconstructed from the exact approved 0.1.0 a07 PYZ definition.
_FORMAL_V4_010_A07_NATIVE_HASH = "4711f53880ba52f766c54a694dcac1b46879e9be367e10647abfbfcfa4d48d12"
_FORMAL_V4_010_A07_JOURNAL_GUIDANCE = (
    "按任务给出的周期和时区写作。target_journal.snapshot 或 table current_rows 是同周期已有日记的事实"
    "基线，不是必须继承的措辞和篇幅，也不是新增来源页。整合仍有效的事实与有意义的增量；没有改变叙事的增量，不因再次整理而扩写。同主题只综合一次，"
    "短材料可只写少量自然段。任务提示和下级日记不是正文模板，不写表名、页码、来源别名、运行说明、覆盖报告或不越权声明。他人经历仍按原来源归因，不"
    "改写成北辰亲历，保留观点的归属与不确定性，不把共同出现升级为身份、关系或共识，不把他人自述写成诊断或确定的外部事实。\n日记的 source_"
    "refs 可省略或填 []，不需要为了写日记逐句寻找出处，也不自动累加旧日记的历史引用。若自主附引用，只选实际支持正文的本轮直接 sourc"
    "e_alias；下级日记的整体别名代表该条日记，不复制其内部历史引用。旧基线的 source_refs 不是本轮可读别名；page_coun"
    "t=0 时不要猜别名，以已有基线和当前认识填写。未观察到不等于没有发生。材料为空仍填写对应日记，不得制造来源、经历或成果，把当前认识和未来展"
    "望与已经发生的事实明确分开。"
)


def _prior_formal_native_roots(
    current_draft: YanxianGraphDraft | None = None,
) -> tuple[YanxianPublishedGraph, ...]:
    """Reconstruct only source-proven native v4 roots, never approvals."""
    current_draft = current_draft or _current_formal_draft()
    roots = []
    for current_inventory, current_yearly, expected_hash in _FORMAL_V4_PRIOR_NATIVE_ROOTS:
        nodes = []
        for node in current_draft.nodes:
            if node.node_id not in CURRENT_FORMAL_WRITE_NODE_IDS:
                nodes.append(node)
                continue
            goal = _FORMAL_V4_PRIOR_TASK_GOALS[node.node_id]
            updates: dict[str, Any] = {
                "prompt_template": _FORMAL_V4_PRIOR_TASK_COMMON + goal,
                "metadata": {
                    **node.metadata,
                    "ledger_policy": "required_for_this_multistep_task_until_reviewed_finish",
                },
            }
            if node.node_id == "yearly_journal_write" and not current_yearly:
                updates.update(
                    description="一个完整北辰长程任务自主使用目标年月记形成年度回顾和新年感想。",
                    prompt_template=_FORMAL_V4_PRIOR_TASK_COMMON + _FORMAL_V4_PRIOR_YEARLY_GOAL,
                )
            nodes.append(node.model_copy(update=updates))
        views = [
            view.model_copy(update={
                "included_tables": [
                    name for name in view.included_tables
                    if name != "formal_memory_payload_segments"
                    and (current_inventory or name not in _FORMAL_V4_INVENTORY_ADDITIONS)
                ],
            })
            for view in current_draft.view_groups
        ]
        root = _current_formal_published_graph(
            current_draft.model_copy(update={"nodes": nodes, "view_groups": views})
        )
        # Pin the full snapshot, including source policy, bindings and defaults.
        # Future unrelated generator changes must not broaden this whitelist.
        if root.graph_hash == expected_hash:
            roots.append(root)
    from .formal_task_guidance import FORMAL_TASK_COMMON_GUIDANCE

    # a07 used the current common/goal fields with the preceding journal guidance.
    # The full fixed hash keeps future generator changes from widening this bridge.
    journal_nodes = {"weekly_journal_write", "monthly_journal_write", "yearly_journal_write"}
    nodes = [
        node.model_copy(update={
            "prompt_template": FORMAL_TASK_COMMON_GUIDANCE + "\n\n本次目标："
            + _current_formal_task_goal(node.node_id) + "\n\n"
            + _FORMAL_V4_010_A07_JOURNAL_GUIDANCE,
        }) if node.node_id in journal_nodes else node
        for node in current_draft.nodes
    ]
    root = _current_formal_published_graph(current_draft.model_copy(update={"nodes": nodes}))
    if root.graph_hash == _FORMAL_V4_010_A07_NATIVE_HASH:
        roots.append(root)
    return tuple(roots)


_CURRENT_FORMAL_INTERPRETIVE_TABLES = {
    "formal_memory_records": "正式记忆逻辑父表",
    "event_records": "每日事件记录",
    "cognition_records": "权威认知记录",
    "temporary_knowledge_records": "临时知识记录",
    "relationship_records": "权威人物关系记录",
    "social_organizations": "社会组织记录",
    "social_organization_memberships": "社会组织成员记录",
    "weekly_journals": "周记",
    "monthly_journals": "月记",
    "yearly_journals": "年记",
}

_CURRENT_FORMAL_EVIDENCE_TABLES = {
    "commit_receipts": "原子提交回执",
    "run_receipts": "正式运行完成回执",
    "business_mutation_receipts": "即时业务修改回执",
    "cognition_revision_ledger": "认知修订账本",
    "backup_receipts": "备份回执",
    "restore_receipts": "恢复运行回执",
    "restore_row_errors": "恢复行错误证据",
    "formal_memory_source_receipts": "正式记忆来源回执",
    "formal_memory_organizer_inputs": "正式记忆整理输入闭包",
    "formal_memory_payload_segments": "正式记忆正文物理分片",
    "formal_run_input_manifests": "正式运行不可变来源清单",
    "formal_run_input_manifest_members": "正式运行来源清单成员",
    "formal_run_source_activations": "正式运行来源激活证据",
    "formal_run_input_consumptions": "正式运行来源消费证据",
    "formal_memory_revisions": "正式记忆不可变修订",
    "formal_memory_m01_origins": "正式记忆 M01 来源绑定",
    "formal_memory_migration_sources": "正式记忆迁入来源绑定证据",
    "organizer_receipts": "整理计划终态回执",
    "row_restore_receipts": "单行恢复本地幂等回执",
}

_CURRENT_FORMAL_MAPPING_TABLES = {
    "formal_source_bindings": "正式运行来源绑定",
    "cognition_fast_map": "认知快速映射",
    "relationship_account_bindings": "人物渠道账号映射",
    "relationship_person_edges": "人物关系派生边",
    "formal_memory_identity_aliases": "正式记忆身份别名",
    "organizer_plan_run_bindings": "整理计划运行绑定",
}

_CURRENT_FORMAL_STATE_TABLES = {
    "formal_settings": "正式运行设置",
    "formal_runs": "正式运行记录",
    "formal_period_heads": "正式周期完成头",
    "formal_steps": "正式运行步骤",
    "formal_barriers": "正式运行屏障",
    "cognition_workspace_epochs": "认知工作区时代",
    "formal_memory_identity_registry": "正式记忆全局身份注册表",
    "formal_memory_local_date_ordinals": "正式记忆本地日期序号",
    "formal_memory_m01_watermarks": "正式记忆 M01 连续水位",
    "formal_memory_history_heads": "正式记忆历史代际与维护头",
    "formal_memory_migration_candidates": "正式记忆迁入候选与激活状态",
    "formal_memory_organizer_commit_heads": "正式记忆整理输入连续提交头",
    "relationship_person_identity_registry": "人物身份注册表",
    "organizer_user_activity": "整理静默窗口活动",
    "organizer_workspace_leases": "整理工作区租约",
    "organizer_plans": "整理计划",
    "organizer_period_progress": "整理周期进度",
    "organizer_write_leases": "整理写租约",
    "reading_increment_fences": "阅读增量冻结栅栏",
    "organizer_maintenance_leases": "整理维护租约",
    "formal_staged_commit_payloads": "正式提交暂存检查点",
    "backup_change_ledger": "增量备份变化账本",
    "incremental_backup_cursors": "增量备份游标",
    "incremental_backup_segments": "增量备份分段",
    "incremental_backup_manifests": "增量备份清单",
}

# This is the M2 portion of the current RecoverySnapshot allowlist in backup.rs. The
# same snapshot now also carries the non-rebuildable Beichen governance tables.
# These are declarations for the current schema, not a second backup policy.
_CURRENT_FORMAL_BACKUP_TABLES = frozenset(
    {
        "formal_settings",
        "formal_runs",
        "formal_period_heads",
        "formal_steps",
        "formal_barriers",
        "formal_source_bindings",
        "commit_receipts",
        "run_receipts",
        "business_mutation_receipts",
        "event_records",
        "cognition_records",
        "cognition_workspace_epochs",
        "cognition_revision_ledger",
        "relationship_person_identity_registry",
        "relationship_records",
        "weekly_journals",
        "monthly_journals",
        "yearly_journals",
        "backup_receipts",
        "formal_memory_records",
        "formal_memory_identity_registry",
        "formal_memory_identity_aliases",
        "formal_memory_local_date_ordinals",
        "formal_memory_source_receipts",
        "formal_memory_organizer_inputs",
        "formal_memory_organizer_commit_heads",
        "formal_memory_revisions",
        "formal_memory_m01_origins",
        "formal_memory_m01_watermarks",
        "formal_memory_history_heads",
        "formal_memory_migration_candidates",
        "formal_memory_migration_sources",
        "temporary_knowledge_records",
        "social_organizations",
        "social_organization_memberships",
        "organizer_plans",
        "organizer_plan_run_bindings",
        "organizer_receipts",
        "organizer_period_progress",
        "formal_run_input_manifests",
        "formal_run_input_manifest_members",
        "formal_run_source_activations",
        "formal_run_input_consumptions",
        "restore_row_errors",
    }
)

_CURRENT_FORMAL_REBUILDABLE_PROJECTIONS = {
    "cognition_fast_map": "cognition_records",
    "relationship_account_bindings": "relationship_records",
    "relationship_person_edges": "relationship_records",
}

_CURRENT_FORMAL_LOGICAL_PAYLOAD_STORAGE_TABLES = frozenset(
    {"formal_memory_payload_segments"}
)

_CURRENT_FORMAL_EPHEMERAL_COORDINATION_TABLES = frozenset(
    {
        "organizer_user_activity",
        "organizer_workspace_leases",
        "organizer_write_leases",
        "reading_increment_fences",
        "organizer_maintenance_leases",
        "formal_staged_commit_payloads",
    }
)

_CURRENT_FORMAL_BACKUP_RUNTIME_TABLES = frozenset(
    {
        "backup_change_ledger",
        "incremental_backup_cursors",
        "incremental_backup_segments",
        "incremental_backup_manifests",
        "restore_receipts",
        "row_restore_receipts",
    }
)

_CURRENT_FORMAL_QUERY_MODES = {
    "formal_memory_records": [
        "xingshi.formal.business.query",
        "xingshi.business.query",
        "xingshi.business.get",
    ],
    "event_records": [
        "xingshi.formal.business.query",
        "xingshi.business.query",
        "xingshi.business.get",
    ],
    "cognition_records": ["xingshi.cognition.context", "xingshi.cognition.get"],
    "cognition_revision_ledger": ["xingshi.cognition.audit"],
    "cognition_fast_map": [
        "xingshi.formal.business.query",
        "xingshi.business.query",
    ],
    "temporary_knowledge_records": [
        "xingshi.formal.business.query",
        "xingshi.business.query",
        "xingshi.business.get",
    ],
    "relationship_records": [
        "xingshi.formal.business.query",
        "xingshi.business.query",
        "xingshi.business.get",
    ],
    "relationship_person_edges": [
        "xingshi.formal.business.query",
        "xingshi.business.query",
    ],
    "social_organizations": [
        "xingshi.formal.business.query",
        "xingshi.business.query",
        "xingshi.business.get",
    ],
    "social_organization_memberships": [
        "xingshi.formal.business.query",
        "xingshi.business.query",
    ],
    "weekly_journals": [
        "xingshi.formal.business.query",
        "xingshi.business.query",
        "xingshi.business.get",
    ],
    "monthly_journals": [
        "xingshi.formal.business.query",
        "xingshi.business.query",
        "xingshi.business.get",
    ],
    "yearly_journals": [
        "xingshi.formal.business.query",
        "xingshi.business.query",
        "xingshi.business.get",
    ],
    "restore_row_errors": ["xingshi.business.query"],
}


def _current_formal_tables() -> list[XsyTableDeclaration]:
    table_bands = (
        (XsyDataNature.INTERPRETIVE, _CURRENT_FORMAL_INTERPRETIVE_TABLES),
        (XsyDataNature.EVIDENCE, _CURRENT_FORMAL_EVIDENCE_TABLES),
        (XsyDataNature.MAPPING, _CURRENT_FORMAL_MAPPING_TABLES),
        (XsyDataNature.STATE, _CURRENT_FORMAL_STATE_TABLES),
    )
    table_names = {table_name for _, tables in table_bands for table_name in tables}
    recovery_policy_bands = (
        set(_CURRENT_FORMAL_BACKUP_TABLES),
        set(_CURRENT_FORMAL_REBUILDABLE_PROJECTIONS),
        set(_CURRENT_FORMAL_EPHEMERAL_COORDINATION_TABLES),
        set(_CURRENT_FORMAL_BACKUP_RUNTIME_TABLES),
        set(_CURRENT_FORMAL_LOGICAL_PAYLOAD_STORAGE_TABLES),
    )
    recovery_policy_tables = set().union(*recovery_policy_bands)
    if table_names != recovery_policy_tables:
        raise AssertionError("current formal table recovery policy is incomplete")
    if sum(len(band) for band in recovery_policy_bands) != len(recovery_policy_tables):
        raise AssertionError("current formal table recovery policies overlap")
    if "system_log_entries" in table_names:
        raise AssertionError("shared system logs are not formal graph tables")

    band_labels = {
        XsyDataNature.INTERPRETIVE: "模块二权威业务层",
        XsyDataNature.EVIDENCE: "模块二不可变证据层",
        XsyDataNature.MAPPING: "模块二映射与投影层",
        XsyDataNature.STATE: "模块二运行协调层",
    }
    purpose_by_nature = {
        XsyDataNature.INTERPRETIVE: "模块二权威业务记录；只由对应宿主原子提交路径写入。",
        XsyDataNature.EVIDENCE: "模块二来源、修订、提交或恢复证据；禁止模型和用户改写。",
        XsyDataNature.MAPPING: "模块二确定性身份绑定或只读派生投影。",
        XsyDataNature.STATE: "模块二确定性运行、调度、身份或恢复协调状态。",
    }
    declarations: list[XsyTableDeclaration] = []
    for nature, tables in table_bands:
        for table_name, display_name in tables.items():
            query_modes = _CURRENT_FORMAL_QUERY_MODES.get(table_name, [])
            linked_tools = [
                mode for mode in query_modes if not mode.startswith("xingshi.formal.")
            ]
            if table_name in _CURRENT_FORMAL_BACKUP_TABLES:
                backup_strategy = "Included in the current verified backup set."
            elif table_name in _CURRENT_FORMAL_LOGICAL_PAYLOAD_STORAGE_TABLES:
                backup_strategy = (
                    "Physical payload storage; recovered through logical formal-memory "
                    "and organizer-input backup rows, not a separate table backup."
                )
            elif table_name in _CURRENT_FORMAL_REBUILDABLE_PROJECTIONS:
                authoritative = _CURRENT_FORMAL_REBUILDABLE_PROJECTIONS[table_name]
                backup_strategy = (
                    "Derived projection; rebuilt deterministically "
                    f"from authoritative {authoritative} rows."
                )
            elif table_name in _CURRENT_FORMAL_EPHEMERAL_COORDINATION_TABLES:
                backup_strategy = (
                    "Live coordination state; leases, fences, quiet-window state, and "
                    "staged commit checkpoints are re-established by the runtime."
                )
            else:
                backup_strategy = (
                    "Coordinates the live backup or restore process and is not a business "
                    "payload."
                )

            if table_name in _CURRENT_FORMAL_REBUILDABLE_PROJECTIONS:
                rebuild_operation = (
                    "runtime:rebuild_cognition_fast_map_from_authoritative_rows"
                    if table_name == "cognition_fast_map"
                    else "runtime:rebuild_person_projections_from_authoritative_rows"
                )
                write_modes = ["runtime:commit_proposals_fenced", rebuild_operation]
                cleanup_strategy = (
                    "May be cleared and rebuilt from its named authoritative table."
                )
            elif table_name == "formal_memory_records":
                write_modes = ["runtime:ingest_formal_memory_page"]
                cleanup_strategy = "No implicit formal-memory deletion or ID reuse."
            elif nature == XsyDataNature.INTERPRETIVE:
                write_modes = [
                    "runtime:commit_proposals_fenced",
                    "runtime:commit_staged_proposals_fenced",
                ]
                cleanup_strategy = "No implicit business-row deletion."
            elif table_name in _CURRENT_FORMAL_EPHEMERAL_COORDINATION_TABLES:
                write_modes = ["desktop_host_only"]
                cleanup_strategy = (
                    "Expired coordination rows are released by runtime policy."
                )
            else:
                write_modes = ["desktop_host_only"]
                cleanup_strategy = "Runtime-owned retention; no model or user cleanup."

            notes = "Runtime-owned current formal table declaration."
            if table_name in _CURRENT_FORMAL_LOGICAL_PAYLOAD_STORAGE_TABLES:
                notes += " Physical segments are not a semantic table or a disposable cache."
            if table_name in _CURRENT_FORMAL_REBUILDABLE_PROJECTIONS:
                notes += (
                    " This table is derived and is not an independent source of truth."
                )
            declarations.append(
                XsyTableDeclaration(
                    table_name=table_name,
                    display_name=display_name,
                    purpose=purpose_by_nature[nature],
                    data_nature=nature,
                    logical_views=[display_name, band_labels[nature]],
                    storage_backend=XsyStorageBackend.POSTGRESQL_TARGET,
                    structure_version=CURRENT_FORMAL_GRAPH_CONTRACT_VERSION,
                    is_evidence_layer=nature == XsyDataNature.EVIDENCE,
                    llm_query_enabled=bool(linked_tools),
                    llm_edit_enabled=False,
                    user_edit_enabled=False,
                    query_modes=query_modes,
                    write_modes=write_modes,
                    index_strategy=(
                        "Partitioned logical parent and PostgreSQL indexes are owned by "
                        "the runtime."
                        if table_name == "formal_memory_records"
                        else "PostgreSQL indexes owned by the runtime."
                    ),
                    backup_strategy=backup_strategy,
                    migration_strategy="Current schema is owned by the runtime.",
                    cleanup_strategy=cleanup_strategy,
                    linked_tools=linked_tools,
                    linked_graphs=[XINGSHI_FORMAL_DEFAULT_DESIGN_ID],
                    notes=notes,
                    is_test_table=False,
                    created_at=_CURRENT_FORMAL_BUILTIN_TIME,
                    updated_at=_CURRENT_FORMAL_BUILTIN_TIME,
                )
            )
    return declarations


def _current_formal_manual() -> XsyDocumentDeclaration:
    return XsyDocumentDeclaration(
        doc_id=_stable_xsy_id("xdoc", "current_formal_design_manual"),
        title="模块二当前正式运行图接口手册",
        doc_format=XsyDocumentFormat.MARKDOWN,
        purpose="说明当前运行图、边界、调度、存储、回执和治理接口。",
        logical_views=["工作手册", "模块二当前正式运行图"],
        llm_read_enabled=True,
        llm_edit_enabled=False,
        requires_user_confirmation=True,
        linked_graphs=[XINGSHI_FORMAL_DEFAULT_DESIGN_ID],
        content=(
            "# 模块二当前正式运行图\n\n"
            "M01 十类合法记录由确定性接入器直接写入正式记忆；纯系统 trace、lease、retry "
            "和 telemetry 由模块一运行证据服务管理，不属于星识业务数据。\n\n"
            "## 正式业务表\n\n"
            "当前图保留正式记忆、事件、认知、临时知识、人物关系、社会组织、成员以及周记、"
            "月记和年记。`cognition_fast_map`、`relationship_account_bindings`、"
            "`relationship_person_edges`、正式身份别名和整理计划绑定都是由权威业务行确定性"
            "维护的映射或投影；它们不承担语义判断，也不形成额外模型任务。画布只显示与"
            "六条写链直接相关的当前业务状态。\n\n"
            "## 六条长程写链\n\n"
            "每条写链由 AgentRunner 启动一个北辰模型任务，并绑定一个逻辑工作线程。它属于"
            "需要连续执行多个步骤的当前短期任务，沿用北辰标准任务流程和人格环境。该线程的"
            "Notebook 任务账工具仍然可用；是否激活任务账、摘抄哪些内容、怎样更新和清理，由"
            "北辰按任务需要自主决定。任务账可携带材料之间的理解、关联、整理进度和返回位置，"
            "不承载长期规划；具体如何选读冻结来源、"
            "按需复读或查询、填写表单和修正草案仍由北辰自行决定。"
            "宿主不把语义工作拆成额外模型节点。\n\n"
            "整理先判断记忆意义，再决定是否调查。兴趣、生活中的记忆点、重要经历、情绪触动、"
            "有用认识或真实关系变化可以成为线索；技术工作也可能有意义，但任意测试成败或"
            "工具标识不是必须登记的事件。额外查询围绕已知来源位置、人物、主题或时间回答"
            "具体疑问，不为填满表单或恢复所谓上下文而遍查整个记忆库。来源片段不保证常驻"
            "每轮模型输入，上文不再可见不等于记忆丢失；标准人格和上下文环境仍然保留。"
            "若带入了整理任务之外的最近对话，可以不参考；本次整理以提供的记忆正文为准，"
            "不要为衔接普通对话而回查旧记录。"
            "若选择记账，可简要保留候选意义、实际来源位置、未决问题和结论，不必复制原文。"
            "证据足够支持保留或放弃候选时，可以结束调查，不重要的未知结局可以保持未知。\n\n"
            "- 每日事件：`formal_memory_records -> event_records`，只深化值得回想的经历及其意义。\n"
            "- 每日认知与临时知识：`formal_memory_records -> cognition_records` 和 "
            "`temporary_knowledge_records`，区分北辰自己的认识、价值判断与感受，以及概念、机制、"
            "方法和观点等非个人知识；临时知识不是短期待办，可按需要新增、修订或删除。\n"
            "- 每日关系与社会组织：`formal_memory_records -> relationship_records`、"
            "`social_organizations` 和 `social_organization_memberships`，只整理有意义的明确变化，不建提及者名册。\n"
            "- 周记：`formal_memory_records -> weekly_journals`，写北辰自己的经历、感受、兴趣和变化。\n"
            "- 月记：`weekly_journals -> monthly_journals`，写整月体会和认识的连续性，不拼接周报告。\n"
            "- 年记：`monthly_journals -> yearly_journals`，归属今年，回顾去年并展望今年，写自己的体会、感受和希望。\n\n"
            "前三条每日链没有值得新增或修订的候选时允许合法无变更。周记、月记和年记始终"
            "要求一条对应期间的日记，来源为空也写诚实的认识和展望，不编造经历、人物、结局或来源。"
            "事件保留少量精确来源引用，其他成果可不附 source_refs；填写的引用仍必须真实。"
            "日记不自动累加旧引用，不因再次整理而膨胀。下级日记不足不要求扫读全部原始记忆；"
            "有具体疑问时再按需定向读取。身份绑定、定向关系、旧记录版本保护和认知候选四路"
            "检索的业务合同保持不变。\n\n"
            "任务目录只呈现适用于本链的工具和表单，提供冻结来源、目标表单、草案复查、结束、当前线程 Notebook"
            "账本和相关只读业务查询。表单呈现业务字段、现存业务条目及允许的操作；北辰直接"
            "使用这些工具完成填写，不需要在最终答复里另写一份结构化结果。草案复查是按需"
            "工具，不是强制流程。成果完整时由正式结束工具封存合法草案；封存不等于正式表"
            "已提交，真实成功以宿主正式提交回执为准。宿主在工具批次安全结算后直接交付封存"
            "成果，无需额外模型调用生成自然报告。自然报告只是可选展示，不作为业务结果或"
            "成功证据。任务账是否使用、怎样更新和清理不构成阅读或结束条件。具体研究方法、查询顺序、调用"
            "次数和语义结论仍由北辰自行决定。\n\n"
            "认知写链把到期的自我反思作为同一任务中的专用表单，并提供当前状态、相关证据"
            "和参考内容。北辰可在本任务任意时机阅读并记录调整结果，也可以明确保持不变。"
            "需要长期调整时填写完整的治理申请；字段为空或未到期时不强制动作。\n\n"
            "月度备份是独立的确定性维护任务，不启动模型整理；自动整理开关只影响自动计划"
            "领取，正式记忆接入、查询、初始化和手动"
            "运行不依赖该开关。当前画布只展示当前图和六条写链，不展示其他设计状态。\n\n"
            "## 当前测试数据标准\n\n"
            "测试阶段只使用当前唯一的数据结构和备份格式，测试数据直接在空库按当前结构"
            "重建；不保留旧表、旧字段或旧任务流程。正常业务修订、可靠提交、进度推进、"
            "重试和恢复仍是当前能力。"
        ),
        version=CURRENT_FORMAL_GRAPH_CONTRACT_VERSION,
        created_at=_CURRENT_FORMAL_BUILTIN_TIME,
        updated_at=_CURRENT_FORMAL_BUILTIN_TIME,
    )


def _current_formal_state_equivalent(
    left: XingshiDesignWorkspaceState,
    right: XingshiDesignWorkspaceState,
) -> bool:
    fields = (
        "workspace_layout_version",
        "tables",
        "documents",
        "records",
        "drafts",
        "published_graphs",
    )
    return all(getattr(left, field) == getattr(right, field) for field in fields)


def _default_state() -> XingshiDesignWorkspaceState:
    draft = _current_formal_draft()
    return XingshiDesignWorkspaceState(
        workspace_layout_version=WORKSPACE_LAYOUT_VERSION,
        tables=_current_formal_tables(),
        documents=[_current_formal_manual()],
        drafts=[draft],
        published_graphs=[_current_formal_published_graph(draft)],
        updated_at=_CURRENT_FORMAL_BUILTIN_TIME,
    )
