from __future__ import annotations

import json
from types import SimpleNamespace

import pytest

from core.beichen_hub.xingshi_graph import formal_analysis as formal_analysis_module
from core.beichen_hub.xingshi_graph import (
    formal_task_capabilities as formal_task_capabilities_module,
)
from core.beichen_hub.agent.messages import _bounded_tool_output
from core.beichen_hub.contracts import LogicalWorkThreadRef
from core.beichen_hub.xingshi_graph.notebook_v3 import SQLiteNotebookV3Repository, ThreadLedgerRef
from core.beichen_hub.xingshi_graph.formal_analysis import (
    MAX_FORMAL_MODEL_SOURCE_PAGE_BYTES,
    XingshiFormalArtifactStore,
    XingshiHostBusinessBundleReceipt,
    XingshiFormalTaskKind,
    _build_formal_long_task_prompt,
    _build_evidence_batches,
    _expected_journal_binding,
    _formal_period_window_for_timezone,
    _model_visible_formal_reading_view,
    _sha256_json,
    _sha256_parts,
    _source_ref_alias_maps,
    _target_journal_absence_proof_sha256,
    formal_memory_source_fingerprint_sha256,
    host_business_source_coverage_sha256,
    host_business_source_fingerprint_sha256,
)
from core.beichen_hub.xingshi_graph.formal_task_capabilities import (
    XingshiFormalTaskCapabilityProvider,
)


_NOTEBOOKS = []
_ARTIFACT_STORES = []


def _tracked_artifact_store(directory):
    store = XingshiFormalArtifactStore(directory)
    _ARTIFACT_STORES.append(store)
    return store


@pytest.fixture(autouse=True)
def _stop_fixture_notebooks():
    yield
    try:
        while _NOTEBOOKS:
            _NOTEBOOKS.pop().stop()
    finally:
        while _ARTIFACT_STORES:
            _ARTIFACT_STORES.pop().close()


def _fixture(tmp_path, *, task_kind: str = "daily_event", bridge=None, ledger_ready: bool = True):
    store = _tracked_artifact_store(tmp_path / "formal")
    source_refs = [
        "formal-memory-record-with-a-long-stable-identifier-0001",
        "formal-memory-record-with-a-long-stable-identifier-0002",
    ]
    view = {
        "version": "xingshi.reading.v1",
        "source_kind": "prepared_formal_memory",
        "selected_evidence_batches": [
            {
                "version": "xingshi.evidence_batch.v1",
                "tier": "p0",
                "ordinal": 1,
                "records": [
                    {
                        "fragment_index": 1,
                        "fragment_count": 1,
                        "text": "first memory",
                        "allowed_source_refs": [source_refs[0]],
                        "memory_ref": source_refs[0],
                    }
                ],
            },
            {
                "version": "xingshi.evidence_batch.v1",
                "tier": "p0",
                "ordinal": 2,
                "records": [
                    {
                        "fragment_index": 1,
                        "fragment_count": 1,
                        "text": "second memory",
                        "allowed_source_refs": [source_refs[1]],
                        "memory_ref": source_refs[1],
                    }
                ],
            },
        ],
        "allowed_source_refs": source_refs,
        "available_evidence_refs": [],
        "target_journal_binding": {
            "journal_id": "journal-2026-W35",
            "expected_revision": None,
            "snapshot": None,
        },
    }
    view["view_sha256"] = _sha256_json(view)
    store.save_reading_view(view)
    metadata = {
        "tool_policy": "formal_long_task",
        "workspace_id": "workspace-1",
        "formal_generation": 1,
        "formal_artifact_owner_id": "owner-1",
        "formal_job_id": "job-1",
        "formal_run_id": "formal-run-1",
        "formal_step_id": "formal-step-1",
        "formal_step_kind": task_kind,
        "formal_task_kind": task_kind,
        "formal_period_key": (
            "2026-W35" if task_kind == "weekly_journal" else "2026-09-02"
        ),
        "formal_attempt": 1,
        "formal_input_sha256": "1" * 64,
        "formal_reading_view_sha256": view["view_sha256"],
        "formal_source_manifest_sha256": "2" * 64,
    }
    context = SimpleNamespace(
        run_id="beichen-run-1",
        logical_work_thread=LogicalWorkThreadRef(thread_id="lwt_" + "7" * 32, generation=1),
        root_event=SimpleNamespace(
            actor=SimpleNamespace(external_id="owner-1"),
            source=SimpleNamespace(
                adapter="xingshi_formal",
                metadata=metadata,
            )
        ),
    )
    notebook = SQLiteNotebookV3Repository(tmp_path / "formal-notebook.sqlite3")
    notebook.start()
    _NOTEBOOKS.append(notebook)
    context.notebook_repository = notebook
    ref = ThreadLedgerRef(context.logical_work_thread.thread_id, 1)
    notebook.ensure_thread_container(outbox_id="ready-1", thread_ref=ref, idempotency_key="ready-1", source_run_id=context.run_id)
    if ledger_ready:
        notebook.write_task_current(ref, goal="Formal task source and result review")
        notebook.clear_tasks_current(ref)
    registrations = {
        item.definition.llm_name: item.handler
        for item in XingshiFormalTaskCapabilityProvider(lambda: store, bridge, notebook_repository_provider=lambda: notebook).load()
    }
    return store, context, registrations, source_refs


def _install_relationship_view(
    store,
    context,
    *,
    visible_subjects,
    subject_bindings,
    organizations=None,
):
    view = store.load_reading_view(
        context.root_event.source.metadata["formal_reading_view_sha256"]
    )
    view["formal_table_views"] = {
        "relationships": visible_subjects,
        "organizations": list(organizations or []),
        "organization_memberships": [],
    }
    view["relationship_subject_bindings"] = subject_bindings
    view.pop("view_sha256", None)
    view["view_sha256"] = _sha256_json(view)
    store.save_reading_view(view)
    context.root_event.source.metadata["formal_reading_view_sha256"] = view[
        "view_sha256"
    ]


def test_formal_artifact_workset_is_isolated_and_restartable(tmp_path) -> None:
    store, context, _, _ = _fixture(tmp_path)
    metadata = context.root_event.source.metadata
    view_sha256 = metadata["formal_reading_view_sha256"]

    view = store.load_reading_view(view_sha256)
    view_template = json.loads(json.dumps(view, ensure_ascii=False))
    view["source_kind"] = "caller mutation"
    assert store.load_reading_view(view_sha256)["source_kind"] == (
        "prepared_formal_memory"
    )

    provider = XingshiFormalTaskCapabilityProvider(lambda: store)
    binding = store.ensure_formal_task_binding(context.run_id, metadata)
    provider._reading_workset(
        store,
        {"binding": binding},
    )
    for index in range(store._READING_VIEW_CACHE_LIMIT):
        additional_view = json.loads(
            json.dumps(view_template, ensure_ascii=False)
        )
        additional_view.pop("view_sha256")
        additional_view["cache_test_index"] = index
        additional_view["view_sha256"] = _sha256_json(additional_view)
        store.save_reading_view(additional_view)
        additional_metadata = {**metadata, "formal_reading_view_sha256": additional_view["view_sha256"]}
        additional_binding = store.ensure_formal_task_binding(f"cache-run-{index}", additional_metadata)
        provider._reading_workset(
            store,
            {"binding": additional_binding},
        )
    assert len(store._reading_views) == store._READING_VIEW_CACHE_LIMIT
    assert view_sha256 not in store._reading_views
    assert len(store._material_indexes) <= 64
    assert store.material_resolver(binding).page_count("projected") == 2
    assert store.load_reading_view(view_sha256)["source_kind"] == (
        "prepared_formal_memory"
    )

    def stage_one(state):
        state["staged"]["events"]["event-1"] = {"summary": "persisted"}
        return state

    written = store.mutate_formal_task_state(context.run_id, metadata, stage_one)
    written["staged"]["events"]["event-1"]["summary"] = "caller mutation"
    assert store.load_formal_task_state(context.run_id)["staged"]["events"][
        "event-1"
    ]["summary"] == "persisted"

    restarted = _tracked_artifact_store(store.directory)
    assert restarted.load_reading_view(view_sha256)["source_kind"] == (
        "prepared_formal_memory"
    )
    assert restarted.load_formal_task_state(context.run_id)["staged"]["events"][
        "event-1"
    ]["summary"] == "persisted"


def test_formal_task_stages_rows_and_finishes_from_tool_state(tmp_path) -> None:
    store, context, tools, source_refs = _fixture(tmp_path)
    _, alias_to_ref = _source_ref_alias_maps(source_refs)
    aliases = sorted(alias_to_ref)

    overview = tools["xingshi_formal_source"].execute(
        {"action": "overview"}, context
    )
    assert overview["fillable_tables"] == ["events"]

    table = tools["xingshi_formal_source"].execute(
        {"action": "table", "collection": "events"}, context
    )
    assert table["form"]["title"] == "event row"

    reread = tools["xingshi_formal_source"].execute(
        {"action": "read", "source_alias": aliases[1]}, context
    )
    assert reread["source_alias"] == aliases[1]

    page = tools["xingshi_formal_source"].execute(
        {"action": "page", "page": 1}, context
    )
    assert page["page"] == 1
    staged = tools["xingshi_formal_stage"].execute(
        {
            "action": "upsert",
            "collection": "events",
            "summary": "A meaningful event",
            "source_refs": [aliases[1]],
        },
        context,
    )
    assert staged["counts"]["events"] == 1
    review = tools["xingshi_formal_review"].execute({}, context)
    assert review["finished"] is False
    assert review["staged"]["events"][0]["source_refs"] == [aliases[1]]
    finished = tools["xingshi_formal_finish"].execute({}, context)
    assert finished["decision"] == "completed"
    finished_review = tools["xingshi_formal_review"].execute({}, context)
    assert finished_review["finished"] is True
    assert finished_review["decision"] == "completed"

    state = store.load_formal_task_state("beichen-run-1")
    assert state is not None
    proposal = state["finish"]["proposal"]
    assert proposal["proposal_mode"] == "task_bound_direct"
    assert proposal["self_reflection"] is None
    assert proposal["events"][0]["source_refs"] == [source_refs[1]]
    assert "notes" not in proposal["events"][0]
    assert "score" not in proposal["events"][0]


def test_formal_continuation_copies_progress_and_preserves_lineage(tmp_path) -> None:
    store, source_context, tools, source_refs = _fixture(tmp_path)
    source_context.root_event.source.metadata["formal_continuation_binding_sha256"] = "4" * 64
    _, alias_to_ref = _source_ref_alias_maps(source_refs)
    aliases = sorted(alias_to_ref)
    tools["xingshi_formal_stage"].execute(
        {
            "action": "upsert",
            "collection": "events",
            "summary": "progress before interruption",
            "source_refs": [aliases[0]],
        },
        source_context,
    )

    def add_persisted_auxiliary_progress(state):
        state["cognition_candidates"]["candidate-1"] = {"state": "reviewed"}
        state["reflection_context"] = {"state": "prepared"}
        return state

    store.mutate_formal_task_state(
        "beichen-run-1",
        source_context.root_event.source.metadata,
        add_persisted_auxiliary_progress,
    )
    source_before = json.loads(
        json.dumps(
            store.load_formal_task_state("beichen-run-1"),
            ensure_ascii=False,
        )
    )

    target_metadata = dict(source_context.root_event.source.metadata)
    target_metadata.update(
        {
            "formal_attempt": 2,
            "formal_input_sha256": "3" * 64,
            "formal_continuation_binding_sha256": "4" * 64,
            "formal_continuation_source_beichen_run_id": "beichen-run-1",
        }
    )
    target_context = SimpleNamespace(
        run_id="beichen-run-2",
        root_event=SimpleNamespace(
            source=SimpleNamespace(
                adapter="xingshi_formal",
                metadata=target_metadata,
            )
        ),
    )
    review = tools["xingshi_formal_review"].execute({}, target_context)
    assert review["finished"] is False
    assert review["counts"]["events"] == 1
    target_state = store.load_formal_task_state("beichen-run-2")
    assert target_state is not None
    assert target_state["binding"]["beichen_run_id"] == "beichen-run-2"
    assert target_state["binding"]["formal_attempt"] == 2
    assert target_state["binding"]["formal_input_sha256"] == "3" * 64
    assert target_state["cognition_candidates"] == {
        "candidate-1": {"state": "reviewed"}
    }
    assert target_state["reflection_context"] == {"state": "prepared"}
    assert target_state["continuation_lineage"] == {
        "origin_beichen_run_id": "beichen-run-1",
        "parent_beichen_run_id": "beichen-run-1",
        "continuation_binding_sha256": "4" * 64,
        "source_state_revision": source_before["revision"],
        "source_state_present": True,
    }

    tools["xingshi_formal_stage"].execute(
        {
            "action": "upsert",
            "collection": "events",
            "summary": "progress after interruption",
            "source_refs": [aliases[1]],
        },
        target_context,
    )
    assert store.load_formal_task_state("beichen-run-1") == source_before

    third_metadata = dict(target_metadata)
    third_metadata.update(
        {
            "formal_attempt": 3,
            "formal_input_sha256": "5" * 64,
            "formal_continuation_source_beichen_run_id": "beichen-run-2",
        }
    )
    third_state = store.ensure_formal_task_state(
        "beichen-run-3",
        third_metadata,
    )
    assert third_state["continuation_lineage"]["origin_beichen_run_id"] == (
        "beichen-run-1"
    )
    assert third_state["continuation_lineage"]["parent_beichen_run_id"] == (
        "beichen-run-2"
    )
    assert len(third_state["staged"]["events"]) == 2


def test_formal_continuation_carries_finished_state_without_reopening(tmp_path) -> None:
    store, source_context, tools, _ = _fixture(tmp_path)
    source_context.root_event.source.metadata["formal_continuation_binding_sha256"] = "4" * 64
    assert tools["xingshi_formal_finish"].execute({}, source_context)[
        "decision"
    ] == "noop"
    target_metadata = dict(source_context.root_event.source.metadata)
    target_metadata.update(
        {
            "formal_attempt": 2,
            "formal_input_sha256": "3" * 64,
            "formal_continuation_binding_sha256": "4" * 64,
            "formal_continuation_source_beichen_run_id": "beichen-run-1",
        }
    )
    target_context = SimpleNamespace(
        run_id="beichen-run-2",
        root_event=SimpleNamespace(
            source=SimpleNamespace(
                adapter="xingshi_formal",
                metadata=target_metadata,
            )
        ),
    )

    review = tools["xingshi_formal_review"].execute({}, target_context)

    assert review["finished"] is True
    assert review["decision"] == "noop"
    assert tools["xingshi_formal_finish"].execute({}, target_context)[
        "decision"
    ] == "noop"


def test_formal_continuation_missing_source_starts_empty_but_mismatch_fails(
    tmp_path,
) -> None:
    store, source_context, tools, _ = _fixture(tmp_path)
    target_metadata = dict(source_context.root_event.source.metadata)
    target_metadata.update(
        {
            "formal_attempt": 2,
            "formal_input_sha256": "3" * 64,
            "formal_continuation_binding_sha256": "4" * 64,
            "formal_continuation_source_beichen_run_id": "missing-source",
        }
    )
    missing_state = store.ensure_formal_task_state(
        "beichen-run-2",
        target_metadata,
    )
    assert all(not rows for rows in missing_state["staged"].values())
    assert missing_state["continuation_lineage"]["source_state_present"] is False

    wrong_source_metadata = dict(source_context.root_event.source.metadata)
    wrong_source_metadata["formal_job_id"] = "other-job"
    store.ensure_formal_task_state("wrong-source", wrong_source_metadata)
    mismatch_metadata = dict(target_metadata)
    mismatch_metadata["formal_continuation_source_beichen_run_id"] = "wrong-source"
    with pytest.raises(
        ValueError,
        match="continuation_task_state_mismatch",
    ):
        store.ensure_formal_task_state("beichen-run-3", mismatch_metadata)


@pytest.mark.parametrize(
    "corrupt_state",
    [
        b"{not-json",
        b"\xff\xfe",
    ],
)
def test_formal_continuation_rejects_corrupt_source_state(
    tmp_path,
    corrupt_state: bytes,
) -> None:
    store, source_context, _, _ = _fixture(tmp_path)
    store.ensure_formal_task_state(
        "beichen-run-1",
        source_context.root_event.source.metadata,
    )
    store._formal_task_state_path("beichen-run-1").write_bytes(corrupt_state)
    target_metadata = dict(source_context.root_event.source.metadata)
    target_metadata.update(
        {
            "formal_attempt": 2,
            "formal_input_sha256": "3" * 64,
            "formal_continuation_binding_sha256": "4" * 64,
            "formal_continuation_source_beichen_run_id": "beichen-run-1",
        }
    )
    restarted = _tracked_artifact_store(store.directory)

    with pytest.raises(ValueError, match="task_state_invalid"):
        restarted.ensure_formal_task_state("beichen-run-2", target_metadata)


def test_formal_continuation_rejects_malformed_finished_source_state(
    tmp_path,
) -> None:
    store, source_context, _, _ = _fixture(tmp_path)
    source_state = store.ensure_formal_task_state(
        "beichen-run-1",
        source_context.root_event.source.metadata,
    )
    source_state["finish"] = {}
    store._formal_task_state_path("beichen-run-1").write_text(
        json.dumps(source_state),
        encoding="utf-8",
    )
    target_metadata = dict(source_context.root_event.source.metadata)
    target_metadata.update(
        {
            "formal_attempt": 2,
            "formal_input_sha256": "3" * 64,
            "formal_continuation_binding_sha256": "4" * 64,
            "formal_continuation_source_beichen_run_id": "beichen-run-1",
        }
    )
    restarted = _tracked_artifact_store(store.directory)

    with pytest.raises(ValueError, match="task_state_invalid"):
        restarted.ensure_formal_task_state("beichen-run-2", target_metadata)


def test_formal_finish_tool_does_not_impose_ledger_proof_or_report() -> None:
    finish = next(
        item.definition
        for item in XingshiFormalTaskCapabilityProvider(lambda: None).load()
        if item.definition.llm_name == "xingshi_formal_finish"
    )

    assert "是否使用及研究顺序自主" in finish.description
    assert "封存不是正式表提交" in finish.description
    assert "旧 finished 结果只读兼容" in finish.description
    assert "无需再调用模型生成自然报告" in finish.description


def test_formal_source_pages_are_zero_based_for_production_ordinals(tmp_path) -> None:
    store, context, tools, source_refs = _fixture(tmp_path)
    reading_view = store.load_reading_view(
        context.root_event.source.metadata["formal_reading_view_sha256"]
    )
    assert reading_view is not None
    reading_view["selected_evidence_batches"] = [
        {
            "version": "xingshi.evidence_batch.v1",
            "tier": "p0",
            "ordinal": page + 1,
            "records": [
                {
                    "fragment_index": 1,
                    "fragment_count": 1,
                    "text": f"memory {page}",
                    "allowed_source_refs": [f"{source_refs[0]}-{page}"],
                    "memory_ref": f"{source_refs[0]}-{page}",
                }
            ],
        }
        for page in range(20)
    ]
    reading_view["allowed_source_refs"] = [f"{source_refs[0]}-{page}" for page in range(20)]
    reading_view.pop("view_sha256", None)
    reading_view["view_sha256"] = _sha256_json(reading_view)
    store.save_reading_view(reading_view)
    context.root_event.source.metadata["formal_reading_view_sha256"] = (
        reading_view["view_sha256"]
    )

    overview = tools["xingshi_formal_source"].execute(
        {"action": "overview"}, context
    )
    assert overview["page_count"] == 20
    assert overview["initial_pages"] == [0]

    first = tools["xingshi_formal_source"].execute(
        {"action": "page", "page": 0}, context
    )
    assert first["page"] == 0
    assert first["page_count"] == 20
    assert first["next_page"] == 1
    assert first["has_more"] is True
    assert first["records"][0]["text"] == "memory 0"

    last = tools["xingshi_formal_source"].execute(
        {"action": "page", "page": 19}, context
    )
    assert last["page"] == 19
    assert last["page_count"] == 20
    assert last["next_page"] is None
    assert last["has_more"] is False
    assert last["records"][0]["text"] == "memory 19"
    assert last["notice"] == formal_analysis_module._formal_source_end_notice(whole_source=True)
    assert "来源到末尾本身不是业务完成回执" in last["notice"]
    assert store.load_formal_task_state(context.run_id)["finish"] is None

    after_last = tools["xingshi_formal_source"].execute(
        {"action": "page", "page": 20}, context
    )
    assert after_last == {
        "page": 20,
        "page_count": 20,
        "next_page": None,
        "has_more": False,
        "records": [],
        "notice": formal_analysis_module._formal_source_end_notice(whole_source=True, no_content=True),
    }
    with pytest.raises(ValueError, match="source_page_invalid"):
        tools["xingshi_formal_source"].execute(
            {"action": "page", "page": -1}, context
        )


def test_formal_prompt_explains_flat_stage_upsert() -> None:
    prompt = _build_formal_long_task_prompt(
        SimpleNamespace(
            task_kind=XingshiFormalTaskKind.DAILY_EVENT,
            period_key="2026-09-04",
        ),
        {
            "source_kind": "prepared_formal_memory",
            "selected_evidence_batches": [],
            "allowed_source_refs": [],
            "source_selection": {},
            "target_journal_binding": None,
        },
    )

    assert "action、collection 与表单业务字段处于同一层" in prompt
    assert "不创建 item 包装对象" in prompt
    assert "数组直接用 JSON 数组" in prompt
    assert "action=remove 只撤回当前草案行，不删除已保存的业务记录" in prompt
    assert "page_count=N 时有效页是 0 到 N-1" in prompt
    assert "本任务工具实际返回的记忆或业务记录，不凭普通上文猜写事实" in prompt
    assert "当前任务账可选" in prompt
    assert "是否使用和怎样清理，由你自主决定" in prompt
    assert "它是复查工具，不是强制流程" in prompt
    assert "这是无人值守任务，不请求用户补充信息或等待用户交互" in prompt
    assert "xingshi_formal_finish 形成合法无变更结果" in prompt
    assert "确实无法完成时如实结束，不猜造内容" in prompt
    assert "只表示部分原文未展示" in prompt
    assert "不把缺失内容当作事实" in prompt
    assert "不必另写自然报告" in prompt
    assert "必须至少成功调用一次" not in prompt
    assert "person_relationship_patches" not in prompt
    assert "last_month_plan_review" not in prompt
    assert prompt.index("本任务目标") < prompt.index("初始来源页")


def test_source_selection_summary_stays_bounded_and_page_alias_remains_usable(
    tmp_path,
) -> None:
    store, context, tools, _ = _fixture(tmp_path)
    source_ids = [f"selection-only-{index:03d}" for index in range(250)]
    view = store.load_reading_view(
        context.root_event.source.metadata["formal_reading_view_sha256"]
    )
    view["source_selection"] = {
        "start_at": "2026-09-01T00:00:00+08:00",
        "end_before": "2026-09-02T00:00:00+08:00",
        "source_ids": source_ids,
    }
    view.pop("view_sha256", None)
    view["view_sha256"] = _sha256_json(view)
    store.save_reading_view(view)
    context.root_event.source.metadata["formal_reading_view_sha256"] = view[
        "view_sha256"
    ]

    prompt = _build_formal_long_task_prompt(
        SimpleNamespace(
            task_kind=XingshiFormalTaskKind.DAILY_EVENT,
            period_key="2026-09-04",
        ),
        view,
    )
    assert "source_selection 摘要不是别名" in (
        next(
            item.definition.description
            for item in XingshiFormalTaskCapabilityProvider(lambda: store).load()
            if item.definition.llm_name == "xingshi_formal_source"
        )
    )
    assert all(source_id not in prompt for source_id in source_ids)
    assert '"requested_source_count":250' in prompt
    assert '"selection_applied":true' in prompt
    assert "source_000001" in prompt

    page = tools["xingshi_formal_source"].execute(
        {"action": "page", "page": 0}, context
    )
    alias = page["records"][0]["source_aliases"][0]
    assert alias == "source_000001"
    reread = tools["xingshi_formal_source"].execute(
        {"action": "read", "source_alias": alias}, context
    )
    assert reread["source_alias"] == alias


def test_host_business_batch_is_projected_as_a_readable_source_page(
    tmp_path,
    monkeypatch,
) -> None:
    store = _tracked_artifact_store(tmp_path / "formal")
    batch = _build_evidence_batches(
        [
            {
                "section": "business_journal",
                "record_id": "2026-W36",
                "memory_refs": ["weekly-memory-ref-with-a-long-stable-id"],
                "evidence_refs": [],
                "value": {
                    "journal_id": "2026-W36",
                    "content": "本周已经形成一条应进入月记的新进展。",
                },
            }
        ],
        tier="p0",
    )[0]
    descriptor = store.save_evidence_batch(batch)
    projection_sha256 = "a" * 64
    receipt_sha256 = "b" * 64
    monkeypatch.setattr(
        formal_analysis_module,
        "XingshiFormalPreparePayload",
        lambda **values: SimpleNamespace(**values),
    )
    monkeypatch.setattr(
        formal_analysis_module,
        "prepare_host_business_projection",
        lambda *_args, **_kwargs: {
            "receipt": {
                "projection_policy_id": "xingshi.p0.restricted_reading.v1",
                "projection_ref": f"xingshi-formal-p0:{projection_sha256}",
                "projection_sha256": projection_sha256,
                "receipt_sha256": receipt_sha256,
                "batches": [descriptor],
            }
        },
    )
    target = SimpleNamespace(
        snapshot=None,
        model_dump=lambda **_kwargs: {"snapshot": None},
    )
    bundle = SimpleNamespace(
        bundle_id="bundle-1",
        schema_version=2,
        bundle_sha256="c" * 64,
        source_selection=None,
        model_dump=lambda **_kwargs: {},
    )
    payload = SimpleNamespace(
        run_id="run-1",
        workspace_id="workspace-1",
        task_kind=XingshiFormalTaskKind.MONTHLY_JOURNAL,
        period_key="2026-09",
        timezone_name="Asia/Hong_Kong",
        window_start_unix_ms=_formal_period_window_for_timezone(
            XingshiFormalTaskKind.MONTHLY_JOURNAL, "2026-09", "Asia/Hong_Kong"
        )[0],
        window_end_exclusive_unix_ms=_formal_period_window_for_timezone(
            XingshiFormalTaskKind.MONTHLY_JOURNAL, "2026-09", "Asia/Hong_Kong"
        )[1],
        generation=1,
        supersedes_run_id=None,
        supersession_kind=None,
        source_fingerprint_sha256="d" * 64,
        target_journal_binding=target,
        graph_hash="e" * 64,
        binding_version=1,
        prompt_bundle_hash="f" * 64,
        channel_id="channel-1",
        model_id="model-1",
        route_generation=1,
        business_source_bundle=bundle,
        source_batch_refs=[descriptor["batch_ref"]],
        source_manifest_ref=None,
        source_manifest_sha256=projection_sha256,
        p0_policy_id="xingshi.p0.restricted_reading.v1",
        p0_receipt_sha256=receipt_sha256,
        reflection_task_context=None,
        reflection_evidence_bundle=None,
        relationship_subjects=None,
        formal_table_rows=None,
    )

    reading_view, _, _ = formal_analysis_module.build_frozen_reading_view(
        payload,
        store,
    )
    visible = reading_view["selected_evidence_batches"]

    assert len(visible) == 1
    assert visible[0]["records"][0]["text"]
    prompt = _build_formal_long_task_prompt(payload, reading_view)
    assert '"page_count":1' in prompt
    assert "business_journal" in prompt


def test_host_business_projection_cites_each_upstream_journal_as_one_direct_source(
    tmp_path,
) -> None:
    store = _tracked_artifact_store(tmp_path / "formal")
    upstream_run_id = "xrun_weekly_source_with_a_stable_origin_0001"
    inherited_refs = [
        f"formal-memory-record-{index:04d}" for index in range(1, 260)
    ]
    journal_value = {
        "kind": "weekly",
        "journal_id": "journal-2026-W36",
        "title": "2026 W36",
        "content": "This weekly journal is the direct monthly source.",
        "period_start": "2026-09-01",
        "period_end": "2026-09-06",
        "source_refs": inherited_refs,
        "origin_run_id": upstream_run_id,
        "revision": 1,
    }
    journal = SimpleNamespace(
        journal_id=journal_value["journal_id"],
        origin_run_id=upstream_run_id,
        source_refs=inherited_refs,
        model_dump=lambda **_kwargs: journal_value,
    )
    bundle = SimpleNamespace(
        task_kind=XingshiFormalTaskKind.MONTHLY_JOURNAL,
        period_key="2026-09",
        source_period_keys=["2026-W36"],
        schema_version=2,
        source_weekly_period_keys=[],
        source_monthly_period_keys=[],
        prior_month_period_key=None,
        prior_month_journal=None,
        journals=[journal],
        commit_receipts=[],
        run_receipts=[],
        formal_memory_source_bundle=None,
        bundle_id="xbundle_monthly_2026_09",
        bundle_sha256="a" * 64,
    )
    target = SimpleNamespace(model_dump=lambda **_kwargs: {"snapshot": None})
    payload = SimpleNamespace(
        host_business_bundle=SimpleNamespace(frozen_bundle=bundle),
        source_fingerprint_sha256="b" * 64,
        target_journal_binding=target,
        generation=1,
        supersedes_run_id=None,
        supersession_kind=None,
    )

    result = formal_analysis_module.prepare_host_business_projection(store, payload)
    receipt = result["receipt"]
    assert receipt["allowed_source_refs"] == [upstream_run_id]
    batch = store.load_evidence_batch(receipt["batches"][0]["batch_ref"])
    journal_fragment = next(
        fragment
        for fragment in batch["fragments"]
        if fragment["record_id"] == upstream_run_id
    )
    assert journal_fragment["memory_refs"] == [upstream_run_id]

    projected = formal_analysis_module._model_visible_formal_reading_view(
        {
            "selected_evidence_batches": [
                formal_analysis_module._model_visible_evidence_batch(batch)
            ],
            "allowed_source_refs": receipt["allowed_source_refs"],
        }
    )
    visible_journal = next(
        record
        for page in projected["selected_evidence_batches"]
        for record in page["records"]
        if record.get("content", {}).get("section") == "business_journal"
    )
    assert visible_journal["memory_ref"] == "source_000001"
    assert visible_journal["allowed_source_refs"] == ["source_000001"]
    assert visible_journal["content"]["value"]["source_refs"] == []
    assert "origin_run_id" not in visible_journal["content"]["value"]


def test_monthly_projection_uses_concrete_memory_without_weekly_journals(
    tmp_path,
) -> None:
    store = _tracked_artifact_store(tmp_path / "formal")
    memory_id = "20260904-120000000+0800-0000000001"
    path = SimpleNamespace(
        ingress_domain="conversation",
        stable_endpoint="channel-1",
        activity_scope="workspace",
        model_dump=lambda **_kwargs: {
            "ingress_domain": "conversation",
            "stable_endpoint": "channel-1",
            "activity_scope": "workspace",
        },
    )
    zones = SimpleNamespace(
        path=path,
        source_identity=SimpleNamespace(
            actor={"kind": "human", "display_name_snapshot": "Yichen"}
        ),
        memory_type="conversation.message",
        memory_status=SimpleNamespace(state="complete"),
        relations=[],
        body_parts=[{"text": "本月完成了一个可核验的具体事项。"}],
    )
    member = SimpleNamespace(
        organizer_input_seq=1,
        canonical_memory_id=memory_id,
        memory_revision=1,
        origin_kind="realtime",
        origin_m01_seq=1,
        organizer_input_sha256="a" * 64,
        member_sha256="b" * 64,
        organizer_input=SimpleNamespace(
            origin_m01_seq=1,
            information_id="information-1",
            final_hash="c" * 64,
            journal_content_hash="d" * 64,
            final_standard_information={"external_time": "2026-09-04T12:00:00+08:00"},
            zones=zones,
        ),
    )
    bundle = SimpleNamespace(
        task_kind=XingshiFormalTaskKind.MONTHLY_JOURNAL,
        period_key="2026-09",
        source_period_keys=[],
        schema_version=2,
        source_weekly_period_keys=[],
        source_monthly_period_keys=[],
        prior_month_period_key=None,
        prior_month_journal=None,
        journals=[],
        commit_receipts=[],
        run_receipts=[],
        formal_memory_source_bundle=SimpleNamespace(
            organizer_input_manifest=SimpleNamespace(members=[member])
        ),
        bundle_id="xbundle_monthly_2026_09",
        bundle_sha256="e" * 64,
    )
    target = SimpleNamespace(model_dump=lambda **_kwargs: {"snapshot": None})
    payload = SimpleNamespace(
        host_business_bundle=SimpleNamespace(frozen_bundle=bundle),
        source_fingerprint_sha256="f" * 64,
        target_journal_binding=target,
        generation=1,
        supersedes_run_id=None,
        supersession_kind=None,
    )

    result = formal_analysis_module.prepare_host_business_projection(store, payload)
    receipt = result["receipt"]
    assert receipt["allowed_source_refs"] == [memory_id]
    visible = formal_analysis_module._model_visible_formal_reading_view(
        {
            "selected_evidence_batches": [
                formal_analysis_module._model_visible_evidence_batch(
                    store.load_evidence_batch(descriptor["batch_ref"])
                )
                for descriptor in receipt["batches"]
            ],
            "allowed_source_refs": receipt["allowed_source_refs"],
        }
    )
    records = [
        record
        for batch in visible["selected_evidence_batches"]
        for record in batch["records"]
    ]
    header = next(
        record for record in records if record["content"]["section"] == "business_header"
    )
    memory = next(
        record
        for record in records
        if record["content"]["section"] == "formal_memory_organizer_input"
    )
    assert header["content"]["value"]["upstream_journal_notice"] == (
        "没有周记，可根据具体记忆书写"
    )
    assert header["content"]["value"]["empty_record_notice"] is None
    assert memory["memory_ref"] == "source_000001"
    assert memory["content"]["value"]["content"] == zones.body_parts


@pytest.mark.parametrize(
    ("task_kind", "period_key", "notice"),
    [
        (XingshiFormalTaskKind.MONTHLY_JOURNAL, "2026-09", "没有周记，可根据具体记忆书写"),
        (XingshiFormalTaskKind.YEARLY_JOURNAL, "2026", "没有月记，可根据具体记忆书写"),
    ],
)
def test_period_projection_truthfully_marks_a_completely_empty_source(
    tmp_path,
    task_kind,
    period_key,
    notice,
) -> None:
    store = _tracked_artifact_store(tmp_path / task_kind.value)
    bundle = SimpleNamespace(
        task_kind=task_kind,
        period_key=period_key,
        schema_version=2,
        source_period_keys=[],
        source_weekly_period_keys=[],
        source_monthly_period_keys=[],
        prior_month_period_key=None,
        prior_month_journal=None,
        journals=[],
        commit_receipts=[],
        run_receipts=[],
        formal_memory_source_bundle=SimpleNamespace(
            organizer_input_manifest=SimpleNamespace(members=[])
        ),
        bundle_id=f"xbundle_{task_kind.value}",
        bundle_sha256="a" * 64,
    )
    payload = SimpleNamespace(
        host_business_bundle=SimpleNamespace(frozen_bundle=bundle),
        source_fingerprint_sha256="b" * 64,
        target_journal_binding=SimpleNamespace(
            model_dump=lambda **_kwargs: {"snapshot": None}
        ),
        generation=1,
        supersedes_run_id=None,
        supersession_kind=None,
    )

    receipt = formal_analysis_module.prepare_host_business_projection(store, payload)[
        "receipt"
    ]
    assert receipt["allowed_source_refs"] == []
    batch = store.load_evidence_batch(receipt["batches"][0]["batch_ref"])
    header = next(
        fragment
        for fragment in batch["fragments"]
        if fragment["record_id"].startswith("business-header-")
    )
    assert notice in header["text"]
    assert "围绕当前认识和未来展望自选少量主题" in header["text"]
    assert "不得编造经历、事实或来源" in header["text"]
    assert "不得声称已经读过不存在的周记、月记或具体记忆" in header["text"]


def test_host_business_v2_schema_binds_an_empty_period_memory_bundle() -> None:
    run_id = "monthly-run"
    workspace_id = "workspace-1"
    period_key = "2026-09"
    task_kind = XingshiFormalTaskKind.MONTHLY_JOURNAL
    _, journal_id, _, _ = _expected_journal_binding(task_kind, period_key)
    target = {
        "journal_id": journal_id,
        "expected_revision": None,
        "snapshot_sha256": _sha256_json(None),
        "snapshot": None,
        "absence_proof_sha256": _target_journal_absence_proof_sha256(
            workspace_id=workspace_id,
            task_kind=task_kind,
            period_key=period_key,
            journal_id=journal_id,
        ),
    }
    window_start, window_end = _formal_period_window_for_timezone(
        task_kind,
        period_key,
        "UTC",
    )
    manifest = {
        "m01_cutoff_seq": 0,
        "organizer_input_cutoff_seq": 0,
        "selection_rule_version": 1,
        "members": [],
    }
    manifest["manifest_sha256"] = _sha256_json(manifest)
    memory = {
        "schema_version": 3,
        "bundle_id": "pending",
        "run_id": run_id,
        "workspace_id": workspace_id,
        "task_kind": task_kind.value,
        "period_key": period_key,
        "timezone_name": "UTC",
        "window_start_unix_ms": window_start,
        "window_end_exclusive_unix_ms": window_end,
        "source_fingerprint_sha256": "0" * 64,
        "target_journal_binding": target,
        "organizer_input_manifest": manifest,
        "bundle_sha256": "0" * 64,
    }
    memory["source_fingerprint_sha256"] = formal_memory_source_fingerprint_sha256(
        memory
    )
    memory["bundle_sha256"] = _sha256_json(
        {
            key: value
            for key, value in memory.items()
            if key not in {"bundle_id", "bundle_sha256"}
        }
    )
    memory["bundle_id"] = "xmbundle_" + _sha256_parts(
        run_id,
        period_key,
        memory["bundle_sha256"],
    )
    host = {
        "schema_version": 2,
        "bundle_id": "pending",
        "run_id": run_id,
        "workspace_id": workspace_id,
        "task_kind": task_kind.value,
        "period_key": period_key,
        "source_fingerprint_sha256": "0" * 64,
        "formal_memory_source_fingerprint_sha256": memory[
            "source_fingerprint_sha256"
        ],
        "formal_memory_source_bundle": memory,
        "source_period_keys": [],
        "source_weekly_period_keys": [],
        "source_monthly_period_keys": [],
        "coverage_sha256": host_business_source_coverage_sha256(
            task_kind=task_kind,
            period_key=period_key,
            source_period_keys=[],
            source_weekly_period_keys=[],
            source_monthly_period_keys=[],
        ),
        "trigger_run_id": None,
        "prior_month_period_key": None,
        "prior_month_journal": None,
        "target_journal_binding": target,
        "journals": [],
        "commit_receipts": [],
        "run_receipts": [],
        "bundle_sha256": "0" * 64,
    }
    host["source_fingerprint_sha256"] = host_business_source_fingerprint_sha256(
        host
    )
    host["bundle_sha256"] = _sha256_json(
        {
            key: value
            for key, value in host.items()
            if key not in {"bundle_id", "bundle_sha256"}
            and not (
                key
                in {"source_weekly_period_keys", "source_monthly_period_keys"}
                and not value
            )
        }
    )
    host["bundle_id"] = "xbundle_" + _sha256_parts(
        run_id,
        period_key,
        host["bundle_sha256"],
    )

    receipt = XingshiHostBusinessBundleReceipt.model_validate(host)
    assert receipt.formal_memory_source_bundle is not None
    with pytest.raises(ValueError, match="memory source"):
        XingshiHostBusinessBundleReceipt.model_validate(
            {**host, "formal_memory_source_bundle": None}
        )


def test_daily_event_prompt_preserves_source_and_conversation_boundaries() -> None:
    prompt = _build_formal_long_task_prompt(
        SimpleNamespace(
            task_kind=XingshiFormalTaskKind.DAILY_EVENT,
            period_key="2026-09-04",
        ),
        {
            "source_kind": "formal_memory_bundle",
            "selected_evidence_batches": [],
            "allowed_source_refs": [],
            "formal_table_views": {},
        },
    )

    assert "本地工作与群聊都可能有价值，不按消息数量决定重要性" in prompt
    assert "不要把不同群、不同会话或不相干的相邻话题拼成一条事件" in prompt
    assert "跨来源合并需要确实指向同一件事" in prompt
    assert "每条 source_refs 只保留直接支持该事件叙述的证据" in prompt
    assert "不是逐句取证或把读过的材料全部挂上" in prompt


def test_daily_cognition_prompt_prefers_reusable_learning_over_runtime_noise() -> None:
    prompt = _build_formal_long_task_prompt(
        SimpleNamespace(
            task_kind=XingshiFormalTaskKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE,
            period_key="2026-09-04",
        ),
        {
            "source_kind": "formal_memory_bundle",
            "selected_evidence_batches": [],
            "allowed_source_refs": [],
            "formal_table_views": {},
        },
    )

    assert "价值与伦理判断、感受及经验带来的领悟" in prompt
    assert "临时知识是非个人认知的知识性内容" in prompt
    assert "不同作者或流派的观点" in prompt
    assert "不等于短期安排、待办或未决状态" in prompt
    assert "不要把参数配置、任务进度、工具调用纪实或测试台账本身当作认知或知识" in prompt
    assert "source_refs 可省略，不要求为每句理解寻找出处" in prompt
    assert "每个具体规格、转述或估算都必须" not in prompt


def test_daily_cognition_prompt_explains_candidate_creation_and_old_ref_provenance() -> None:
    prompt = _build_formal_long_task_prompt(
        SimpleNamespace(
            task_kind=XingshiFormalTaskKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE,
            period_key="2026-09-04",
        ),
        {
            "source_kind": "formal_memory_bundle",
            "selected_evidence_batches": [],
            "allowed_source_refs": [],
            "formal_table_views": {},
        },
    )

    assert "按需使用 xingshi_formal_cognition 查询相关旧认知" in prompt
    assert "新候选省略 candidate_alias" in prompt
    assert "只复用工具成功返回的别名，不猜写 ID" in prompt
    assert "它支持 list/read/remove/upsert，没有 overview" in prompt
    assert "本任务冻结表或候选结果中的可信旧记录可以作为 old_refs" in prompt
    assert "版本由工具绑定" in prompt
    assert "不能代替本轮可信行和版本绑定" in prompt
    assert "no_change引用要维持原状的 old_ref" in prompt
    assert "本次根本没有稳定认知候选，可以不填写 cognitions 行" in prompt


def test_cognition_candidate_public_contract_explains_new_upsert_and_old_refs() -> None:
    registration = next(
        item
        for item in XingshiFormalTaskCapabilityProvider(lambda: None).load()
        if item.definition.llm_name == "xingshi_formal_cognition"
    )
    definition = registration.definition
    schema = definition.input_schema
    upsert = next(
        form
        for form in schema["oneOf"]
        if form["properties"]["action"] == {"const": "upsert"}
    )
    stage_registration = next(
        item
        for item in XingshiFormalTaskCapabilityProvider(lambda: None).load()
        if item.definition.llm_name == "xingshi_formal_stage"
    )
    cognition_stage = next(
        form
        for form in stage_registration.definition.input_schema["oneOf"]
        if form["properties"].get("collection") == {"const": "cognitions"}
    )

    assert "无 overview 或独立 describe 工具" in schema["description"]
    assert "具有可信 revision 的冻结表行" in schema[
        "description"
    ]
    assert "新建候选省略 candidate_alias" in upsert[
        "properties"
    ]["candidate_alias"]["description"]
    assert "不得编造 C000001" in upsert["properties"]["candidate_alias"][
        "description"
    ]
    assert "必填" in upsert["properties"]["candidate_statement"][
        "description"
    ]
    assert "快速映射或记忆中的认知 ID 不能代替版本绑定" in cognition_stage[
        "properties"
    ]["old_refs"]["description"]
    assert "四组非空词" in definition.description
    assert "具有可信 revision 的冻结表行" in (
        definition.description
    )


def test_daily_relationship_prompt_keeps_identity_and_organization_boundaries() -> None:
    prompt = _build_formal_long_task_prompt(
        SimpleNamespace(
            task_kind=XingshiFormalTaskKind.DAILY_RELATIONSHIP_AND_ORGANIZATION,
            period_key="2026-09-04",
        ),
        {
            "source_kind": "formal_memory_bundle",
            "selected_evidence_batches": [],
            "allowed_source_refs": [],
            "formal_table_views": {},
        },
    )

    assert "来源、群组、会话、说话者和被提及人物的边界" in prompt
    assert "组织成员通过 person_subject_alias" in prompt
    assert "有向边通过 target_subject_alias" in prompt
    assert "new_local_person=true" in prompt
    assert "人物可以没有任何沟通渠道" in prompt
    assert "不按同名或亲属称谓自行合并身份" in prompt
    assert "不先造一条成员再删" in prompt
    assert "source_refs 可省略，但身份选择器和实际事实依据不可省" in prompt


def test_weekly_prompt_synthesizes_without_weakening_source_claims() -> None:
    prompt = _build_formal_long_task_prompt(
        SimpleNamespace(
            task_kind=XingshiFormalTaskKind.WEEKLY_JOURNAL,
            period_key="2026-W36",
        ),
        {
            "source_kind": "formal_memory_bundle",
            "selected_evidence_batches": [],
            "allowed_source_refs": [],
            "formal_table_views": {},
        },
    )

    assert "按任务给出的周期和时区写作" in prompt
    assert "未观察到不等于没有发生" in prompt
    assert "不是工作报告、聊天摘要或事件清单" in prompt
    assert "以目标周冻结的正式记忆为直接材料" in prompt
    assert "不读取日事件、认知或关系表来替代本周来源" in prompt
    assert "已有日记的事实基线，不是必须继承的措辞和篇幅，也不是新增来源页" in prompt
    assert "整合仍有效的事实与有意义的增量" in prompt
    assert "不因再次整理而扩写" in prompt
    assert "同主题只综合一次，短材料可只写少量自然段" in prompt
    assert "他人经历仍按原来源归因，不改写成北辰亲历" in prompt
    assert "不把他人自述写成诊断或确定的外部事实" in prompt
    assert "即使没有任何具体记忆也必须填写一条周记" in prompt
    assert "不编造经历、人物或成果" in prompt


def test_formal_source_description_exposes_task_table_and_journal_baseline() -> None:
    registrations = XingshiFormalTaskCapabilityProvider(lambda: None).load()
    source = next(
        item.definition
        for item in registrations
        if item.definition.llm_name == "xingshi_formal_source"
    )

    assert "table 返回本链允许集合的可填表单和冻结业务行" in source.description
    assert "journals 表为同周期目标基线" in source.description
    assert "不是本次增量" in source.description
    assert "按需使用冻结来源" in source.description
    assert "仍须读冻结来源页" not in source.description


@pytest.mark.parametrize(
    "task_kind",
    [
        XingshiFormalTaskKind.WEEKLY_JOURNAL,
        XingshiFormalTaskKind.MONTHLY_JOURNAL,
        XingshiFormalTaskKind.YEARLY_JOURNAL,
    ],
)
def test_journal_prompt_cleans_inherited_runtime_narration(
    task_kind: XingshiFormalTaskKind,
) -> None:
    prompt = _build_formal_long_task_prompt(
        SimpleNamespace(task_kind=task_kind, period_key={
            XingshiFormalTaskKind.WEEKLY_JOURNAL: "2026-W36",
            XingshiFormalTaskKind.MONTHLY_JOURNAL: "2026-09",
            XingshiFormalTaskKind.YEARLY_JOURNAL: "2026",
        }[task_kind]),
        {
            "source_kind": "journal_bundle",
            "selected_evidence_batches": [],
            "allowed_source_refs": [],
            "formal_table_views": {},
        },
    )

    assert "任务提示和下级日记不是正文模板" in prompt
    assert "不写表名、页码、来源别名、运行说明、覆盖报告或不越权声明" in prompt
    assert "不需要为了写日记逐句寻找出处" in prompt
    assert "不自动累加旧日记的历史引用" in prompt
    assert "旧基线的 source_refs 不是本轮可读别名" in prompt
    assert "page_count=0 时不要猜别名" in prompt
    assert "source_refs 可省略或填 []" in prompt
    assert "下级日记的整体别名代表该条日记，不复制其内部历史引用" in prompt


def test_monthly_prompt_scales_detail_to_observed_span() -> None:
    prompt = _build_formal_long_task_prompt(
        SimpleNamespace(
            task_kind=XingshiFormalTaskKind.MONTHLY_JOURNAL,
            period_key="2026-09",
        ),
        {
            "source_kind": "journal_bundle",
            "selected_evidence_batches": [],
            "allowed_source_refs": [],
            "formal_table_views": {},
        },
    )

    assert "以已有周记为主要线索" in prompt
    assert "不拼接各周报告" in prompt
    assert "不构成失败，也不是遍读全部原始记忆的理由" in prompt
    assert "需要澄清具体疑问时，才定向读取允许范围内的具体记忆" in prompt
    assert "仅在材料和判断确有需要时回顾上月计划或形成下月计划" in prompt
    assert "不因再次整理而扩写" in prompt
    assert "短材料可只写少量自然段" in prompt
    assert "本任务必须填写一条月记" in prompt
    assert "材料为空也可以诚实写当前认识和未来展望" in prompt
    assert "不把他人自述写成诊断或确定的外部事实" in prompt
    assert "不得制造来源、经历或成果" in prompt


def test_yearly_prompt_treats_monthlies_as_optional_reference_material() -> None:
    prompt = _build_formal_long_task_prompt(
        SimpleNamespace(
            task_kind=XingshiFormalTaskKind.YEARLY_JOURNAL,
            period_key="2026",
        ),
        {
            "source_kind": "journal_bundle",
            "selected_evidence_batches": [],
            "allowed_source_refs": [],
            "formal_table_views": {},
        },
    )

    assert "年记归属今年，回顾上一年、展望今年" in prompt
    assert "以去年已有月记为主要线索" in prompt
    assert "缺少月记不构成失败" in prompt
    assert "不要求为了凑齐年度材料反复扫读周记或原始记忆" in prompt
    assert "有具体疑问时再定向查询允许的下层记录" in prompt
    assert "不要求制定年度计划" in prompt
    assert "本任务必须填写一条年记" in prompt
    assert "回顾材料为空时如实说明，仍可写当下感想与展望" in prompt
    assert "不把单日相似说法写成全年趋势" in prompt
    assert "不得制造来源、经历或成果" in prompt
    assert "不因再次整理而扩写" in prompt


def test_formal_task_noop_is_derived_without_prescribed_tool_order(tmp_path) -> None:
    store, context, tools, _ = _fixture(tmp_path)
    result = tools["xingshi_formal_finish"].execute({}, context)
    assert result["decision"] == "noop"
    assert result["counts"]["events"] == 0
    state = store.load_formal_task_state("beichen-run-1")
    assert state is not None
    assert state["finish"]["proposal"]["events"] == []


@pytest.mark.parametrize(
    ("task_kind", "expected_collections", "forbidden_collection"),
    [
        ("daily_event", ["events"], "cognitions"),
        (
            "daily_cognition_and_temporary_knowledge",
            ["cognitions", "temporary_knowledge"],
            "relationships",
        ),
        (
            "daily_relationship_and_organization",
            ["organization_memberships", "organizations", "relationships"],
            "events",
        ),
        ("weekly_journal", ["journals"], "events"),
        ("monthly_journal", ["journals"], "relationships"),
        ("yearly_journal", ["journals"], "temporary_knowledge"),
    ],
)
def test_each_formal_long_task_exposes_only_its_table_collections(
    tmp_path,
    task_kind,
    expected_collections,
    forbidden_collection,
) -> None:
    _, context, tools, _ = _fixture(tmp_path, task_kind=task_kind)
    overview = tools["xingshi_formal_source"].execute(
        {"action": "overview"}, context
    )
    assert overview["fillable_tables"] == expected_collections
    with pytest.raises(ValueError, match="stage_collection_not_allowed"):
        tools["xingshi_formal_stage"].execute(
            {
                "action": "upsert",
                "collection": forbidden_collection,
                "item": {},
            },
            context,
        )


def test_journal_task_cannot_finish_without_its_required_row(tmp_path) -> None:
    _, context, tools, _ = _fixture(tmp_path, task_kind="weekly_journal")
    with pytest.raises(ValueError, match="required_journal_missing"):
        tools["xingshi_formal_finish"].execute({}, context)


def test_journal_task_with_two_rows_stays_open_for_correction(tmp_path) -> None:
    store, context, tools, _ = _fixture(tmp_path, task_kind="weekly_journal")
    metadata = context.root_event.source.metadata

    def inject_two_rows(state):
        state["staged"]["journals"] = {"first": {}, "second": {}}
        return state

    store.mutate_formal_task_state("beichen-run-1", metadata, inject_two_rows)
    with pytest.raises(ValueError, match="required_journal_missing"):
        tools["xingshi_formal_finish"].execute({}, context)
    state = store.load_formal_task_state("beichen-run-1")
    assert state is not None
    assert state.get("finish") is None


def test_formal_source_reassembles_structured_fragments_with_one_alias(tmp_path) -> None:
    store, context, tools, source_refs = _fixture(tmp_path)
    structured = json.dumps(
        {
            "kind": "conversation",
            "body": "complete semantic memory",
            "source_refs": [source_refs[0]],
        },
        ensure_ascii=False,
        separators=(",", ":"),
    )
    split = len(structured) // 2
    view = store.load_reading_view(
        context.root_event.source.metadata["formal_reading_view_sha256"]
    )
    view["selected_evidence_batches"][0]["records"] = [
        {
            "fragment_index": index,
            "fragment_count": 2,
            "text": text,
            "allowed_source_refs": [source_refs[0]],
            "memory_ref": source_refs[0],
        }
        for index, text in enumerate((structured[:split], structured[split:]), start=1)
    ]
    view.pop("view_sha256", None)
    view["view_sha256"] = _sha256_json(view)
    store.save_reading_view(view)
    context.root_event.source.metadata["formal_reading_view_sha256"] = view["view_sha256"]

    projected = _model_visible_formal_reading_view(view)
    projected_record = projected["selected_evidence_batches"][0]["records"][0]
    alias = projected_record["allowed_source_refs"][0]
    assert projected_record["content"]["body"] == "complete semantic memory"
    assert projected_record["content"]["source_refs"] == [alias]
    assert "source_fragment_index" not in projected_record
    assert "source_fragment_count" not in projected_record

    page = tools["xingshi_formal_source"].execute(
        {"action": "page", "page": 0}, context
    )
    assert page["records"] == [
        {
            "source_aliases": [alias],
            "content": projected_record["content"],
        }
    ]
    reread = tools["xingshi_formal_source"].execute(
        {"action": "read", "source_alias": alias}, context
    )
    assert reread["records"][0]["content"] == projected_record["content"]
    assert "source_fragment_index" not in reread["records"][0]
    assert "source_fragment_count" not in reread["records"][0]


def test_large_structured_source_preview_and_explicit_rereads_stay_complete_and_inline(
    tmp_path,
    monkeypatch,
) -> None:
    store, context, tools, source_refs = _fixture(tmp_path)
    structured = json.dumps(
        {
            "kind": "conversation",
            "body": "complete semantic memory " + ("x" * 50_000),
            "source_refs": [source_refs[0]],
        },
        ensure_ascii=False,
        separators=(",", ":"),
    )
    split = len(structured) // 2
    view = store.load_reading_view(
        context.root_event.source.metadata["formal_reading_view_sha256"]
    )
    view["selected_evidence_batches"] = [
        {
            "version": "xingshi.evidence_batch.v1",
            "tier": "p0",
            "ordinal": 1,
            "records": [
                {
                    "fragment_index": index,
                    "fragment_count": 2,
                    "text": text,
                    "allowed_source_refs": [source_refs[0]],
                    "memory_ref": source_refs[0],
                }
                for index, text in enumerate(
                    (structured[:split], structured[split:]), start=1
                )
            ],
        }
    ]
    view.pop("view_sha256", None)
    view["view_sha256"] = _sha256_json(view)
    store.save_reading_view(view)
    context.root_event.source.metadata["formal_reading_view_sha256"] = view[
        "view_sha256"
    ]

    projection_calls = 0
    original_projection = formal_task_capabilities_module._model_visible_formal_value

    def counted_projection(value, **kwargs):
        nonlocal projection_calls
        projection_calls += 1
        return original_projection(value, **kwargs)

    monkeypatch.setattr(
        formal_task_capabilities_module,
        "_model_visible_formal_value",
        counted_projection,
    )

    overview = tools["xingshi_formal_source"].execute(
        {"action": "overview"}, context
    )
    page_records = []
    for page_number in range(overview["page_count"]):
        page = tools["xingshi_formal_source"].execute(
            {"action": "page", "page": page_number}, context
        )
        assert _bounded_tool_output(page) == page
        page_records.extend(page["records"])

    alias = page_records[0]["source_aliases"][0]
    assert page_records[0]["content"]["projection_kind"] == "head_tail"
    assert page_records[0]["content"]["complete"] is False
    implicit = tools["xingshi_formal_source"].execute({"action": "read", "source_alias": alias}, context)
    assert implicit["status"] == "too_long"
    assert implicit["records"] == []
    reread_records = []
    read_page = 0
    while True:
        reread = tools["xingshi_formal_source"].execute(
            {"action": "read", "source_alias": alias, "page": read_page}, context
        )
        assert _bounded_tool_output(reread) == reread
        assert len(
            json.dumps(
                reread,
                ensure_ascii=False,
                sort_keys=True,
                separators=(",", ":"),
            ).encode("utf-8")
        ) <= MAX_FORMAL_MODEL_SOURCE_PAGE_BYTES
        reread_records.extend(reread["records"])
        if reread["next_page"] is None:
            break
        read_page = reread["next_page"]

    assert len(reread_records) > 1
    assert all(record["content_serialized_json"] is True for record in reread_records)
    assert all("source_fragment_index" not in record for record in reread_records)
    assert all("source_fragment_count" not in record for record in reread_records)
    rebuilt = json.loads("".join(record["text"] for record in reread_records))
    assert rebuilt["body"].startswith("complete semantic memory ")
    assert rebuilt["source_refs"] == [alias]
    repeated = tools["xingshi_formal_source"].execute(
        {"action": "read", "source_alias": alias, "page": 0}, context
    )
    assert repeated["records"] == reread_records[: len(repeated["records"])]
    repeated["records"][0]["text"] = "caller mutation"
    assert tools["xingshi_formal_source"].execute(
        {"action": "read", "source_alias": alias, "page": 0}, context
    )["records"][0]["text"] != "caller mutation"
    assert projection_calls == 1


def test_cognition_stage_derives_create_and_retire_transaction_rows(tmp_path) -> None:
    store, context, tools, source_refs = _fixture(
        tmp_path,
        task_kind="daily_cognition_and_temporary_knowledge",
    )
    _, alias_to_ref = _source_ref_alias_maps(source_refs)
    source_alias = sorted(alias_to_ref)[0]
    tools["xingshi_formal_source"].execute({"action": "page", "page": 1}, context)
    tools["xingshi_formal_stage"].execute(
        {
            "action": "upsert",
            "collection": "cognitions",
            "item": {
                "operation": "create",
                "old_refs": [],
                "outputs": [
                    {
                        "content": "Stable reusable insight",
                        "source_refs": [source_alias],
                    }
                ],
                "judgment": "create",
            },
        },
        context,
    )
    tools["xingshi_formal_review"].execute({}, context)
    tools["xingshi_formal_finish"].execute({}, context)

    state = store.load_formal_task_state("beichen-run-1")
    assert state is not None
    proposal = state["finish"]["proposal"]
    assert len(proposal["cognitions"]) == 1
    assert "cognition_fast_map" not in proposal
    assert {row["operations"][0]["kind"] for row in proposal["cognition_revisions"]} == {
        "create",
    }
    assert proposal["cognitions"][0]["source_refs"] == [source_refs[0]]
    payload = proposal["cognitions"][0]["payload"]
    for field in ("notes", "score", "tags", "short_summary", "domain", "action_hint"):
        assert field not in payload


def test_temporary_cognition_workspace_refreshes_four_independent_channels(
    tmp_path,
) -> None:
    class Bridge:
        def __init__(self) -> None:
            self.calls = []

        def request(self, run_id, operation, payload):
            self.calls.append((run_id, operation, payload))
            result = {
                "schema_version": 1,
                "formal_run_id": payload["formal_run_id"],
                "formal_step_id": payload["formal_step_id"],
                "source_manifest_sha256": payload["source_manifest_sha256"],
                "source_refs": payload["source_refs"],
                "candidate": {
                    key: payload[key]
                    for key in (
                        "candidate_statement",
                        "synonym_terms",
                        "near_synonym_terms",
                        "antonym_or_reverse_terms",
                        "tags",
                    )
                },
                "channel_counts": {
                    "tag": 1,
                    "synonym": 1,
                    "near_synonym": 1,
                    "antonym_or_reverse": 1,
                },
                "cognitions": [
                    {
                        "cognition": {
                            "cognition_id": "cognition-old",
                            "content": "Existing full cognition.",
                            "notes": "Existing boundary notes.",
                            "score": 70,
                            "tags": ["method"],
                            "revision": 4,
                        },
                        "channels": [
                            "tag",
                            "synonym",
                            "near_synonym",
                            "antonym_or_reverse",
                        ],
                        "synonym_score_micros": 900_000,
                        "near_synonym_score_micros": 800_000,
                        "antonym_or_reverse_score_micros": 700_000,
                    }
                ],
            }
            return result

    bridge = Bridge()
    store, context, tools, source_refs = _fixture(
        tmp_path,
        task_kind="daily_cognition_and_temporary_knowledge",
        bridge=bridge,
    )
    _, alias_to_ref = _source_ref_alias_maps(source_refs)
    source_alias = sorted(alias_to_ref)[0]
    prepared = tools["xingshi_formal_cognition"].execute(
        {
            "action": "upsert",
            "candidate_statement": "A candidate insight",
            "synonym_terms": ["same"],
            "near_synonym_terms": ["near"],
            "antonym_or_reverse_terms": ["reverse"],
            "tags": ["method"],
            "source_refs": [source_alias],
        },
        context,
    )
    assert prepared["candidate_alias"] == "C000001"
    assert prepared["source_refs"] == [source_alias]
    assert prepared["cognitions"][0]["channels"] == [
        "tag",
        "synonym",
        "near_synonym",
        "antonym_or_reverse",
    ]
    assert bridge.calls[0][0:2] == (
        "beichen-run-1",
        "xingshi.formal.task_bound.cognition.prepare",
    )
    assert bridge.calls[0][2]["source_refs"] == [source_refs[0]]

    cached = tools["xingshi_formal_cognition"].execute(
        {
            "action": "upsert",
            "candidate_statement": "A candidate insight",
            "synonym_terms": ["same"],
            "near_synonym_terms": ["near"],
            "antonym_or_reverse_terms": ["reverse"],
            "tags": ["method"],
            "source_refs": [source_alias],
        },
        context,
    )
    assert cached["candidate_alias"] == "C000001"
    assert len(bridge.calls) == 1

    refreshed = tools["xingshi_formal_cognition"].execute(
        {
            "action": "upsert",
            "candidate_alias": "C000001",
            "candidate_statement": "A refined candidate insight",
            "synonym_terms": ["same-2"],
            "near_synonym_terms": ["near-2"],
            "antonym_or_reverse_terms": ["reverse-2"],
            "tags": ["method-2"],
            "source_refs": [source_alias],
        },
        context,
    )
    assert refreshed["candidate_alias"] == "C000001"
    listed = tools["xingshi_formal_cognition"].execute({"action": "list"}, context)
    assert len(listed["candidates"]) == 1
    read = tools["xingshi_formal_cognition"].execute(
        {"action": "read", "candidate_alias": "C000001"}, context
    )
    assert read["candidate"]["candidate_statement"] == "A refined candidate insight"
    assert not any(
        "hash" in key or "sha256" in key
        for key in json.dumps(read, ensure_ascii=False).split('"')[1::2]
    )
    state = store.load_formal_task_state("beichen-run-1")
    assert state is not None
    stored_result = state["cognition_candidates"]["C000001"]["result"]
    assert set(stored_result) == {
        "candidate",
        "source_refs",
        "channel_counts",
        "cognitions",
    }

    without_sources = tools["xingshi_formal_cognition"].execute(
        {
            "action": "upsert",
            "candidate_statement": "An optional-source candidate",
            "synonym_terms": ["same"],
            "near_synonym_terms": ["near"],
            "antonym_or_reverse_terms": ["reverse"],
            "tags": ["method"],
        },
        context,
    )
    assert without_sources["source_refs"] == []
    assert bridge.calls[-1][2]["source_refs"] == []
    assert without_sources["cognitions"][0]["channels"] == [
        "tag", "synonym", "near_synonym", "antonym_or_reverse",
    ]

    tools["xingshi_formal_stage"].execute(
        {
            "action": "upsert",
            "collection": "cognitions",
            "item": {
                "operation": "no_change",
                    "old_refs": [{"cognition_id": "cognition-old"}],
                "outputs": [],
                "judgment": "keep the existing cognition",
            },
        },
        context,
    )
    tools["xingshi_formal_finish"].execute({}, context)
    state = store.load_formal_task_state("beichen-run-1")
    assert state is not None
    revision = state["finish"]["proposal"]["cognition_revisions"][0]
    assert revision["operations"][0]["kind"] == "no_change"


def test_temporary_cognition_too_broad_error_is_not_rewritten(tmp_path) -> None:
    class Bridge:
        def request(self, run_id, operation, payload):
            raise RuntimeError(
                "xingshi.formal.task_bound_cognition_query_too_broad"
            )

    _, context, tools, source_refs = _fixture(
        tmp_path,
        task_kind="daily_cognition_and_temporary_knowledge",
        bridge=Bridge(),
    )
    _, alias_to_ref = _source_ref_alias_maps(source_refs)
    with pytest.raises(
        RuntimeError,
        match="xingshi.formal.task_bound_cognition_query_too_broad",
    ):
        tools["xingshi_formal_cognition"].execute(
            {
                "action": "upsert",
                "candidate_statement": "A broad candidate",
                "synonym_terms": ["same"],
                "near_synonym_terms": ["near"],
                "antonym_or_reverse_terms": ["reverse"],
                "tags": ["method"],
                "source_refs": [sorted(alias_to_ref)[0]],
            },
            context,
        )


def test_relationship_sparse_patch_does_not_copy_omitted_fields(
    tmp_path,
) -> None:
    store, context, tools, source_refs = _fixture(
        tmp_path,
        task_kind="daily_relationship_and_organization",
    )
    view = store.load_reading_view(
        context.root_event.source.metadata["formal_reading_view_sha256"]
    )
    record = {
        "record_id": "relationship-existing",
        "person_id": "PID_00000000000000000000000001",
        "revision": 4,
        "objective_identity_attributes": {"real_name": "Known Person"},
        "channel_identity_index": {"qq": "10001"},
        "objective_relationships": ["known colleague"],
        "subjective_relationships": ["trusted"],
        "subjective_affinity": 42,
        "knowledge_and_experiences": ["shared project"],
        "long_term_summary": "A known and trusted colleague.",
        "temporary_notes": "old note",
        "person_relationships": [],
    }
    view["formal_table_views"] = {
        "relationships": [{
            "subject_alias": "P000001",
            "names": ["Known Person"],
            "channel_identities": [
                {
                    "channel_alias": "C000001",
                    "identity_hint": "10001",
                    "attached": True,
                },
                {
                    "channel_alias": "C000002",
                    "identity_hint": "10002",
                    "attached": False,
                },
            ],
            "existing_person": True,
            "can_stage_relationship": True,
            "current_values": {
                key: value
                for key, value in record.items()
                if key not in {"record_id", "person_id", "revision", "channel_identity_index"}
            },
        }]
    }
    view["relationship_subject_bindings"] = {
        "P000001": {
            "candidate_id": "candidate-known",
            "person_id": record["person_id"],
            "expected_revision": record["revision"],
            "channel_identity_index": {"qq": "10001", "qq-alt": "10002"},
            "current_channel_identity_index": record["channel_identity_index"],
            "channel_identity_aliases": {
                "C000001": {"key": "qq", "value": "10001", "attached": True},
                "C000002": {"key": "qq-alt", "value": "10002", "attached": False},
            },
        }
    }
    view.pop("view_sha256", None)
    view["view_sha256"] = _sha256_json(view)
    store.save_reading_view(view)
    context.root_event.source.metadata["formal_reading_view_sha256"] = view["view_sha256"]
    _, alias_to_ref = _source_ref_alias_maps(source_refs)
    source_alias = sorted(alias_to_ref)[0]

    table = tools["xingshi_formal_source"].execute(
        {"action": "table", "collection": "relationships"}, context
    )
    assert len(table["current_rows"]) == 1
    subject_alias = table["current_rows"][0]["subject_alias"]
    assert table["current_rows"][0]["can_stage_relationship"] is True
    assert table["current_rows"][0]["current_values"][
        "objective_relationships"
    ] == ["known colleague"]
    tools["xingshi_formal_stage"].execute(
        {
            "action": "upsert",
            "collection": "relationships",
            "item": {
                "subject_alias": subject_alias,
                "temporary_notes": "new evidence-backed note",
                "channel_identity_patches": [
                    {"operation": "upsert", "channel_alias": "C000002"}
                ],
                "source_refs": [source_alias],
            },
        },
        context,
    )
    tools["xingshi_formal_finish"].execute({}, context)

    state = store.load_formal_task_state("beichen-run-1")
    assert state is not None
    relationship = state["finish"]["proposal"]["relationships"][0]
    assert relationship["person_id"] == record["person_id"]
    assert relationship["expected_revision"] == 4
    assert "objective_relationships" not in relationship
    assert relationship["temporary_notes"] == "new evidence-backed note"
    assert relationship["channel_identity_patches"] == [
        {
            "operation": "upsert",
            "channel_identity": {"key": "qq-alt", "value": "10002"},
        }
    ]
    assert "channel_identity_index" not in relationship
    assert "person_relationships" not in relationship


def test_membership_requires_a_committable_person_and_organization(tmp_path) -> None:
    store, context, tools, source_refs = _fixture(
        tmp_path,
        task_kind="daily_relationship_and_organization",
    )
    _install_relationship_view(
        store,
        context,
        visible_subjects=[
            {
                "subject_alias": "P000001",
                "names": ["New Person"],
                "channel_identities": [
                    {
                        "channel_alias": "C000001",
                        "identity_hint": "10001",
                        "attached": False,
                    }
                ],
                "existing_person": False,
                "can_stage_relationship": True,
                "current_values": {},
            }
        ],
        subject_bindings={
            "P000001": {
                "candidate_id": "candidate-new",
                "person_id": None,
                "expected_revision": None,
                "channel_identity_index": {"qq-account": "10001"},
                "current_channel_identity_index": {},
                "channel_identity_aliases": {
                    "C000001": {
                        "key": "qq-account",
                        "value": "10001",
                        "attached": False,
                    }
                },
            }
        },
    )
    _, alias_to_ref = _source_ref_alias_maps(source_refs)
    source_alias = sorted(alias_to_ref)[0]
    organization_id = tools["xingshi_formal_stage"].execute(
        {
            "action": "upsert",
            "collection": "organizations",
            "organization_kind": "company",
            "title": "Example Company",
            "source_refs": [source_alias],
        },
        context,
    )["item_key"]

    with pytest.raises(
        ValueError,
        match="membership_person_requires_relationship",
    ):
        tools["xingshi_formal_stage"].execute(
            {
                "action": "upsert",
                "collection": "organization_memberships",
                "operation": "upsert",
                "organization_id": organization_id,
                "person_subject_alias": "P000001",
                "relation_label": "member",
                "source_refs": [source_alias],
            },
            context,
        )

    tools["xingshi_formal_stage"].execute(
        {
            "action": "upsert",
            "collection": "relationships",
            "subject_alias": "P000001",
            "objective_identity_attributes": {},
            "objective_relationships": [],
            "subjective_relationships": [],
            "subjective_affinity": 0,
            "knowledge_and_experiences": [],
            "long_term_summary": "A newly recorded person.",
            "source_refs": [source_alias],
        },
        context,
    )
    tools["xingshi_formal_stage"].execute(
        {
            "action": "upsert",
            "collection": "organization_memberships",
            "operation": "upsert",
            "organization_id": organization_id,
            "person_subject_alias": "P000001",
            "relation_label": "member",
            "source_refs": [source_alias],
        },
        context,
    )
    tools["xingshi_formal_review"].execute({}, context)
    tools["xingshi_formal_finish"].execute({}, context)

    proposal = store.load_formal_task_state("beichen-run-1")["finish"]["proposal"]
    assert len(proposal["relationships"]) == 1
    assert proposal["organization_memberships"][0]["person_channel_identity"] == {
        "key": "qq-account",
        "value": "10001",
    }


def test_membership_dependency_is_rechecked_after_relationship_removal(tmp_path) -> None:
    store, context, tools, source_refs = _fixture(
        tmp_path,
        task_kind="daily_relationship_and_organization",
    )
    _install_relationship_view(
        store,
        context,
        visible_subjects=[
            {
                "subject_alias": "P000001",
                "names": ["New Person"],
                "channel_identities": [
                    {
                        "channel_alias": "C000001",
                        "identity_hint": "10001",
                        "attached": False,
                    }
                ],
                "existing_person": False,
                "can_stage_relationship": True,
                "current_values": {},
            }
        ],
        subject_bindings={
            "P000001": {
                "candidate_id": "candidate-new",
                "person_id": None,
                "expected_revision": None,
                "channel_identity_index": {"qq-account": "10001"},
                "current_channel_identity_index": {},
                "channel_identity_aliases": {
                    "C000001": {
                        "key": "qq-account",
                        "value": "10001",
                        "attached": False,
                    }
                },
            }
        },
    )
    _, alias_to_ref = _source_ref_alias_maps(source_refs)
    source_alias = sorted(alias_to_ref)[0]
    organization_id = tools["xingshi_formal_stage"].execute(
        {
            "action": "upsert",
            "collection": "organizations",
            "organization_kind": "company",
            "title": "Example Company",
            "source_refs": [source_alias],
        },
        context,
    )["item_key"]
    relationship = tools["xingshi_formal_stage"].execute(
        {
            "action": "upsert",
            "collection": "relationships",
            "subject_alias": "P000001",
            "objective_identity_attributes": {},
            "objective_relationships": [],
            "subjective_relationships": [],
            "subjective_affinity": 0,
            "knowledge_and_experiences": [],
            "long_term_summary": "A newly recorded person.",
            "source_refs": [source_alias],
        },
        context,
    )
    tools["xingshi_formal_stage"].execute(
        {
            "action": "upsert",
            "collection": "organization_memberships",
            "operation": "upsert",
            "organization_id": organization_id,
            "person_subject_alias": "P000001",
            "relation_label": "member",
            "source_refs": [source_alias],
        },
        context,
    )

    removed = tools["xingshi_formal_stage"].execute(
        {
            "action": "remove",
            "collection": "relationships",
            "item_key": relationship["item_key"],
        },
        context,
    )
    assert removed["removed"] is True
    state = store.load_formal_task_state("beichen-run-1")
    assert state is not None
    assert state["staged"]["relationships"] == {}
    assert len(state["staged"]["organization_memberships"]) == 1

    with pytest.raises(
        ValueError,
        match="membership_person_requires_relationship",
    ):
        tools["xingshi_formal_review"].execute({}, context)
    with pytest.raises(
        ValueError,
        match="membership_person_requires_relationship",
    ):
        tools["xingshi_formal_finish"].execute({}, context)
    state = store.load_formal_task_state("beichen-run-1")
    assert state is not None
    assert state["finish"] is None


def test_membership_uses_saved_person_identity_independently_of_channels(tmp_path) -> None:
    store, context, tools, source_refs = _fixture(
        tmp_path,
        task_kind="daily_relationship_and_organization",
    )
    _install_relationship_view(
        store,
        context,
        visible_subjects=[
            {
                "subject_alias": "P000001",
                "names": ["Known Person"],
                "channel_identities": [
                    {
                        "channel_alias": "C000001",
                        "identity_hint": "new-value",
                        "attached": False,
                    },
                    {
                        "channel_alias": "C000002",
                        "identity_hint": "current-value",
                        "attached": True,
                    },
                ],
                "existing_person": True,
                "can_stage_relationship": True,
                "current_values": {},
            }
        ],
        subject_bindings={
            "P000001": {
                "candidate_id": "candidate-known",
                "person_id": "PID_00000000000000000000000001",
                "expected_revision": 4,
                "channel_identity_index": {
                    "account-a": "new-value",
                    "account-z": "current-value",
                },
                "current_channel_identity_index": {
                    "account-z": "current-value",
                },
                "channel_identity_aliases": {
                    "C000001": {
                        "key": "account-a",
                        "value": "new-value",
                        "attached": False,
                    },
                    "C000002": {
                        "key": "account-z",
                        "value": "current-value",
                        "attached": True,
                    },
                },
            }
        },
        organizations=[
            {
                "organization_id": "organization-existing",
                "organization_kind": "company",
                "title": "Existing Company",
                "revision": 2,
            }
        ],
    )
    _, alias_to_ref = _source_ref_alias_maps(source_refs)
    source_alias = sorted(alias_to_ref)[0]
    tools["xingshi_formal_stage"].execute(
        {
            "action": "upsert",
            "collection": "organization_memberships",
            "operation": "upsert",
            "organization_id": "organization-existing",
            "person_subject_alias": "P000001",
            "relation_label": "member",
            "source_refs": [source_alias],
        },
        context,
    )
    tools["xingshi_formal_finish"].execute({}, context)

    proposal = store.load_formal_task_state("beichen-run-1")["finish"]["proposal"]
    assert proposal["organization_memberships"][0]["person_id"] == "PID_00000000000000000000000001"
    assert "person_channel_identity" not in proposal["organization_memberships"][0]
