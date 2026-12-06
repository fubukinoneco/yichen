"""Actual recorder -> isolated SQLite -> sidecar producer inputs for Rust DTO tests."""
from __future__ import annotations

import json
import os
import tempfile
from pathlib import Path

from core.beichen_hub.contracts import TraceCategory, TraceRecord, new_tool_call_id
from tests.beichen_hub.test_conversation_trace_paging import (
    page, populate_long_run, record_pair, trace_harness,
)
from tests.fixtures.conversation_diagnostics_b3_bridge import _pair


def fixtures():
    values = []

    def add(response, cursor=None):
        values.append({"query": {"request_id": "conversation-trace-original",
            "flow": "message", "category": response["category"], "cursor": cursor},
            "response": response})

    with tempfile.TemporaryDirectory(prefix="conversation-trace-dto-",
            dir=os.environ.get("YICHEN_TRACE_FIXTURE_ROOT")) as raw:
        directory = Path(raw)
        with trace_harness(directory / "tracked") as harness:
            populate_long_run(harness)
            cursor = None
            for _ in range(10):
                response = page(harness, cursor=cursor)
                add(response, cursor)
                cursor = response["page"]["next_cursor"]
                if cursor is None:
                    break
            harness.repository.save(TraceRecord(category=TraceCategory.MODEL_OUTPUT,
                name="model.output.adapted", source_component="test", run_id=harness.record.state.run_id,
                payload={"content": "PRIVATE-MODEL" * 10000}))
            add(page(harness, category="model"))
            add(page(harness, category="prompts"))
            add(page(harness, owner="foreign-owner"))
        with trace_harness(directory / "old", tracked=False) as harness:
            harness.repository.save(TraceRecord(category=TraceCategory.TOOL_CALL,
                name="tool.execution.requested", source_component="test", run_id=harness.record.state.run_id,
                tool_call_id=new_tool_call_id(), payload={"execution_id": "execution-old", "llm_name": "safe_reader"}))
            add(page(harness))
        with trace_harness(directory / "deleted") as harness:
            record_pair(harness)
            with harness.database.transaction() as connection:
                connection.execute("DELETE FROM trace_records WHERE category='tool_call'")
            add(page(harness))
        with trace_harness(directory / "journal") as harness:
            for record in _pair(harness.record, mutation_id="gateway-" + "c" * 32):
                harness.repository.save(record)
            add(page(harness))
    assert "PRIVATE-" not in json.dumps(values)
    return values


if __name__ == "__main__":
    print(json.dumps(fixtures(), separators=(",", ":")))
