from __future__ import annotations

from dataclasses import replace
from types import SimpleNamespace

import pytest

from core.beichen_hub.contracts import ToolCallItem, ToolExecutionStatus, LogicalWorkThreadRef
from core.beichen_hub.xingshi_graph.notebook_v3 import SQLiteNotebookV3Repository, ThreadLedgerRef
from core.beichen_hub.errors import HUB_CAPABILITY_HANDLER_FAILED
from core.beichen_hub.xingshi_graph.formal_analysis import (
    _sha256_json,
)
from core.beichen_hub.xingshi_graph.formal_task_capabilities import (
    XingshiFormalTaskCapabilityProvider,
)
from tests.beichen_hub.test_capability_executor import setup_executor
from tests.beichen_hub.test_xingshi_formal_long_task import _NOTEBOOKS, _stop_fixture_notebooks, _tracked_artifact_store


def _fixture(tmp_path, *, eligibility: str = "due"):
    store = _tracked_artifact_store(tmp_path / "formal")
    source_ref = "formal-memory-record-0001"
    view = {
        "version": "xingshi.reading.v1",
        "source_kind": "prepared_formal_memory",
        "selected_evidence_batches": [
            {
                "version": "xingshi.evidence_batch.v1",
                "tier": "p0",
                "ordinal": 0,
                "records": [
                    {
                        "fragment_index": 1,
                        "fragment_count": 1,
                        "text": "memory",
                        "allowed_source_refs": [source_ref],
                        "memory_ref": source_ref,
                    }
                ],
            }
        ],
        "allowed_source_refs": [source_ref],
        "available_evidence_refs": [],
    }
    view["view_sha256"] = _sha256_json(view)
    store.save_reading_view(view)
    metadata = {
        "tool_policy": "formal_long_task",
        "formal_job_id": "job-1",
        "formal_run_id": "formal-run-1",
        "formal_step_id": "formal-step-1",
        "formal_step_kind": "daily_cognition_and_temporary_knowledge",
        "formal_task_kind": "daily_cognition_and_temporary_knowledge",
        "formal_period_key": "2026-09-02",
        "formal_attempt": 1,
        "formal_input_sha256": "1" * 64,
        "formal_reading_view_sha256": view["view_sha256"],
        "formal_source_manifest_sha256": "2" * 64,
    }
    context = SimpleNamespace(
        run_id="beichen-run-1",
        logical_work_thread=LogicalWorkThreadRef(thread_id="lwt_" + "7" * 32, generation=1),
        root_event=SimpleNamespace(
            source=SimpleNamespace(adapter="xingshi_formal", metadata=metadata)
        ),
    )
    notebook = SQLiteNotebookV3Repository(tmp_path / "formal-notebook.sqlite3")
    notebook.start()
    _NOTEBOOKS.append(notebook)
    ref = ThreadLedgerRef(context.logical_work_thread.thread_id, 1)
    notebook.ensure_thread_container(outbox_id="ready", thread_ref=ref, idempotency_key="ready", source_run_id=context.run_id)
    notebook.write_task_current(ref, goal="Reflection review")
    notebook.clear_tasks_current(ref)
    tools = {
        item.definition.llm_name: item.handler
        for item in XingshiFormalTaskCapabilityProvider(lambda: store, notebook_repository_provider=lambda: notebook).load()
    }
    store.ensure_formal_task_state("beichen-run-1", metadata)

    def seed(current):
        current["reflection_context"] = {
            "schema_version": 1,
            "eligibility": eligibility,
            "evidence_available": eligibility == "due",
            "evidence_coverage_sha256": "b" * 64 if eligibility == "due" else None,
            "preview": {
                "schema_version": 1,
                "formal_run_id": "formal-run-1",
                "formal_step_id": "formal-step-1",
                "daily_source_manifest_sha256": "2" * 64,
                "checked_at": "2026-09-03T00:00:00+00:00",
                "daily_cutoff": "2026-09-03T00:00:00+00:00",
                "target": {
                    "field_key": "self_reflection_reference",
                    "revision": 3,
                    "content": "" if eligibility == "empty" else "reference",
                    "modified_at": "2026-08-20T00:00:00+00:00",
                    "content_sha256": "c" * 64,
                },
                "blank": False,
                "mature_strictly_over_7d": eligibility == "due",
                "already_reviewed": eligibility == "already_reviewed",
                "input_sha256": "d" * 64,
                "preview_receipt_sha256": "a" * 64,
            },
            "evidence_pages": [
                {
                    "batch_ref": "batch-1",
                    "record_refs": ["record-1"],
                    "content": "frozen reflection evidence",
                    "batch_sha256": "e" * 64,
                }
            ],
        }
        return current

    store.mutate_formal_task_state("beichen-run-1", metadata, seed)
    return store, context, tools


def test_reflection_form_is_task_bound_but_hides_technical_fields(tmp_path) -> None:
    store, context, tools = _fixture(tmp_path)
    overview = tools["xingshi_formal_reflection"].execute(
        {"action": "overview"}, context
    )
    assert overview["eligibility"] == "due"
    assert overview["target"] == {
        "field_key": "self_reflection_reference",
        "content": "reference",
        "modified_at": "2026-08-20T00:00:00+00:00",
    }
    assert "preview_receipt_sha256" not in str(overview)
    page = tools["xingshi_formal_reflection"].execute(
        {"action": "read", "page": 0}, context
    )
    assert page["content"]["content"] == "frozen reflection evidence"
    assert "batch_sha256" not in str(page)
    assert page["next_page"] is None and not page["has_more"]
    assert "本次反思证据已到末尾" in page["notice"]
    assert "其他来源已读完或业务已完成" in page["notice"]


def test_due_reflection_accepts_scoreless_no_change_and_finish_requires_draft(tmp_path) -> None:
    store, context, tools = _fixture(tmp_path)
    with pytest.raises(ValueError, match="required_reflection_missing"):
        tools["xingshi_formal_finish"].execute({}, context)

    tools["xingshi_formal_reflection"].execute(
        {
            "action": "submit",
            "disposition": "no_change",
            "rationale": "No clear change is warranted.",
        },
        context,
    )
    finished = tools["xingshi_formal_finish"].execute({}, context)
    assert finished["decision"] == "noop"
    state = store.load_formal_task_state("beichen-run-1")
    assert state is not None
    draft = state["finish"]["proposal"]["self_reflection"]
    assert draft["disposition"] == "no_change"
    assert "score" not in draft
    assert draft["preview_receipt_sha256"] == "a" * 64


def test_blank_target_allows_reference_update_without_score(tmp_path) -> None:
    store, context, tools = _fixture(tmp_path, eligibility="empty")
    result = tools["xingshi_formal_reflection"].execute(
        {
            "action": "submit",
            "disposition": "update_reference",
            "rationale": "Seed the previously empty reference.",
            "reference_content": "A concise first reference.",
        },
        context,
    )
    assert result["draft"]["reference_content"] == "A concise first reference."
    state = store.load_formal_task_state("beichen-run-1")
    assert state is not None
    assert "score" not in state["reflection_draft"]


def test_work_mode_replacement_uses_numeric_work_mode_id(tmp_path) -> None:
    store, context, tools = _fixture(tmp_path)
    tools["xingshi_formal_reflection"].execute(
        {
            "action": "submit",
            "disposition": "replace_work_mode_prompt",
            "rationale": "The current work mode needs a clearer focus.",
            "work_mode_id": 7,
            "replacement_utf8": "Prefer concise evidence-led work.",
        },
        context,
    )
    tools["xingshi_formal_finish"].execute({}, context)
    state = store.load_formal_task_state("beichen-run-1")
    assert state is not None
    draft = state["finish"]["proposal"]["self_reflection"]
    assert draft["work_mode_id"] == 7
    assert draft["replacement_utf8"] == "Prefer concise evidence-led work."


def test_nondue_reflection_can_finish_without_a_draft(tmp_path) -> None:
    _, context, tools = _fixture(tmp_path, eligibility="not_mature")
    result = tools["xingshi_formal_finish"].execute({}, context)
    assert result["finished"] is True


def test_reflection_action_shape_is_checked_without_opening_generic_tools(tmp_path) -> None:
    _, context, tools = _fixture(tmp_path)
    assert "xingshi_formal_reflection" in tools
    assert "active_note" not in tools
    assert "governance" not in tools
    with pytest.raises(ValueError, match="reflection_fields_invalid"):
        tools["xingshi_formal_reflection"].execute(
            {
                "action": "submit",
                "disposition": "no_change",
                "rationale": "keep",
                "reference_content": "not allowed here",
            },
            context,
        )


def test_missing_formal_store_remains_a_framework_failure(tmp_path) -> None:
    unavailable_provider = XingshiFormalTaskCapabilityProvider(lambda: None)
    registry, executor, recorder, catalog, context = setup_executor(
        tmp_path,
        unavailable_provider.load(),
    )
    context = replace(
        context,
        root_event=SimpleNamespace(
            source=SimpleNamespace(
                adapter="xingshi_formal",
                metadata={"tool_policy": "formal_long_task"},
            )
        ),
    )
    try:
        result = executor.execute_ordered(
            [
                ToolCallItem(
                    tool_name="xingshi_formal_reflection",
                    arguments={"action": "overview"},
                )
            ],
            catalog=catalog,
            context=context,
        ).results[0]

        assert result.status == ToolExecutionStatus.FAILED
        assert result.error_code == HUB_CAPABILITY_HANDLER_FAILED
        internal_error = recorder.results[-1][1]
        assert {key: value for key, value in internal_error.items() if key != "safe_evidence"} == {
            "exception_type": "ValueError",
            "exception_message": "xingshi.formal.task_store_unavailable",
        }
        safe_evidence = internal_error["safe_evidence"]
        assert set(safe_evidence) == {
            "exception_type", "diagnostic_code", "os_error", "sqlite_error_name",
            "diagnostic_stack_fingerprint", "origin_module", "origin_function", "origin_line",
        }
        assert safe_evidence["exception_type"] == "ValueError"
        assert safe_evidence["diagnostic_code"] == "xingshi.formal.task_store_unavailable"
        assert safe_evidence["os_error"] is None and safe_evidence["sqlite_error_name"] is None
        assert safe_evidence["origin_module"] == "formal_task_capabilities.py"
        assert safe_evidence["origin_function"] == "_bound_binding"
        assert isinstance(safe_evidence["origin_line"], int) and safe_evidence["origin_line"] > 0
        fingerprint = safe_evidence["diagnostic_stack_fingerprint"]
        assert isinstance(fingerprint, str) and len(fingerprint) == 64
        assert all(character in "0123456789abcdef" for character in fingerprint)
    finally:
        executor.stop()
        registry.stop()
