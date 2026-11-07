from __future__ import annotations

from core.beichen_hub.contracts import LogicalWorkThreadRef
from core.beichen_hub.xingshi_graph.formal_task_capabilities import (
    XingshiFormalTaskCapabilityProvider,
)
from core.beichen_hub.xingshi_graph.notebook_capabilities import (
    NotebookV3CapabilityProvider,
)
from core.beichen_hub.xingshi_graph.notebook_v3 import (
    SQLiteNotebookV3Repository,
    ThreadLedgerRef,
)

from .test_xingshi_formal_long_task import _fixture


def _threaded_context(context, logical_work_thread: LogicalWorkThreadRef):
    context.logical_work_thread = logical_work_thread
    return context


def test_staged_formal_work_has_no_completion_semantics_until_finish(tmp_path):
    store, context, tools, source_refs = _fixture(tmp_path)
    page = tools["xingshi_formal_source"].execute(
        {"action": "page", "page": 0}, context
    )
    alias = page["records"][0]["source_aliases"][0]

    staged = tools["xingshi_formal_stage"].execute(
        {
            "action": "upsert",
            "collection": "events",
            "summary": "A meaningful event",
            "source_refs": [alias],
        },
        context,
    )
    assert staged["counts"] == {
        "events": 1,
        "cognitions": 0,
        "relationships": 0,
        "temporary_knowledge": 0,
        "organizations": 0,
        "organization_memberships": 0,
        "journals": 0,
    }

    review = tools["xingshi_formal_review"].execute({}, context)
    state = store.load_formal_task_state(context.run_id)
    assert state is not None
    assert state["finish"] is None
    assert review["staged"]["events"][0]["source_refs"] == [alias]
    assert "proposal" not in review
    assert "commit" not in review

    # The same staged state remains resumable; completion is created only by finish.
    finished = tools["xingshi_formal_finish"].execute({}, context)
    assert finished["decision"] == "completed"
    resumed = store.load_formal_task_state(context.run_id)
    assert resumed is not None
    assert resumed["finish"]["proposal"]["events"][0]["source_refs"] == [
        source_refs[0]
    ]


def test_formal_finish_precedes_ledger_evidence_update_and_clear(tmp_path):
    repository = SQLiteNotebookV3Repository(tmp_path / "notebook.sqlite3")
    repository.start()
    try:
        logical_ref = LogicalWorkThreadRef()
        notebook_ref = ThreadLedgerRef(
            str(logical_ref.thread_id), logical_ref.generation
        )
        repository.ensure_thread_container(
            outbox_id="formal-interruption-boundary",
            thread_ref=notebook_ref,
            idempotency_key="formal-interruption-boundary",
            source_run_id="beichen-run-1",
        )
        store, context, _, _ = _fixture(
            tmp_path / "formal", task_kind="daily_event"
        )
        context = _threaded_context(context, logical_ref)
        formal_tools = {
            item.definition.llm_name: item.handler
            for item in XingshiFormalTaskCapabilityProvider(lambda: store).load()
        }
        notebook_tools = {
            item.definition.llm_name: item
            for item in NotebookV3CapabilityProvider(repository).load()
        }
        ledger = notebook_tools["xsy_ledger_write"].handler.execute(
            {
                "goal": "finish the formal table task",
                "current_activity_and_progress": "formal table work is in progress",
                "next_step": "review, finish, record evidence, then clear the ledger",
            },
            context,
        )["task"]

        page = formal_tools["xingshi_formal_source"].execute(
            {"action": "page", "page": 0}, context
        )
        alias = page["records"][0]["source_aliases"][0]
        formal_tools["xingshi_formal_stage"].execute(
            {
                "action": "upsert",
                "collection": "events",
                "summary": "A meaningful event",
                "source_refs": [alias],
            },
            context,
        )
        formal_tools["xingshi_formal_review"].execute({}, context)
        finished = formal_tools["xingshi_formal_finish"].execute({}, context)
        assert finished["decision"] == "completed"

        # A completed business proposal is not the same as a cleared short-term task.
        active_after_finish = repository.list_tasks(notebook_ref)
        assert len(active_after_finish) == 1
        assert active_after_finish[0].ledger_task_id == ledger["ledger_task_id"]

        evidence = notebook_tools["xsy_ledger_write"].handler.execute(
            {
                "ledger_task_id": ledger["ledger_task_id"],
                "current_activity_and_progress": "formal table work completed",
                "confirmed_evidence": [
                    "formal finish returned a completed business proposal",
                ],
                "operations_and_results": [
                    "reviewed staged business rows and finished the formal task",
                ],
                "next_step": "clear the completed ledger",
            },
            context,
        )
        assert set(evidence["task"]) == {"ledger_task_id", "updated_at"}
        assert evidence["task"]["ledger_task_id"] == ledger["ledger_task_id"]
        stored_tasks = repository.list_tasks(notebook_ref)
        assert len(stored_tasks) == 1
        assert list(stored_tasks[0].confirmed_evidence) == [
            "formal finish returned a completed business proposal"
        ]

        notebook_tools["xsy_ledger_clear"].handler.execute({}, context)
        assert repository.list_tasks(notebook_ref) == ()
        assert store.load_formal_task_state(context.run_id)["finish"] is not None
    finally:
        repository.stop()
