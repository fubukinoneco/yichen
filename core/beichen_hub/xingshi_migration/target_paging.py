from __future__ import annotations

from typing import Any

from ..sidecar_protocol import SIDECAR_MAX_RESULT_BYTES, _encode_json


def target_owner_page(journal: Any, *, cursor: int, max_output_bytes: int) -> dict:
    if type(max_output_bytes) is not int or not 0 < max_output_bytes <= SIDECAR_MAX_RESULT_BYTES:
        raise ValueError("invalid native target output budget")
    page = journal.source_page(cursor=cursor, limit=50).model_dump(mode="json")
    items = page["items"]
    header = {**page, "items": []}
    size = len(_encode_json(header))
    if size > max_output_bytes:
        raise ValueError("native target page header exceeds output budget")
    selected = []
    for item in items:
        item_size = len(_encode_json(item)) + int(bool(selected))
        if size + item_size > max_output_bytes:
            break
        selected.append(item)
        size += item_size
    if items and not selected:
        raise ValueError("native target item requires an adapter for this output budget")
    if len(selected) == len(items):
        return page
    # The original header's final cursor has at least as many decimal digits;
    # partial has_more=true is no larger than false. Count each item only once.
    return {**page, "items": selected, "next_cursor": selected[-1]["sequence"], "has_more": True}
