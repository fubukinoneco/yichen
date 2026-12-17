from __future__ import annotations

import json
import re
import zipfile
from copy import deepcopy
from pathlib import Path

import pytest

from core.beichen_hub.errors import (
    HUB_XINGSHI_DESIGN_WORKSPACE_DENIED,
    HUB_XINGSHI_DESIGN_WORKSPACE_INVALID,
    HUB_XINGSHI_DESIGN_WORKSPACE_UNKNOWN,
    HubRuntimeError,
)
from core.beichen_hub.xingshi_graph import (
    XINGSHI_FORMAL_RUNTIME_NODE_IDS,
    XingshiCapabilityProvider,
    XingshiDesignWorkspace,
)
from core.beichen_hub.xingshi_graph.design_store import (
    CURRENT_FORMAL_BACKUP_SCHEMA_VERSION,
    CURRENT_FORMAL_DATABASE_MIGRATION_VERSION,
    CURRENT_FORMAL_GRAPH_CONTRACT_VERSION,
    XINGSHI_FORMAL_DEFAULT_DESIGN_ID,
    _current_formal_task_goal,
    _prior_formal_native_roots,
)
from core.beichen_hub.xingshi_graph.design_models import (
    YanxianGraphStatus, YanxianPublishedGraph, xsy_canonical_hash,
)
from core.beichen_hub.xingshi_graph.formal_analysis import formal_binding_snapshot


def _assert_autonomous_formal_task_text(text: str) -> None:
    for current in (
        "沿用北辰标准任务流程和人格环境",
        "Notebook 任务账工具仍然可用",
        "若带入了整理任务之外的最近对话，可以不参考",
        "本次整理以提供的记忆正文为准",
        "不要为衔接普通对话而回查旧记录",
        "不是强制流程",
        "封存不等于正式表已提交",
    ):
        assert current in text
    for forced in (
        "直接用 xsy_ledger_write 写入本任务",
        "北辰先在该线程的 Notebook 账本建立任务记录",
        "先复查整体草案",
        "必要收尾步骤",
        "再按动态收尾要求清空账本",
        "清理成功后的下一轮",
        "正式结束调用成功后才清理该任务账并自然报告",
    ):
        assert forced not in text


def _prior_native_state(current: dict, root_index: int) -> dict:
    previous = deepcopy(current)
    root = _prior_formal_native_roots()[root_index]
    previous["published_graphs"] = [root.model_dump(mode="json")]
    previous["drafts"] = [root.draft_snapshot.model_copy(
        update={"status": YanxianGraphStatus.DRAFT},
    ).model_dump(mode="json")]
    inventory = set(root.draft_snapshot.view_groups[0].included_tables)
    previous["tables"] = [table for table in previous["tables"] if table["table_name"] in inventory]
    previous["documents"][0]["content"] = "Previous native formal task manual."
    return previous


def _approved_successor(root: YanxianPublishedGraph, suffix: str) -> YanxianPublishedGraph:
    snapshot = root.draft_snapshot.model_copy(update={
        "title": f"Approved fixture {suffix}",
        "revision": root.draft_snapshot.revision + 1,
    })
    return YanxianPublishedGraph.model_validate({
        **root.model_dump(mode="python"),
        "graph_id": "xpub_" + suffix * 32,
        "title": snapshot.title,
        "version": root.version + 1,
        "graph_hash": xsy_canonical_hash(snapshot.model_dump(mode="json")),
        "draft_snapshot": snapshot,
        "governance_proposal_id": f"approved-fixture-{suffix}",
        "governance_candidate_sha256": suffix * 64,
        "governance_base_graph_hash": root.graph_hash,
        "governance_revision": root.version + 1,
    })



def test_current_formal_graph_has_no_retired_runtime_semantics(tmp_path) -> None:
    workspace = XingshiDesignWorkspace(tmp_path / "xingshi_workspace.json")
    workspace.start()
    try:
        snapshot = workspace.snapshot()
        draft = snapshot["selected_draft"]
        encoded = json.dumps(draft, ensure_ascii=False)
        for retired in (
            "短期上下文表",
            "短时上下文表",
            "每日归档",
            "每月28日",
            "04:00",
            "memory_daily_0300_trigger",
            "memory_monthly_rollover_trigger",
            "weekly_format_truncate",
            "weekly_branch_event",
            "weekly_branch_cognition",
            "weekly_branch_relationship",
            "weekly_global_scan",
            "weekly_supplement",
            "weekly_final_supplement",
            "daily_cognition_query_plan",
        ):
            assert retired not in encoded
        assert draft["title"] == "模块二当前正式运行图"
        assert snapshot["memory_interface"] == {
            "status": "formal_memory_direct",
            "table_name": "formal_memory_records",
            "system_log_owner": "module1_runtime_evidence",
            "system_log_query": "restricted_diagnostic_port",
            "source": "m01_experience_journal",
            "tools": ["xingshi.business.query"],
            "whole_segments_only": True,
            "intermediate_table": None,
        }
        assert snapshot["source_table_summaries"] == []
        with pytest.raises(HubRuntimeError):
            workspace.get_table("current_memory_entries")
        backup = next(
            node
            for node in draft["nodes"]
            if node["node_id"] == "monthly_backup_execute"
        )
        assert backup["metadata"]["completion_barrier"] == ("both_receipts_verified")
        assert backup["metadata"]["notebook_receipt_required"] is True
        source_nodes = [
            node for node in draft["nodes"] if node["node_id"].endswith("_source_group")
        ]
        assert source_nodes
        for node in source_nodes:
            assert node["metadata"]["m01_system_log_inserted_count"] == 0
            assert node["metadata"]["system_log_boundary"] == (
                "independent_runtime_trace_lease_retry_telemetry_only"
            )
            assert "system_log_table" not in node["metadata"]
        m01_annotation = next(
            item for item in draft["annotations"] if item["title"] == "M01 直接接入边界"
        )
        assert m01_annotation["included_tables"] == ["formal_memory_records"]
        assert "十类合法记录" in m01_annotation["text"]
        edge_pairs = {
            (edge["from_node"], edge["to_node"]) for edge in draft["edges"]
        }
        assert (
            "weekly_archive_trigger",
            "weekly_source_group",
        ) in edge_pairs
        assert (
            "weekly_source_group",
            "weekly_journal_write",
        ) in edge_pairs
        assert (
            "table:formal_memory_records",
            "weekly_source_group",
        ) in edge_pairs
        assert (
            "weekly_journal_write",
            "table:weekly_journals",
        ) in edge_pairs
        assert (
            "table:weekly_journals",
            "monthly_journal_write",
        ) in edge_pairs
        assert (
            "monthly_journal_write",
            "table:monthly_journals",
        ) in edge_pairs
        assert (
            "table:monthly_journals",
            "yearly_journal_write",
        ) in edge_pairs
        assert (
            "yearly_journal_write",
            "table:yearly_journals",
        ) in edge_pairs
        assert (
            "table:weekly_journals",
            "yearly_journal_write",
        ) not in edge_pairs
        assert (
            "table:yearly_journals",
            "yearly_journal_write",
        ) not in edge_pairs

        nodes = {node["node_id"]: node for node in draft["nodes"]}
        weekly = nodes["weekly_source_group"]["metadata"]
        assert weekly["source_tables"] == ["formal_memory_records"]
        assert set(weekly["excluded_source_tables"]) == {
            "event_records",
            "cognition_records",
            "temporary_knowledge_records",
            "relationship_records",
            "social_organizations",
            "social_organization_memberships",
        }
        monthly = nodes["monthly_journal_write"]["metadata"]
        assert monthly["direct_source_tables"] == ["weekly_journals"]
        assert monthly["coverage_watermark_source"] == "weekly_journals"
        assert monthly["prior_monthly_journal_use"] == "plan_continuity_only"
        yearly = nodes["yearly_journal_write"]["metadata"]
        assert yearly["direct_source_tables"] == ["monthly_journals"]
        assert yearly["coverage_watermark_source"] == "monthly_journals"
        assert "yearly_journals" in yearly["excluded_source_tables"]
        trigger_nodes = [
            node for node in draft["nodes"] if node["node_id"].endswith("_trigger")
        ]
        assert trigger_nodes
        assert {
            node["node_id"]: node["metadata"]["schedule"] for node in trigger_nodes
        } == {
            "daily_event_trigger": "daily 00:05 Asia/Hong_Kong",
            "daily_cognition_trigger": "daily 00:05 Asia/Hong_Kong",
            "daily_relationship_trigger": "daily 00:05 Asia/Hong_Kong",
            "weekly_archive_trigger": "monday 00:10 Asia/Hong_Kong",
            "monthly_journal_trigger": "day-1 00:20 Asia/Hong_Kong",
            "yearly_journal_trigger": "january-1 00:30 Asia/Hong_Kong",
            "monthly_backup_trigger": "day-2 02:00 Asia/Hong_Kong",
        }
        assert all(
            node["metadata"]["automatic_processing_default"] is False
            and node["metadata"]["manual_run_bypasses_automatic_gate"] is True
            for node in trigger_nodes
        )
        gate_annotation = next(
            item
            for item in draft["annotations"]
            if item["title"] == "星识云图自动化整理开关"
        )
        assert "关闭时仍可要求北辰中枢手动整理" in gate_annotation["text"]
        assert "初始化核心管理员写入均不受开关影响" in gate_annotation["text"]
        assert all(
            item["table_name"] != "system_log_entries"
            for item in snapshot["state"]["tables"]
        )
    finally:
        workspace.stop()


def test_current_formal_model_nodes_are_single_beichen_long_tasks(tmp_path) -> None:
    workspace = XingshiDesignWorkspace(tmp_path / "xingshi_workspace.json")
    workspace.start()
    try:
        snapshot = workspace.snapshot()
        nodes = {
            node["node_id"]: node for node in snapshot["selected_draft"]["nodes"]
        }
        model_node_ids = {
            "daily_event_write",
            "daily_cognition_write",
            "daily_relationship_write",
            "weekly_journal_write",
            "monthly_journal_write",
            "yearly_journal_write",
        }
        assert "daily_cognition_query_plan" not in nodes
        for node_id in model_node_ids:
            node = nodes[node_id]
            metadata = node["metadata"]
            prompt = node["prompt_template"]
            assert metadata["task_boundary"] == (
                "one_beichen_logical_thread_one_long_running_task"
            )
            assert metadata["semantic_planning_owner"] == "beichen"
            assert metadata["host_semantic_candidates"] is False
            assert metadata["host_model_subtasks"] is False
            assert metadata["excluded_tools"] == ["xingshi_mutate_business"]
            assert {
                "formal_frozen_source_read",
                "formal_task_stage",
                "formal_task_review",
                "formal_task_finish",
                "notebook_ledger",
                "task_relevant_business_read_only",
            } <= set(metadata["visible_tool_classes"])
            assert "同一个逻辑工作线程、同一个北辰任务" in prompt
            _assert_autonomous_formal_task_text(prompt)
            assert _current_formal_task_goal(node_id) in prompt
            assert "是否使用和怎样清理，由你自主决定" in prompt
            assert "普通对话插入后仍接续本任务" in prompt
            assert "不需要为任务另做阅读覆盖、逐字比对或校验报告" in prompt
            assert "通过本任务表单填写实际成果，而不只在最终答复中描述" in prompt
            assert "不必另写自然报告" in prompt
            assert "不要把未知或失败说成保存成功" in prompt
            assert metadata["ledger_policy"] == (
                "autonomous_task_bound_working_memory"
            )
            assert metadata["business_output_contract"] == (
                "tool_calls_only_no_final_response_json"
            )
            assert "host_model_subtasks = prohibited" in node["code_text"]

        relation_prompt = nodes["daily_relationship_write"]["prompt_template"]
        assert "A --[R]--> B" in relation_prompt
        assert "不为材料中每个名字建立名册" in relation_prompt
        assert "已有的人物使用宿主提供的 subject_alias" in relation_prompt
        assert "组织成员通过 person_subject_alias" in relation_prompt
        assert "有向边通过 target_subject_alias" in relation_prompt
        assert "new_local_person=true" in relation_prompt
        assert "人物可以没有任何沟通渠道" in relation_prompt
        assert "当前易辰桌面" not in relation_prompt
        cognition_prompt = nodes["daily_cognition_write"]["prompt_template"]
        assert "按需使用 xingshi_formal_cognition 查询相关旧认知" in cognition_prompt
        assert "self_reflection_reference" in cognition_prompt
        assert "没有应写变化时两表都可为空" in cognition_prompt
        event_prompt = nodes["daily_event_write"]["prompt_template"]
        assert "不是只有大事或工作成果才有价值" in event_prompt
        assert "单纯的测试成败、工具编号或未明结局，不足以构成值得留存的事件" in event_prompt
        assert "没有值得登记的事件可以不填 events 行" in event_prompt
        assert "不能为完整性而猜造" in relation_prompt
        assert "没有明确变化可以不填" in relation_prompt
        weekly_prompt = nodes["weekly_journal_write"]["prompt_template"]
        assert "写北辰自己这一周的想法、体会、兴趣、情绪和变化" in weekly_prompt
        assert "也不修改那些表" in weekly_prompt
        monthly_prompt = nodes["monthly_journal_write"]["prompt_template"]
        assert "写北辰自己一个月里在意的事、想法和体会怎样变化" in monthly_prompt
        assert "不拼接各周报告" in monthly_prompt
        yearly_prompt = nodes["yearly_journal_write"]["prompt_template"]
        assert "有具体疑问时再定向查询允许的下层记录" in yearly_prompt
        assert "不凭普通上文猜写事实" in yearly_prompt
        assert "年记归属今年" in yearly_prompt
        assert "写北辰自己的体会、理解变化以及对今年的感受、希望或愿望" in yearly_prompt
        for journal_prompt in (weekly_prompt, monthly_prompt, yearly_prompt):
            assert "必须填写一条" in journal_prompt
            assert "材料为空仍填写对应日记" in journal_prompt
            assert "不得制造来源、经历或成果" in journal_prompt
        assert set(nodes["daily_cognition_write"]["metadata"]["visible_tool_classes"]) >= {
            "formal_reflection_form_read",
            "formal_reflection_form_stage",
        }
        assert nodes["daily_cognition_write"]["metadata"]["reflection_contract"] == {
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
        backup = nodes["monthly_backup_execute"]
        assert backup["metadata"]["runtime_executor"] == "desktop_host"
        assert backup["prompt_template"] == ""
        manual = next(
            item for item in snapshot["state"]["documents"]
            if item["title"] == "模块二当前正式运行图接口手册"
        )
        assert manual["llm_read_enabled"] is True
        _assert_autonomous_formal_task_text(manual["content"])
        assert "整理先判断记忆意义，再决定是否调查" in manual["content"]
        assert "上文不再可见不等于记忆丢失" in manual["content"]
        assert "前三条每日链没有值得新增或修订的候选时允许合法无变更" in manual["content"]
    finally:
        workspace.stop()


@pytest.mark.parametrize("root_index", [0, 1, 2, 3])
def test_startup_refreshes_same_version_formal_task_projection_once(tmp_path, root_index) -> None:
    path = tmp_path / "xingshi_workspace.json"
    workspace = XingshiDesignWorkspace(path)
    workspace.start()
    try:
        current = workspace.migration_snapshot()["state"]
    finally:
        workspace.stop()

    previous = _prior_native_state(current, root_index)
    assert previous["published_graphs"][0]["graph_hash"] == (
        "d5ba2ce1e033361ee6993817a66b90878945b76f09aecd3d57d9da7e7a31c3f8",
        "e28414e886335cd68611bd73e81068e6f68775ff35daccf7e481a071bff78242",
        "e89ceedf833ec2feddcbd454fbfe9e5ca5f73e22a90d830478fa8fc4cfe66bf2",
        "4711f53880ba52f766c54a694dcac1b46879e9be367e10647abfbfcfa4d48d12",
    )[root_index]
    path.write_text(json.dumps(previous, ensure_ascii=False), encoding="utf-8")

    restarted = XingshiDesignWorkspace(path)
    restarted.start()
    try:
        refreshed = restarted.migration_snapshot()["state"]
        assert refreshed["revision"] == previous["revision"] + 1
        for field in ("workspace_layout_version", "tables", "documents", "drafts", "published_graphs"):
            assert refreshed[field] == current[field]
        assert refreshed["published_graphs"][0]["version"] == CURRENT_FORMAL_GRAPH_CONTRACT_VERSION == 4
        assert refreshed["documents"][0]["version"] == CURRENT_FORMAL_GRAPH_CONTRACT_VERSION
    finally:
        restarted.stop()

    refreshed_bytes = path.read_bytes()
    stable = XingshiDesignWorkspace(path)
    stable.start()
    try:
        assert stable.migration_snapshot()["state"] == refreshed
        assert path.read_bytes() == refreshed_bytes
    finally:
        stable.stop()


@pytest.mark.parametrize("root_index", [0, 1, 2, 3])
def test_prior_native_governed_history_is_preserved_without_rebasing(tmp_path, root_index) -> None:
    path = tmp_path / "xingshi_workspace.json"
    workspace = XingshiDesignWorkspace(path)
    workspace.start()
    try:
        state = _prior_native_state(workspace.migration_snapshot()["state"], root_index)
    finally:
        workspace.stop()
    root = _prior_formal_native_roots()[root_index]
    approved = _approved_successor(root, "1")
    if root_index == 3:
        node = approved.draft_snapshot.nodes[0].model_copy(update={
            "description": "Owner-approved source-bound node customization.",
            "metadata": {**approved.draft_snapshot.nodes[0].metadata, "owner_annotation": "keep_exactly"},
        })
        snapshot = approved.draft_snapshot.model_copy(update={"nodes": [node, *approved.draft_snapshot.nodes[1:]]})
        approved = approved.model_copy(update={
            "draft_snapshot": snapshot,
            "graph_hash": xsy_canonical_hash(snapshot.model_dump(mode="json")),
        })
    state["published_graphs"].insert(0, approved.model_dump(mode="json"))
    state["drafts"] = [approved.draft_snapshot.model_copy(
        update={"status": YanxianGraphStatus.DRAFT},
    ).model_dump(mode="json")]
    path.write_text(json.dumps(state, ensure_ascii=False), encoding="utf-8")

    restarted = XingshiDesignWorkspace(path)
    restarted.start()
    try:
        assert restarted.published_graph_for_design(XINGSHI_FORMAL_DEFAULT_DESIGN_ID) == approved
        assert restarted.get_published_graph(root.graph_id) == root
        assert restarted.get_published_graph(approved.graph_id) == approved
        assert restarted.migration_snapshot()["state"]["published_graphs"] == state["published_graphs"]
        report = restarted.inspect_upgrade()
        assert report["supported"] and not report["default_projection_refresh"]
        candidate = approved.draft_snapshot.model_dump(mode="json")
        candidate["title"] = "Next exact approved fixture"
        next_graph = restarted.validate_and_publish_governed_candidate(
            candidate, expected_base_graph_hash=approved.graph_hash,
            proposal_id="approved-fixture-next", candidate_sha256="4" * 64, governance_revision=9,
        )
        persisted = restarted.migration_snapshot()["state"]
        assert persisted["published_graphs"] == [next_graph.model_dump(mode="json"), *state["published_graphs"]]
        assert next_graph.governance_base_graph_hash == approved.graph_hash
    finally:
        restarted.stop()
    stable_bytes = path.read_bytes()
    stable = XingshiDesignWorkspace(path)
    stable.start()
    try:
        assert stable.published_graph_for_design(XINGSHI_FORMAL_DEFAULT_DESIGN_ID) == next_graph
        assert stable.migration_snapshot()["state"] == persisted
        assert path.read_bytes() == stable_bytes
    finally:
        stable.stop()


@pytest.mark.parametrize("valid_successor", [False, True])
def test_prior_native_corrupt_successor_keeps_original_root_and_approval_facts(tmp_path, valid_successor) -> None:
    path = tmp_path / "xingshi_workspace.json"
    workspace = XingshiDesignWorkspace(path)
    workspace.start()
    try:
        state = _prior_native_state(workspace.migration_snapshot()["state"], 0)
    finally:
        workspace.stop()
    root = _prior_formal_native_roots()[0]
    last_good = _approved_successor(root, "1") if valid_successor else root
    damaged = _approved_successor(last_good, "2").model_dump(mode="json")
    damaged["draft_snapshot"]["nodes"][0]["metadata"]["runtime_operation"] = "xingshi.formal.invalid"
    graphs = [damaged, last_good.model_dump(mode="json")]
    if valid_successor:
        graphs.append(root.model_dump(mode="json"))
    state["published_graphs"] = graphs
    state["drafts"] = [{**damaged["draft_snapshot"], "status": "draft"}]
    path.write_text(json.dumps(state, ensure_ascii=False), encoding="utf-8")

    restarted = XingshiDesignWorkspace(path)
    restarted.start()
    try:
        assert restarted.published_graph_for_design(XINGSHI_FORMAL_DEFAULT_DESIGN_ID) == last_good
        assert restarted.migration_snapshot()["state"]["published_graphs"] == graphs
        assert restarted.get_published_graph(last_good.graph_id) == last_good
        with pytest.raises(HubRuntimeError) as captured:
            restarted.get_published_graph(damaged["graph_id"])
        assert captured.value.code == HUB_XINGSHI_DESIGN_WORKSPACE_UNKNOWN
        report = restarted.inspect_upgrade()
        assert not report["supported"] and not report["default_projection_refresh"]
        assert "xingshi.upgrade.unsupported_published_chain" in report["block_reasons"]
    finally:
        restarted.stop()

    stable = XingshiDesignWorkspace(path)
    stable.start()
    try:
        assert stable.published_graph_for_design(XINGSHI_FORMAL_DEFAULT_DESIGN_ID) == last_good
        assert stable.migration_snapshot()["state"]["published_graphs"] == graphs
        candidate = last_good.draft_snapshot.model_dump(mode="json")
        candidate["title"] = "Approved replacement after damaged fixture"
        next_graph = stable.validate_and_publish_governed_candidate(
            candidate, expected_base_graph_hash=last_good.graph_hash,
            proposal_id="approved-fixture-replacement", candidate_sha256="5" * 64, governance_revision=10,
        )
        assert stable.migration_snapshot()["state"]["published_graphs"] == [next_graph.model_dump(mode="json"), *graphs]
        assert stable.published_graph_for_design(XINGSHI_FORMAL_DEFAULT_DESIGN_ID) == next_graph
        with pytest.raises(HubRuntimeError):
            stable.get_published_graph(damaged["graph_id"])
    finally:
        stable.stop()


@pytest.mark.parametrize("change", ["snapshot", "native_metadata", "unlisted_shape", "multiple_roots", "approved_branch"])
def test_unknown_or_ambiguous_native_history_is_rejected_without_overwrite(tmp_path, change) -> None:
    path = tmp_path / "xingshi_workspace.json"
    workspace = XingshiDesignWorkspace(path)
    workspace.start()
    try:
        state = _prior_native_state(workspace.migration_snapshot()["state"], 0)
    finally:
        workspace.stop()
    root = _prior_formal_native_roots()[0]
    if change == "snapshot":
        graph = state["published_graphs"][0]
        graph["draft_snapshot"]["nodes"][0]["prompt_template"] = "Unknown native-looking content"
        graph["graph_hash"] = xsy_canonical_hash(graph["draft_snapshot"])
        state["drafts"] = [{**graph["draft_snapshot"], "status": "draft"}]
    elif change == "native_metadata":
        state["published_graphs"][0]["enabled"] = False
    elif change == "unlisted_shape":
        graph = _prior_formal_native_roots()[2].model_dump(mode="json")
        graph["draft_snapshot"]["view_groups"][0]["included_tables"] = (
            state["published_graphs"][0]["draft_snapshot"]["view_groups"][0]["included_tables"]
        )
        graph["graph_hash"] = xsy_canonical_hash(graph["draft_snapshot"])
        state["published_graphs"] = [graph]
        state["drafts"] = [{**graph["draft_snapshot"], "status": "draft"}]
    elif change == "multiple_roots":
        state["published_graphs"].append(_prior_formal_native_roots()[1].model_dump(mode="json"))
    else:
        first, other = _approved_successor(root, "1"), _approved_successor(root, "2")
        state["published_graphs"] = [first.model_dump(mode="json"), other.model_dump(mode="json"), *state["published_graphs"]]
        state["drafts"] = [first.draft_snapshot.model_copy(
            update={"status": YanxianGraphStatus.DRAFT},
        ).model_dump(mode="json")]
    path.write_text(json.dumps(state, ensure_ascii=False), encoding="utf-8")
    original_bytes = path.read_bytes()
    with pytest.raises(HubRuntimeError) as captured:
        XingshiDesignWorkspace(path).start()
    assert captured.value.code == HUB_XINGSHI_DESIGN_WORKSPACE_INVALID
    assert path.read_bytes() == original_bytes


def test_unselected_approval_with_a_valid_snapshot_hash_stays_inert_and_unsupported(tmp_path) -> None:
    path = tmp_path / "xingshi_workspace.json"
    workspace = XingshiDesignWorkspace(path)
    workspace.start()
    try:
        state = _prior_native_state(workspace.migration_snapshot()["state"], 0)
    finally:
        workspace.stop()
    root = _prior_formal_native_roots()[0]
    unrelated = _approved_successor(root, "2").model_copy(update={
        "draft_snapshot": root.draft_snapshot,
        "graph_hash": root.graph_hash,
        "governance_base_graph_hash": "f" * 64,
    })
    state["published_graphs"].insert(0, unrelated.model_dump(mode="json"))
    path.write_text(json.dumps(state, ensure_ascii=False), encoding="utf-8")

    restarted = XingshiDesignWorkspace(path)
    restarted.start()
    try:
        assert restarted.published_graph_for_design(XINGSHI_FORMAL_DEFAULT_DESIGN_ID) == root
        assert restarted.migration_snapshot()["state"]["published_graphs"] == state["published_graphs"]
        with pytest.raises(HubRuntimeError):
            restarted.get_published_graph(unrelated.graph_id)
        report = restarted.inspect_upgrade()
        assert not report["supported"]
        assert "xingshi.upgrade.unsupported_published_chain" in report["block_reasons"]
    finally:
        restarted.stop()


def test_current_formal_table_inventory_matches_fresh_schema_and_backup_v2(
    tmp_path,
) -> None:
    workspace = XingshiDesignWorkspace(tmp_path / "xingshi_workspace.json")
    workspace.start()
    try:
        state = workspace.snapshot()["state"]
        tables = {item["table_name"]: item for item in state["tables"]}
        assert len(tables) == 60
        assert CURRENT_FORMAL_DATABASE_MIGRATION_VERSION == 6
        assert CURRENT_FORMAL_BACKUP_SCHEMA_VERSION == 2
        assert CURRENT_FORMAL_GRAPH_CONTRACT_VERSION == 4
        assert all(
            table["structure_version"] == CURRENT_FORMAL_GRAPH_CONTRACT_VERSION
            for table in tables.values()
        )

        repository_root = Path(__file__).resolve().parents[2]
        runtime_source = repository_root / "crates" / "yichen-xingshi-runtime" / "src"
        migration_source = (runtime_source / "migration.rs").read_text(encoding="utf-8")
        fresh_schema = (runtime_source / "fresh_schema.sql").read_text(encoding="utf-8")
        migration_sql_files = dict(
            re.findall(
                r'const ([A-Z0-9_]+): &str = include_str!\("([a-z0-9_]+\.sql)"\);',
                migration_source,
            )
        )
        registered_migrations = [
            (int(version), migration_sql_files[constant])
            for version, constant in re.findall(
                r"MigrationDefinition::new\(\s*([0-9]+),\s*([A-Z0-9_]+)\s*\)",
                migration_source,
            )
        ]
        assert registered_migrations == [
            (1, "fresh_schema.sql"),
            (2, "channel_identities_v2.sql"),
            (3, "direct_business_person_v3.sql"),
            (4, "migration_memory_v4.sql"),
            (5, "formal_memory_payload_v5.sql"),
            (6, "formal_chain_calibration_v6.sql"),
        ]
        assert migration_source.count("MigrationDefinition::new") == len(
            registered_migrations
        )
        assert (
            "XINGSHI_FORMAL_DATABASE_MIGRATION_VERSION: u32 = "
            f"{CURRENT_FORMAL_DATABASE_MIGRATION_VERSION};"
        ) in migration_source
        assert registered_migrations[-1][0] == CURRENT_FORMAL_DATABASE_MIGRATION_VERSION
        created_tables_by_version = {
            version: re.findall(
                r"CREATE TABLE yichen_xingshi\.([a-z0-9_]+)",
                (runtime_source / sql_file).read_text(encoding="utf-8"),
            )
            for version, sql_file in registered_migrations
        }
        v4_tables = {
            "formal_memory_history_heads",
            "formal_memory_migration_candidates",
            "formal_memory_migration_sources",
        }
        assert len(created_tables_by_version[1]) == 56
        assert created_tables_by_version[2] == []
        assert created_tables_by_version[3] == []
        assert set(created_tables_by_version[4]) == v4_tables
        assert created_tables_by_version[5] == ["formal_memory_payload_segments"]
        assert created_tables_by_version[6] == []
        created_tables = [
            name for names in created_tables_by_version.values() for name in names
        ]
        migration_tables = set(created_tables)
        assert len(created_tables) == len(migration_tables) == 60
        assert migration_tables == set(tables)
        for retired in (
            "system_log_entries",
            "cognition_query_plans",
            "cognition_related_inputs",
        ):
            assert retired not in migration_tables
        for event_field in (
            "start_memory_ref",
            "cutoff_date",
            "experienced_start_unix_ms",
            "experienced_end_unix_ms",
        ):
            assert event_field in fresh_schema

        relationship_definition = fresh_schema.split(
            "CREATE TABLE yichen_xingshi.relationship_records", 1
        )[1].split(");", 1)[0]
        for retired_column in (
            "person_key",
            "real_name",
            "accounts_json",
            "relation",
            "affinity",
            "impression",
            "important_memories_json",
            "recent_notes",
            "memo",
            "legacy_fields_json",
        ):
            assert not re.search(
                rf"^\s*{retired_column}\s+",
                relationship_definition,
                re.MULTILINE,
            )
        assert "person_id text NOT NULL" in relationship_definition

        backup_source = (runtime_source / "backup.rs").read_text(encoding="utf-8")
        backup_allowlist_match = re.search(
            r"pub const XINGSHI_FORMAL_BACKUP_TABLES: &\[&str\] = &\[(.*?)\];",
            backup_source,
            re.DOTALL,
        )
        assert backup_allowlist_match is not None
        backup_names = re.findall(
            r'"([a-z0-9_.]+)"', backup_allowlist_match.group(1)
        )
        backup_allowlist = set(backup_names)
        assert len(backup_names) == len(backup_allowlist)
        declared_backup = {
            table_name
            for table_name, table in tables.items()
            if table["backup_strategy"] == "Included in the current verified backup set."
        }
        assert {name for name in backup_allowlist if "." not in name} == declared_backup
        assert v4_tables <= declared_backup
        assert any(name.startswith("beichen_governance.") for name in backup_allowlist)
        assert (
            "XINGSHI_JSONL_BACKUP_SCHEMA_VERSION: u32 = "
            f"{CURRENT_FORMAL_BACKUP_SCHEMA_VERSION};"
        ) in backup_source

        for table_name, nature in {
            "formal_memory_history_heads": "state",
            "formal_memory_migration_candidates": "state",
            "formal_memory_migration_sources": "evidence",
            "formal_memory_payload_segments": "evidence",
        }.items():
            table = tables[table_name]
            assert table["data_nature"] == nature
            assert table["is_evidence_layer"] is (nature == "evidence")
            assert table["write_modes"] == ["desktop_host_only"]
            assert table["query_modes"] == []
            assert not table["llm_query_enabled"]
            assert not table["llm_edit_enabled"]
            assert not table["user_edit_enabled"]

        physical = tables["formal_memory_payload_segments"]
        assert "formal_memory_payload_segments" not in declared_backup
        assert "recovered through logical formal-memory" in physical["backup_strategy"]
        assert "not a separate table backup" in physical["backup_strategy"]
        assert "not a semantic table or a disposable cache" in physical["notes"]

        rebuildable = {
            "cognition_fast_map": "cognition_records",
            "relationship_account_bindings": "relationship_records",
            "relationship_person_edges": "relationship_records",
        }
        for table_name, authority in rebuildable.items():
            table = tables[table_name]
            assert table["data_nature"] == "mapping"
            assert table["backup_strategy"].startswith("Derived projection")
            assert authority in table["backup_strategy"]
            assert "not an independent source of truth" in table["notes"]

        current_graph = workspace.published_graph_for_design(
            XINGSHI_FORMAL_DEFAULT_DESIGN_ID
        )
        assert current_graph is not None
        assert current_graph.version == CURRENT_FORMAL_GRAPH_CONTRACT_VERSION
        assert all(
            node.metadata["builtin_version"] == CURRENT_FORMAL_GRAPH_CONTRACT_VERSION
            for node in current_graph.draft_snapshot.nodes
        )
        manual = next(
            item
            for item in state["documents"]
            if item["title"] == "模块二当前正式运行图接口手册"
        )
        assert "测试阶段只使用当前唯一的数据结构和备份格式" in manual["content"]
        assert "不保留旧表、旧字段或旧任务流程" in manual["content"]
    finally:
        workspace.stop()



def test_xingshi_design_export_zip_excludes_records_and_renames_collisions(
    tmp_path,
) -> None:
    workspace = XingshiDesignWorkspace(tmp_path / "xingshi_workspace.json")
    workspace.start()
    try:
        snapshot = workspace.snapshot()
        graph_id = next(
            item["graph_id"]
            for item in snapshot["state"]["published_graphs"]
            if item["source_draft_id"] == snapshot["selected_draft"]["draft_id"]
        )
        first_zip = workspace.export_design_zip(graph_id, tmp_path / "exports")
        second_zip = workspace.export_design_zip(graph_id, tmp_path / "exports")

        assert second_zip.stem.endswith("(1)")
        with zipfile.ZipFile(first_zip) as archive:
            names = set(archive.namelist())
            manifest = json.loads(archive.read("manifest.json"))
            design = json.loads(archive.read("design.json"))
        assert {"manifest.json", "design.json", "README.md"} <= names
        assert manifest["package_kind"] == "xingshi_graph_design"
        assert manifest["contains_personal_data"] is False
        assert "records" not in design
        assert "tables" not in design
        assert design["data_policy"] == "no_records_or_memory_exported"
    finally:
        workspace.stop()



def test_restart_discards_unapproved_draft_content_under_the_current_standard(
    tmp_path,
) -> None:
    path = tmp_path / "xingshi_workspace.json"
    workspace = XingshiDesignWorkspace(path)
    workspace.start()
    initial = workspace.snapshot()["state"]
    draft_id = initial["drafts"][0]["draft_id"]
    published_ids = [item["graph_id"] for item in initial["published_graphs"]]
    workspace.upsert_node(
        draft_id,
        {
            "node_id": "unpublished_user_note",
            "node_type": "free",
            "title": "尚未发布的用户节点",
            "description": "This valid draft edit must remain outside the formal graph.",
        },
    )
    workspace.stop()

    restarted = XingshiDesignWorkspace(path)
    restarted.start()
    try:
        state = restarted.snapshot()["state"]
        persisted_state = json.loads(path.read_text(encoding="utf-8"))
        assert [item["graph_id"] for item in state["published_graphs"]] == published_ids
        assert len(persisted_state["drafts"]) == 1
        assert all(
            item["node_id"] != "unpublished_user_note"
            for item in persisted_state["drafts"][0]["nodes"]
        )
        assert {item["node_id"] for item in state["drafts"][0]["nodes"]} == set(
            XINGSHI_FORMAL_RUNTIME_NODE_IDS
        )
        assert all(
            all(
                node["node_id"] != "unpublished_user_note"
                for node in item["draft_snapshot"]["nodes"]
            )
            for item in state["published_graphs"]
        )
    finally:
        restarted.stop()



def test_governed_canvas_publish_is_atomic_idempotent_and_survives_restart(
    tmp_path,
) -> None:
    path = tmp_path / "xingshi_workspace.json"
    workspace = XingshiDesignWorkspace(path)
    workspace.start()
    try:
        root = workspace.published_graph_for_design(
            XINGSHI_FORMAL_DEFAULT_DESIGN_ID
        )
        assert root is not None
        candidate = root.draft_snapshot.model_dump(mode="json")
        candidate["title"] = "已治理的正式云图"
        candidate["notes"] = "This immutable candidate is governed."
        published = workspace.validate_and_publish_governed_candidate(
            candidate,
            expected_base_graph_hash=root.graph_hash,
            proposal_id="proposal-canvas-1",
            candidate_sha256="a" * 64,
            governance_revision=7,
        )
        revision_after_publish = workspace.snapshot()["state"]["revision"]
        assert published.governance_proposal_id == "proposal-canvas-1"
        assert published.governance_candidate_sha256 == "a" * 64
        assert published.governance_base_graph_hash == root.graph_hash
        assert published.governance_revision == 7
        assert published.version == root.version + 1
        binding = formal_binding_snapshot(published)
        assert binding["graph_hash"] == published.graph_hash
        display_graph = binding["display_graph"]
        assert display_graph["title"] == published.title
        assert {node["node_id"] for node in display_graph["nodes"]} == {
            node.node_id for node in published.draft_snapshot.nodes
        }
        assert {edge["edge_id"] for edge in display_graph["edges"]} == {
            edge.edge_id for edge in published.draft_snapshot.edges
        }
        assert all(
            not {
                "code_text",
                "prompt_template",
                "parameters",
                "callable_tools",
                "metadata",
                "build_cache",
            }
            & node.keys()
            for node in display_graph["nodes"]
        )
        assert all(
            not {"condition", "build_prompt", "build_cache"} & edge.keys()
            for edge in display_graph["edges"]
        )
        assert (
            workspace.published_graph_for_design(
                XINGSHI_FORMAL_DEFAULT_DESIGN_ID
            ).graph_id
            == published.graph_id
        )

        replay = workspace.validate_and_publish_governed_candidate(
            candidate,
            expected_base_graph_hash=root.graph_hash,
            proposal_id="proposal-canvas-1",
            candidate_sha256="a" * 64,
            governance_revision=7,
        )
        assert replay == published
        assert workspace.snapshot()["state"]["revision"] == revision_after_publish

        before_rejected_candidate = path.read_bytes()
        invalid = root.draft_snapshot.model_dump(mode="json")
        invalid["nodes"][0]["metadata"]["runtime_operation"] = (
            "xingshi.formal.invalid"
        )
        with pytest.raises(ValueError, match="canvas_binding_invalid"):
            workspace.validate_and_publish_governed_candidate(
                invalid,
                expected_base_graph_hash=published.graph_hash,
                proposal_id="proposal-canvas-invalid",
                candidate_sha256="b" * 64,
                governance_revision=7,
            )
        assert path.read_bytes() == before_rejected_candidate
    finally:
        workspace.stop()

    restarted = XingshiDesignWorkspace(path)
    restarted.start()
    try:
        selected = restarted.published_graph_for_design(
            XINGSHI_FORMAL_DEFAULT_DESIGN_ID
        )
        assert selected is not None
        assert selected.graph_id == published.graph_id
        assert selected.graph_hash == published.graph_hash
        assert selected.version == published.version
        assert selected.governance_proposal_id == "proposal-canvas-1"
    finally:
        restarted.stop()


def test_governed_canvas_startup_falls_back_to_last_good_verified_graph(tmp_path) -> None:
    path = tmp_path / "xingshi_workspace.json"
    workspace = XingshiDesignWorkspace(path)
    workspace.start()
    try:
        root = workspace.published_graph_for_design(
            XINGSHI_FORMAL_DEFAULT_DESIGN_ID
        )
        assert root is not None
        first_candidate = root.draft_snapshot.model_dump(mode="json")
        first_candidate["title"] = "第一个已治理图"
        first = workspace.validate_and_publish_governed_candidate(
            first_candidate,
            expected_base_graph_hash=root.graph_hash,
            proposal_id="proposal-canvas-first",
            candidate_sha256="c" * 64,
            governance_revision=8,
        )
        second_candidate = first.draft_snapshot.model_dump(mode="json")
        second_candidate["title"] = "第二个已治理图"
        second = workspace.validate_and_publish_governed_candidate(
            second_candidate,
            expected_base_graph_hash=first.graph_hash,
            proposal_id="proposal-canvas-second",
            candidate_sha256="d" * 64,
            governance_revision=8,
        )
        assert second.version == first.version + 1
    finally:
        workspace.stop()

    payload = json.loads(path.read_text(encoding="utf-8"))
    for graph in payload["published_graphs"]:
        if graph["graph_id"] == second.graph_id:
            graph["draft_snapshot"]["nodes"][0]["metadata"][
                "runtime_operation"
            ] = "xingshi.formal.invalid"
    path.write_text(json.dumps(payload, ensure_ascii=False), encoding="utf-8")

    restarted = XingshiDesignWorkspace(path)
    restarted.start()
    try:
        selected = restarted.published_graph_for_design(
            XINGSHI_FORMAL_DEFAULT_DESIGN_ID
        )
        assert selected is not None
        assert selected.graph_id == first.graph_id
        assert selected.graph_hash == first.graph_hash
        assert [
            graph["graph_id"]
            for graph in restarted.snapshot()["state"]["published_graphs"]
            if graph["draft_snapshot"]["nodes"][0]["metadata"].get(
                "builtin_design"
            )
            == XINGSHI_FORMAL_DEFAULT_DESIGN_ID
        ] == [first.graph_id]
        persisted = json.loads(path.read_text(encoding="utf-8"))
        assert [graph["graph_id"] for graph in persisted["published_graphs"]] == [
            second.graph_id,
            first.graph_id,
            root.graph_id,
        ]
    finally:
        restarted.stop()


def test_governed_canvas_startup_ignores_a_version_gap(tmp_path) -> None:
    path = tmp_path / "xingshi_workspace.json"
    workspace = XingshiDesignWorkspace(path)
    workspace.start()
    try:
        root = workspace.published_graph_for_design(
            XINGSHI_FORMAL_DEFAULT_DESIGN_ID
        )
        assert root is not None
        candidate = root.draft_snapshot.model_dump(mode="json")
        candidate["title"] = "跳号不应进入正式链"
        published = workspace.validate_and_publish_governed_candidate(
            candidate,
            expected_base_graph_hash=root.graph_hash,
            proposal_id="proposal-canvas-gap",
            candidate_sha256="e" * 64,
            governance_revision=9,
        )
    finally:
        workspace.stop()

    payload = json.loads(path.read_text(encoding="utf-8"))
    for graph in payload["published_graphs"]:
        if graph["graph_id"] == published.graph_id:
            graph["version"] = root.version + 2
    path.write_text(json.dumps(payload, ensure_ascii=False), encoding="utf-8")

    restarted = XingshiDesignWorkspace(path)
    restarted.start()
    try:
        selected = restarted.published_graph_for_design(
            XINGSHI_FORMAL_DEFAULT_DESIGN_ID
        )
        assert selected is not None
        assert selected.graph_id == root.graph_id
        assert selected.graph_hash == root.graph_hash
    finally:
        restarted.stop()



def test_unsupported_layout_is_rejected_without_overwriting_workspace(
    tmp_path,
) -> None:
    path = tmp_path / "xingshi_workspace.json"
    workspace = XingshiDesignWorkspace(path)
    workspace.start()
    workspace.stop()
    payload = json.loads(path.read_text(encoding="utf-8"))
    payload["workspace_layout_version"] = 999
    path.write_text(json.dumps(payload, ensure_ascii=False), encoding="utf-8")
    before_start = path.read_bytes()

    with pytest.raises(HubRuntimeError) as captured:
        XingshiDesignWorkspace(path).start()

    assert captured.value.code == HUB_XINGSHI_DESIGN_WORKSPACE_INVALID
    assert path.read_bytes() == before_start


def test_edge_type_must_match_both_non_json_ports(tmp_path) -> None:
    workspace = XingshiDesignWorkspace(tmp_path / "xingshi_workspace.json")
    workspace.start()
    try:
        draft_id = workspace.snapshot()["selected_draft"]["draft_id"]
        workspace.upsert_node(
            draft_id,
            {
                "node_id": "typed_text_source",
                "node_type": "free",
                "title": "文本源",
                "description": "Typed source for edge validation.",
                "input_ports": [],
                "output_ports": [
                    {
                        "port_id": "out",
                        "name": "文本",
                        "direction": "output",
                        "data_type": "Text",
                    }
                ],
            },
        )
        workspace.upsert_node(
            draft_id,
            {
                "node_id": "typed_record_target",
                "node_type": "free",
                "title": "记录目标",
                "description": "Typed target for edge validation.",
                "input_ports": [
                    {
                        "port_id": "in",
                        "name": "记录",
                        "direction": "input",
                        "data_type": "Record",
                    }
                ],
                "output_ports": [],
            },
        )

        with pytest.raises(HubRuntimeError) as captured:
            workspace.connect_edge(
                draft_id,
                {
                    "from_node": "typed_text_source",
                    "from_port": "out",
                    "to_node": "typed_record_target",
                    "to_port": "in",
                    "data_type": "Text",
                },
            )
        assert captured.value.code == HUB_XINGSHI_DESIGN_WORKSPACE_INVALID
    finally:
        workspace.stop()


def test_graph_draft_fork_and_delete_store_entries_are_closed(tmp_path) -> None:
    workspace = XingshiDesignWorkspace(tmp_path / "xingshi_workspace.json")
    workspace.start()
    try:
        draft = workspace.snapshot()["selected_draft"]
        denied_calls = (
            lambda: workspace.create_draft(title="second"),
            lambda: workspace.save_draft_as(
                draft["draft_id"],
                title="second",
            ),
            lambda: workspace.save_draft_snapshot_as(
                draft,
                title="second",
            ),
            lambda: workspace.delete_draft(draft["draft_id"]),
        )
        for call in denied_calls:
            with pytest.raises(HubRuntimeError) as captured:
                call()
            assert captured.value.code == HUB_XINGSHI_DESIGN_WORKSPACE_DENIED
        assert len(workspace.list_drafts()) == 1
    finally:
        workspace.stop()


def test_xingshi_design_workspace_protects_evidence_tables(tmp_path) -> None:
    workspace = XingshiDesignWorkspace(tmp_path / "xingshi_workspace.json")
    workspace.start()
    try:
        workspace.upsert_table(
            {
                "table_name": "xsy_test_sequence_memory",
                "display_name": "测试顺序记忆表",
                "purpose": "test evidence table",
                "data_nature": "evidence",
                "logical_views": ["实时上下文库"],
                "storage_backend": "postgresql_target",
                "is_evidence_layer": True,
                "llm_query_enabled": True,
                "llm_edit_enabled": False,
                "user_edit_enabled": True,
                "is_test_table": True,
            }
        )
        workspace.upsert_table(
            {
                "table_name": "xsy_test_event_index",
                "display_name": "测试事件索引表",
                "purpose": "test mapping table",
                "data_nature": "mapping",
                "logical_views": ["映射库群"],
                "storage_backend": "postgresql_target",
                "is_evidence_layer": False,
                "llm_query_enabled": True,
                "llm_edit_enabled": True,
                "user_edit_enabled": True,
                "is_test_table": True,
            }
        )
        with pytest.raises(HubRuntimeError) as captured:
            workspace.insert_record(
                table_name="xsy_test_sequence_memory",
                summary="must fail",
                content={"text": "evidence cannot be edited by LLM"},
                require_llm_edit=True,
            )
        assert captured.value.code == HUB_XINGSHI_DESIGN_WORKSPACE_DENIED

        record = workspace.insert_record(
            table_name="xsy_test_event_index",
            summary="event index candidate",
            content={"event": "test"},
            require_llm_edit=True,
        )
        assert record.table_name == "xsy_test_event_index"
        assert workspace.copy_record_ref(record.record_id)["record_id"] == (
            record.record_id
        )
    finally:
        workspace.stop()


def test_xingshi_yanxian_default_graph_validates_and_publishes(tmp_path) -> None:
    workspace = XingshiDesignWorkspace(tmp_path / "xingshi_workspace.json")
    workspace.start()
    try:
        draft_id = workspace.snapshot()["selected_draft"]["draft_id"]
        validation = workspace.validate_draft(draft_id)
        assert validation.valid
        assert validation.errors == []
        refreshed = workspace.upsert_node(
            draft_id,
            {
                "node_type": "free",
                "title": "审查节点",
                "description": "用于默认图审查。",
            },
        )
        node_id = next(
            item.node_id for item in refreshed.nodes if item.title == "审查节点"
        )
        refreshed = workspace.refresh_node_review(
            draft_id,
            node_id=node_id,
        )
        node = next(item for item in refreshed.nodes if item.node_id == node_id)
        assert "incoming" in node.review_cache
        published = workspace.publish_draft(draft_id)
        assert published.source_draft_id == draft_id
        assert published.graph_hash
    finally:
        workspace.stop()


def test_xingshi_workspace_stores_node_test_result(tmp_path) -> None:
    workspace = XingshiDesignWorkspace(tmp_path / "xingshi_workspace.json")
    workspace.start()
    try:
        draft_id = workspace.snapshot()["selected_draft"]["draft_id"]
        refreshed = workspace.upsert_node(
            draft_id,
            {
                "node_type": "free",
                "title": "测试节点",
                "description": "用于测试缓存。",
            },
        )
        node_id = next(
            item.node_id for item in refreshed.nodes if item.title == "测试节点"
        )
        updated = workspace.store_node_test_result(
            draft_id,
            node_id=node_id,
            output="node test output",
        )
        node = next(item for item in updated.nodes if item.node_id == node_id)
        assert node.test_output_cache == "node test output"
        assert node.last_test_run_at is not None
    finally:
        workspace.stop()


def test_xingshi_mutation_capabilities_are_not_registered_without_governance(
    tmp_path,
) -> None:
    workspace = XingshiDesignWorkspace(tmp_path / "xingshi_workspace.json")
    workspace.start()
    try:
        provider = XingshiCapabilityProvider(workspace)
        registrations = {
            item.definition.capability_id: item for item in provider.load()
        }
        assert {
            "xsy.table.create_draft",
            "xsy.table.apply_declaration",
            "xsy.table.insert",
            "xsy.table.update",
            "xsy.table.delete",
            "xsy.yanxian.upsert_node",
            "xsy.yanxian.connect",
            "xsy.yanxian.publish",
        }.isdisjoint(registrations)
        assert {
            "xsy.table.list",
            "xsy.table.declaration",
            "xsy.table.query",
            "xsy.table.read",
            "xsy.yanxian.snapshot",
            "xsy.yanxian.validate",
        } <= registrations.keys()
    finally:
        workspace.stop()


def test_xingshi_capabilities_project_business_content_only(tmp_path) -> None:
    workspace = XingshiDesignWorkspace(tmp_path / "xingshi_workspace.json")
    workspace.start()
    try:
        workspace.upsert_table(
            {
                "table_name": "research_notes",
                "display_name": "研究笔记",
                "purpose": "保存可复查的研究结论。",
                "data_nature": "knowledge",
                "llm_query_enabled": True,
                "llm_edit_enabled": True,
                "user_edit_enabled": True,
                "recommended_fields": [{"name": "claim", "type": "text"}],
            }
        )
        record = workspace.insert_record(
            table_name="research_notes",
            summary="一个结论",
            content={"claim": "业务正文"},
            source_ref="conversation:example",
        )
        document = workspace.upsert_document(
            {
                "title": "整理手册",
                "purpose": "说明如何整理。",
                "content": "先阅读，再判断。",
            }
        )
        registrations = {
            item.definition.capability_id: item
            for item in XingshiCapabilityProvider(workspace).load()
        }

        tables = registrations["xsy.table.list"].handler.execute(
            {}, None  # type: ignore[arg-type]
        )["tables"]
        table = next(item for item in tables if item["table_name"] == "research_notes")
        assert "structure_version" not in table
        assert "storage_backend" not in table
        assert "created_at" not in table

        declaration = registrations["xsy.table.declaration"].handler.execute(
            {"table_name": "research_notes"},
            None,  # type: ignore[arg-type]
        )["table"]
        assert declaration["recommended_fields"] == [
            {"name": "claim", "type": "text"}
        ]
        assert "backup_strategy" not in declaration
        assert "migration_strategy" not in declaration

        matches = registrations["xsy.table.query"].handler.execute(
            {"table_name": "research_notes", "contains_text": "业务正文"},
            None,  # type: ignore[arg-type]
        )["records"]
        assert matches == [
            {
                "record_id": record.record_id,
                "table_name": "research_notes",
                "summary": "一个结论",
                "source_ref": "conversation:example",
            }
        ]
        full_record = registrations["xsy.table.read"].handler.execute(
            {"record_id": record.record_id},
            None,  # type: ignore[arg-type]
        )["record"]
        assert full_record["content"] == {"claim": "业务正文"}
        assert "updated_at" not in full_record

        documents = registrations["xsy.doc.list"].handler.execute(
            {}, None  # type: ignore[arg-type]
        )["documents"]
        doc_summary = next(item for item in documents if item["doc_id"] == document.doc_id)
        assert "content" not in doc_summary
        assert "storage_path" not in doc_summary
        assert "version" not in doc_summary
        full_document = registrations["xsy.doc.read"].handler.execute(
            {"doc_id": document.doc_id},
            None,  # type: ignore[arg-type]
        )["document"]
        assert full_document["content"] == "先阅读，再判断。"
        assert "updated_at" not in full_document

        graph = registrations["xsy.yanxian.snapshot"].handler.execute(
            {}, None  # type: ignore[arg-type]
        )
        assert set(graph) == {"draft", "published_graphs", "node_types"}
        assert graph["draft"] is not None
        assert "revision" not in graph["draft"]
        assert "updated_at" not in graph["draft"]
        assert all(
            {
                "metadata",
                "build_cache",
                "review_cache",
                "test_output_cache",
                "llm_route",
            }.isdisjoint(node)
            for node in graph["draft"]["nodes"]
        )
        assert all("graph_hash" not in item for item in graph["published_graphs"])
    finally:
        workspace.stop()


class _FakeSystemEventAccess:
    def __init__(self) -> None:
        self.calls: list[dict[str, int]] = []
        self.records: list[dict[str, object]] = [
            {
                "event_ref": "beichen-system-event:" + "a" * 64,
                "event_id": "system-event-1",
                "category": "run.error",
                "message": "failure observed",
            }
        ]

    def query_system_events(self, *, limit=20, cursor=None, filters=None, after_event_ref=None):
        self.calls.append({"limit": limit, "cursor": cursor, "filters": filters,
                           "after_event_ref": after_event_ref})
        return {"records": self.records[:limit], "next_cursor": None,
                "snapshot_end_ref": self.records[0]["event_ref"] if self.records else None}

    def read_system_event(self, event_ref: str) -> dict[str, object]:
        return next(item for item in self.records if item["event_ref"] == event_ref)


def test_xingshi_capability_provider_registers_read_only_design_tools(tmp_path) -> None:
    workspace = XingshiDesignWorkspace(tmp_path / "xingshi_workspace.json")
    system_events = _FakeSystemEventAccess()
    provider = XingshiCapabilityProvider(
        workspace,
        system_event_access=system_events,
    )
    registrations = {item.definition.capability_id: item for item in provider.load()}
    definitions = {
        capability_id: item.definition for capability_id, item in registrations.items()
    }
    assert not {
        "xsy.memory.query",
        "xsy.memory.tool_query",
        "xsy.memory.read",
        "xsy.memory.copy_ref",
        "xsy.archive.query",
        "xsy.archive.tool_query",
        "xsy.archive.read",
    } & definitions.keys()
    system_result = registrations["xsy.system_events.latest"].handler.execute(
        {"limit": 5, "filters": {"run_id": "run-target"}},
        None,  # type: ignore[arg-type]
    )
    assert system_events.calls == [{"limit": 5, "cursor": None,
                                   "filters": {"run_id": "run-target"}, "after_event_ref": None}]
    assert set(system_result) == {"records", "truncated", "next_cursor", "snapshot_end_ref"}
    assert system_result["records"][0] == {
        "event_ref": "beichen-system-event:" + "a" * 64,
        "category": "run.error",
        "event_id": "system-event-1",
        "summary": "failure observed",
    }
    detail = registrations["xsy.system_events.read"].handler.execute(
        {"event_ref": "beichen-system-event:" + "a" * 64},
        None,  # type: ignore[arg-type]
    )
    assert detail == {"event": system_result["records"][0]}
    assert set(definitions["xsy.system_events.read"].input_schema["properties"]) == {
        "event_ref"
    }
    assert set(definitions["xsy.system_events.latest"].input_schema["properties"]) == {
        "limit",
        "cursor", "filters", "after_event_ref",
    }
    assert definitions["xsy.table.list"].side_effect == "read"
    assert "xsy.table.insert" not in definitions
    assert "xsy.yanxian.publish" not in definitions
    assert "xsy.yanxian.create_draft" not in definitions


def test_xingshi_workspace_failure_discloses_only_independent_tools(tmp_path) -> None:
    workspace = XingshiDesignWorkspace(tmp_path / "xingshi_workspace.json")
    capability_ids = {
        item.definition.capability_id
        for item in XingshiCapabilityProvider(
            workspace,
            system_event_access=_FakeSystemEventAccess(),
            workspace_availability_provider=lambda: False,
        ).load()
    }

    assert capability_ids == {
        "xsy.system_events.latest",
        "xsy.system_events.read",
        "xsy.network.search",
        "xsy.text.segment",
    }


def test_system_event_latest_never_injects_large_raw_records(tmp_path) -> None:
    workspace = XingshiDesignWorkspace(tmp_path / "xingshi_workspace.json")
    system_events = _FakeSystemEventAccess()
    system_events.records = [
        {
            "event_ref": f"beichen-system-event:{index:064x}",
            "event_id": f"event-{index}",
            "message": "诊断" * 200_000,
            "payload": {"raw": "x" * 200_000},
        }
        for index in range(20)
    ]
    registration = {
        item.definition.capability_id: item
        for item in XingshiCapabilityProvider(
            workspace,
            system_event_access=system_events,
        ).load()
    }["xsy.system_events.latest"]

    result = registration.handler.execute(
        {"limit": 20},
        None,  # type: ignore[arg-type]
    )

    assert len(result["records"]) <= 20
    assert len(
        json.dumps(
            result,
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ).encode("utf-8")
    ) <= 24_576
    assert all("payload" not in record for record in result["records"])
    assert all("event_id" in record for record in result["records"])
    assert result["truncated"] is True


def test_system_event_tool_cursor_keeps_original_scope_during_query_logging(tmp_path):
    from types import SimpleNamespace
    from core.beichen_hub.system_event_journal import SystemEventJournal

    journal = SystemEventJournal(tmp_path / "events")
    journal.start()
    task_id = "a" * 32
    original = ["run.state.changed", "llm.request.submitting", "hub.response.prepared"]
    for name in original:
        journal.record_operational_event(name=name, severity="info",
                                         source_component="beichen.runtime", payload={"task_id": task_id})
    access = SimpleNamespace(query_system_events=journal.query, read_system_event=journal.read)
    tool = next(item for item in XingshiCapabilityProvider(
        XingshiDesignWorkspace(tmp_path / "workspace.json"), system_event_access=access,
    ).load() if item.definition.capability_id == "xsy.system_events.latest")
    first = tool.handler.execute({"limit": 1, "filters": {"task_id": task_id}}, None)
    journal.record_operational_event(name="tool.execution.requested", severity="info",
                                     source_component="beichen.runtime", payload={"task_id": task_id})
    rest = tool.handler.execute({"cursor": first["next_cursor"]}, None)
    assert [r["name"] for r in first["records"] + rest["records"]] == list(reversed(original))
    assert rest["next_cursor"] is None
    assert "tool.execution.requested" not in repr(rest)
    assert "cursor" in tool.definition.input_schema["properties"]
    assert "offset" not in tool.definition.input_schema["properties"]


def test_xingshi_network_search_is_real_only_and_default_registered(tmp_path) -> None:
    from types import SimpleNamespace

    from .runtime_factories import message_event

    calls = []

    def search(**values):
        calls.append(values)
        row = {"title": "source", "href": "https://example.test"}
        return {
            "success": True,
            "query": values["query"],
            "search_source": "test_real_provider",
            "is_mock": False,
            "result_count": 1,
            "top_5": [row],
            "_full_results": [row],
            "warning": "",
        }

    workspace = XingshiDesignWorkspace(tmp_path / "xingshi_workspace.json")
    registration = {
        item.definition.capability_id: item
        for item in XingshiCapabilityProvider(workspace, search_provider=search).load()
    }["xsy.network.search"]

    event = message_event("xingshi-search:registration")
    context = SimpleNamespace(
        run_id="synthetic-search-run", runtime_generation=1, logical_work_thread=None,
        source=event.source, session=event.session,
    )
    result = registration.handler.execute({"query": "红楼梦", "limit": 5}, context)

    assert registration.definition.side_effect == "read"
    assert result["is_mock"] is False
    assert result["result_count"] == 1
    assert calls == [{"query": "红楼梦", "limit": 5}]


def test_xingshi_text_segment_preserves_utf8_source_offsets(tmp_path) -> None:
    workspace = XingshiDesignWorkspace(tmp_path / "xingshi_workspace.json")
    registration = {
        item.definition.capability_id: item
        for item in XingshiCapabilityProvider(workspace).load()
    }["xsy.text.segment"]

    result = registration.handler.execute(
        {"source_ref": "book.txt", "offset_bytes": 7, "text": "第一行\r\n第二行"},
        None,  # type: ignore[arg-type]
    )

    segment = result["segment"]
    assert result["success"] is True
    assert segment["source_ref"] == "book.txt"
    assert segment["start_offset_bytes"] == 7
    assert segment["end_offset_bytes"] == 7 + len("第一行\r\n第二行".encode("utf-8"))
    assert segment["text"] == "第一行\r\n第二行"
    assert segment["line_count"] == 2
