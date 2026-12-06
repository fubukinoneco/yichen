"""Continuity checks for pages already accepted by the native strict trace DTO."""
from __future__ import annotations

from collections.abc import Mapping, Sequence
from typing import Any


def summarize_trace_pages(pages: Sequence[Mapping[str, Any]]) -> dict[str, Any]:
    """Do not let a last-page receipt stand in for missing earlier evidence."""
    invalid = "beichen.conversation_trace_page_chain_incomplete"
    try:
        if not 1 <= len(pages) <= 256:
            raise ValueError(invalid)
        first = pages[0]
        first_page = first["page"]
        binding = (first["run_id"], first["flow"], first["category"],
            first_page["scope_sha256"], first_page["watermark"])
        records: list[dict[str, Any]] = []
        previous_row = 0
        for index, response in enumerate(pages):
            page = response["page"]
            coverage = page["coverage"]
            if (response["schema_version"] != 1 or response["lookup_status"] != "found"
                    or (response["run_id"], response["flow"], response["category"],
                        page["scope_sha256"], page["watermark"]) != binding
                    or page["category"] != first["category"]
                    or page["after_row_number"] != previous_row
                    or coverage["records_seen_before"] != len(records)
                    or coverage["records_seen"] != len(records) + len(page["records"])
                    or (index < len(pages) - 1 and page["next_cursor"] is None)):
                raise ValueError(invalid)
            for record in page["records"]:
                if not previous_row < record["row_number"] <= page["watermark"]:
                    raise ValueError(invalid)
                previous_row = record["row_number"]
                records.append(record)
                if len(records) > 8192:
                    raise ValueError(invalid)
        last = pages[-1]["page"]
        coverage = last["coverage"]
        complete = (last["next_cursor"] is None and coverage["exhausted"] is True
            and coverage["complete"] is True and not coverage["gap_reasons"]
            and len(records) == coverage["retained_records_at_start"])
        hashes_complete = None
        if first["category"] == "tools":
            hashes_complete = (complete and coverage["hashes_complete"] is True
                and all(record["hash_version"] == "canonical-json-sha256-v1" for record in records))
        return {"schema_version": 1, "scope": "category_record_metadata",
            "run_id": binding[0], "flow": binding[1], "category": binding[2],
            "scope_sha256": binding[3], "watermark": binding[4], "pages_read": len(pages),
            "complete_metadata": complete, "complete_tool_hashes": hashes_complete,
            "semantic_progress": "unknown", "records": records,
            "gap_reasons": list(coverage["gap_reasons"])}
    except (KeyError, TypeError, IndexError) as exc:
        raise ValueError(invalid) from exc
