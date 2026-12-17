"""Read-only, bounded views of published slice documents."""

from __future__ import annotations

import json
import re
import unicodedata

from .db_images import RENDITION_FIELDS


SLICE_PAGE_LIMITS = frozenset({5, 10, 20, 50})
DEFAULT_SLICE_LIMIT = 10
_METADATA_PAGE_BYTES = 512 * 1024
_TEXT_PAGE_CHARS = 8192
_IMAGE_PAGE_LIMIT = 32
_SHA256 = re.compile(r"[a-f0-9]{64}\Z")


class InvalidPageOffset(ValueError):
    pass


class UnknownSlice(LookupError):
    pass


def _strings(values):
    if not isinstance(values, list) or any(not isinstance(value, str) for value in values):
        raise ValueError("invalid publication field")
    return values


def _text(value):
    if not isinstance(value, str):
        raise ValueError("invalid publication text")
    return value


def _position(value, *, minimum=1):
    if type(value) is not int or not minimum <= value < 1 << 53:
        raise ValueError("invalid publication position")
    return value


def _locator(value):
    return {"unit_id": _text(value["unit_id"]), "source_label": _text(value.get("source_label", "")),
            "block_in_unit": _position(value["block_in_unit"])}


def _images(row):
    value = row.get("images", [])
    if not isinstance(value, list):
        raise ValueError("invalid publication images")
    return value


def _image_position(row):
    result = {"block": _position(row["block"]), "after_text_parts": _position(row["after_text_parts"], minimum=0),
              "alt": _text(row.get("alt", "")), "role": _text(row.get("role", ""))}
    if "text_char_offset" in row:
        result["text_char_offset"] = _position(row["text_char_offset"], minimum=0)
    if "unit_id" in row:
        result.update(_locator(row))
    if "size_bytes" in row:
        result["size_bytes"] = _position(row["size_bytes"])
    if row.get("mime_type") is not None:
        result["mime_type"] = _text(row["mime_type"])
    if "sha256" in row:
        result["sha256"] = _text(row["sha256"])
        if not _SHA256.fullmatch(result["sha256"]):
            raise ValueError("invalid original image digest")
    if "model_rendition" in row:
        vision = row["model_rendition"]
        if (not isinstance(vision, dict) or vision.keys() != RENDITION_FIELDS | {"sha256", "mime_type"}
                or vision["source_sha256"] != result["sha256"] or vision["source_size_bytes"] != result["size_bytes"]
                or vision["sha256"] == result["sha256"] or not _SHA256.fullmatch(_text(vision["sha256"]))
                or (vision["method"], vision["mime_type"]) not in {("scale_png", "image/png"), ("scale_jpeg", "image/jpeg")}):
            raise ValueError("invalid model rendition metadata")
        for field in ("source_width", "source_height", "width", "height", "orientation"):
            _position(vision[field])
        result["model_rendition"] = vision.copy()
    return result


def _shortfalls(row):
    value = row["attribute_shortfalls"]
    if not isinstance(value, dict):
        raise ValueError("invalid publication attribute shortfalls")
    result = {}
    for key, shortfall in value.items():
        expected = _position(shortfall["expected"])
        actual = _position(shortfall["actual"], minimum=0)
        reason = _text(shortfall["reason"])
        if actual >= expected or not reason.strip():
            raise ValueError("invalid publication attribute shortfall")
        result[key] = {"expected": expected, "actual": actual, "reason": reason}
    return result


def _summary(row):
    attributes = row.get("attributes", {})
    if not isinstance(attributes, dict):
        raise ValueError("invalid publication attributes")
    for value in attributes.values():
        if not isinstance(value, str):
            _strings(value)
    start, end = row.get("start_block"), row.get("end_block_exclusive")
    if start is not None:
        _position(start)
    if end is not None:
        _position(end)
    if start is not None and end is not None and start >= end:
        raise ValueError("empty slice range")
    unit_range = row.get("unit_range")
    result = {"slice_id": row["slice_id"], "title": _text(row["title"]),
              "hierarchy": _strings(row.get("hierarchy", [])), "summary": _text(row.get("summary", "")),
              "tags": _strings(row.get("tags", [])), "attributes": attributes, "start_block": start,
              "end_block_exclusive": end, "text_chars": len(_text(row["text"])), "image_count": len(_images(row)),
              "unit_range": {name: _locator(unit_range[name]) for name in ("start", "end")} if unit_range is not None else None}
    for name in ("start_char_offset", "end_char_offset_exclusive", "part", "parts"):
        if name in row:
            result[name] = _position(row[name])
    if end is not None and start == end - 1 and result.get("start_char_offset", 0) >= result.get(
            "end_char_offset_exclusive", 1 << 53):
        raise ValueError("empty slice block fragment")
    if "attribute_shortfalls" in row:
        result["attribute_shortfalls"] = _shortfalls(row)
    return result


def _page(total, offset, previous, following):
    return {"total": total, "offset": offset, "previous_offset": previous, "next_offset": following}


def _metadata_page(rows, offset, limit, project):
    total = len(rows)
    if offset and offset >= total:
        raise InvalidPageOffset()
    start, previous, size, window = 0, None, 0, []
    for index, row in enumerate(rows):
        view = project(row)
        cost = len(json.dumps(view, ensure_ascii=False, allow_nan=False).encode("utf-8")) + 2
        # Keep fields intact even if one unusually large row must have its own page.
        if window and (len(window) == limit or size + cost > _METADATA_PAGE_BYTES):
            if start == offset:
                return _page(total, offset, previous, index), window
            previous, start, size, window = start, index, 0, []
            if start > offset:
                raise InvalidPageOffset()
        window.append(view)
        size += cost
    if start != offset:
        raise InvalidPageOffset()
    return _page(total, offset, previous, None), window


def _rows(document):
    rows = document["slices"]
    if not isinstance(rows, list) or not rows:
        raise ValueError("publication has no slices")
    seen = set()
    for row in rows:
        if not isinstance(row, dict):
            raise ValueError("invalid publication slice")
        slice_id = _text(row["slice_id"])
        if not slice_id or slice_id in seen:
            raise ValueError("invalid publication slice ID")
        seen.add(slice_id)
    return rows


def _fold(value):
    return unicodedata.normalize("NFKC", value).casefold()


def _matches_row(row, query):
    values = [row["title"], row["text"], row.get("summary", ""), *row.get("tags", ())]
    for value in row.get("attributes", {}).values():
        values.extend((value,) if isinstance(value, str) else value)
    return any(query in _fold(_text(value)) for value in values)


def _find_slice(rows, slice_id):
    row = next((item for item in rows if item["slice_id"] == slice_id), None)
    if row is None:
        raise UnknownSlice()
    return row


def slice_page(document, offset, limit, *, query="", slice_id=None):
    rows = _rows(document)
    if slice_id is not None:
        rows = [_find_slice(rows, slice_id)]
    elif query := _fold(query.strip()):
        rows = [row for row in rows if _matches_row(row, query)]
    page, summaries = _metadata_page(rows, offset, limit, _summary)
    strategy = _text(document.get("strategy", ""))
    strategy.encode("utf-8")
    return page | {"slices": summaries, "strategy": strategy}


def slice_content(document, slice_id, kind, offset):
    row = _find_slice(_rows(document), slice_id)
    if kind == "images":
        page, images = _metadata_page(_images(row), offset, _IMAGE_PAGE_LIMIT, _image_position)
        return page | {"images": images}
    source = _text(row["text"])
    total = len(source)
    if offset and (offset >= total or offset % _TEXT_PAGE_CHARS):
        raise InvalidPageOffset()
    end = min(total, offset + _TEXT_PAGE_CHARS)
    window = source[offset:end]
    window.encode("utf-8")
    return _page(total, offset, offset - _TEXT_PAGE_CHARS if offset else None, end if end < total else None) | {
        "text": window}
