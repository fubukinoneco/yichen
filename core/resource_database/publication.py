"""The portable YCR database section is the sole publication authority."""

from __future__ import annotations

import base64
import binascii
import logging
import re

from .db_images import IMAGE_MIMES, IMAGE_PAGE_BYTES, MAX_IMAGE_BYTES
from .db_publication_view import (DEFAULT_SLICE_LIMIT, SLICE_PAGE_LIMITS, InvalidPageOffset, UnknownSlice,
                                  slice_content, slice_page)
from .settings import normalize_database_method


LOG = logging.getLogger(__name__)
SHA256 = re.compile(r"[0-9a-f]{64}\Z")
KEYS = ("entry_id", "resource_id", "item_id")
_META = "yichen_database_slice"
_SLICE_FIELDS = ("hierarchy", "start_block", "end_block_exclusive", "start_char_offset", "end_char_offset_exclusive",
                 "part", "parts", "images", "unit_range", "attribute_shortfalls")
_QUERY_LIMIT = 320


class DatabaseIndexError(RuntimeError):
    def __init__(self, code, detail=None, *, outcome_unknown=False):
        super().__init__(detail or code)
        self.code = code
        self.detail = detail
        self.outcome_unknown = outcome_unknown


def valid_sha256(value):
    return isinstance(value, str) and SHA256.fullmatch(value) is not None


def key_of(row):
    return tuple(row[key] for key in KEYS)


def ids_of(key):
    return dict(zip(KEYS, key))


def target_key(args):
    if (not isinstance(args, dict) or set(args) != set(KEYS)
            or not all(isinstance(args[key], str) and 0 < len(args[key]) <= 256 for key in ("entry_id", "item_id"))
            or type(args["resource_id"]) is not int or not 0 < args["resource_id"] < 1 << 53):
        raise DatabaseIndexError("resource_manager.invalid_arguments")
    return key_of(args)


def publication_entries(result, profile):
    """Encode richer slices in the existing portable database entry contract."""
    slices = result["slices"]
    if not slices or len(slices) > 65_536:
        raise ValueError("invalid portable database slice count")
    entries = []
    for ordinal, row in enumerate(slices):
        metadata = {name: row[name] for name in _SLICE_FIELDS if name in row}
        if ordinal == 0:
            metadata.update(strategy=result["strategy"], method_profile=profile,
                            ingest_id=result["external_task_ref"], image_coverage=result["image_coverage"])
        text = row["text"]
        if not text.strip():
            raise DatabaseIndexError("resource_manager.database_empty_text_slice",
                                     "切片没有可发布的正文，请将纯图块随对应正文切片。")
        if len(text.encode("utf-8")) > 1_048_576:
            raise DatabaseIndexError("resource_manager.database_slice_text_too_large",
                                     "切片正文超过数据库容量。请缩小切片正文上限后重试。")
        entries.append({"node_key": row["slice_id"], "parent_node_key": None, "ordinal": ordinal,
                        "node_type": "database_slice", "title": row["title"], "content_text": text,
                        "summary": row["summary"], "tags": sorted(set(row.get("tags", ()))),
                        "attributes": {_META: metadata, "fields": row.get("attributes", {})},
                        "source_locator": {"unit_range": row["unit_range"], "start_block": row["start_block"],
                                           "end_block_exclusive": row["end_block_exclusive"]}})
    return entries


def project_publication(payload, *, item_id, method=None, previous_ref=None):
    if payload is None:
        return {"status": "unavailable"}, None
    section, document = payload["section"], payload["document"]
    ref, actual = section["section_sha256"], section["classification_id"]
    if not valid_sha256(ref) or section["source"] != document["source"] or section["source"]["item_id"] != item_id:
        raise ValueError("database publication identity mismatch")
    if (previous_ref is not None and previous_ref != ref) or (method is not None and method != actual):
        return {"status": "publication_changed"} if previous_ref else {"status": "unavailable"}, None
    published_at = section["indexed_at_unix_ms"]
    if (document["classification_id"] != actual or document["indexed_at_unix_ms"] != published_at
            or not document["entries"] or section["entry_count"] != len(document["entries"])):
        raise ValueError("database publication metadata mismatch")
    strategy, profile, ingest_id = "", None, None
    rows = []
    for entry in document["entries"]:
        attrs = entry["attributes"]
        if entry["node_type"] == "database_slice" and _META in attrs:
            meta = attrs[_META]
            if not rows:
                strategy, profile = meta["strategy"], normalize_database_method(meta["method_profile"])
                if profile["id"] != actual:
                    raise ValueError("database method snapshot differs from publication")
                ingest_id = meta["ingest_id"]
            extra = {field: meta[field] for field in _SLICE_FIELDS if field in meta}
            fields = attrs["fields"]
        else:
            # Older portable publications remain readable without requiring their settings.
            extra, fields = {}, {key: val for key, val in attrs.items()
                                 if isinstance(val, str) or isinstance(val, list) and all(isinstance(x, str) for x in val)}
        rows.append({"slice_id": entry["node_key"], "title": entry["title"], "summary": entry["summary"] or "",
                     "text": entry["content_text"], "tags": entry["tags"], "attributes": fields, **extra})
    return ({"status": "ready", "method": actual, "published_at": published_at,
             "publication_ref": ref, "method_profile": profile},
            {"slices": rows, "strategy": strategy, "ingest_id": ingest_id})


def _selector(args, *, content):
    required = {*KEYS, "slice_id", "method", "publication_ref"} if content else set(KEYS)
    optional = {"offset", "kind"} if content else {"method", "publication_ref", "offset", "limit", "query", "slice_id"}
    if not isinstance(args, dict) or not required <= args.keys() <= required | optional:
        raise DatabaseIndexError("resource_manager.invalid_arguments")
    key = target_key({name: args[name] for name in KEYS})
    method, ref, slice_id = args.get("method"), args.get("publication_ref"), args.get("slice_id")
    if (("method" in args and (not isinstance(method, str) or not 0 < len(method) <= 256))
            or ("publication_ref" in args and not valid_sha256(ref))
            or ("slice_id" in args and (not isinstance(slice_id, str) or not 0 < len(slice_id) <= 256 or "query" in args))):
        raise DatabaseIndexError("resource_manager.invalid_arguments")
    return key, method, ref, slice_id


def published_view(command, args, read_publication):
    content = command == "database_slice_content"
    key, method, ref, slice_id = _selector(args, content=content)
    offset, limit = args.get("offset", 0), args.get("limit", DEFAULT_SLICE_LIMIT)
    query, kind = args.get("query", ""), args.get("kind")
    if (type(offset) is not int or not 0 <= offset < 1 << 53 or type(limit) is not int or limit not in SLICE_PAGE_LIMITS
            or not isinstance(query, str) or len(query) > _QUERY_LIMIT or (content and kind not in ("text", "images"))):
        raise DatabaseIndexError("resource_manager.invalid_arguments")
    metadata, document = read_publication(key, method, ref)
    if document is None:
        return metadata
    try:
        if content:
            return metadata | {"slice_id": slice_id, "kind": kind} | slice_content(document, slice_id, kind, offset)
        return metadata | slice_page(document, offset, limit, query=query, slice_id=slice_id)
    except InvalidPageOffset as exc:
        raise DatabaseIndexError("resource_manager.invalid_arguments") from exc
    except UnknownSlice as exc:
        raise DatabaseIndexError("resource_manager.database_slice_not_found") from exc
    except (ValueError, KeyError, TypeError, AttributeError, RecursionError):
        LOG.warning("Invalid slice data in published database %s", key, exc_info=True)
        return {"status": "unavailable"}


def published_image(args, read_image):
    if not isinstance(args, dict) or "image_index" not in args or "kind" in args:
        raise DatabaseIndexError("resource_manager.invalid_arguments")
    args = args.copy()
    image_index = args.pop("image_index")
    key, method, ref, slice_id = _selector(args, content=True)
    offset = args.get("offset", 0)
    if (type(image_index) is not int or not 0 <= image_index < 1 << 53
            or type(offset) is not int or not 0 <= offset < MAX_IMAGE_BYTES or offset % IMAGE_PAGE_BYTES):
        raise DatabaseIndexError("resource_manager.invalid_arguments")
    page = read_image(ids_of(key) | {"publication_ref": ref, "slice_id": slice_id,
                                    "image_index": image_index, "offset": offset})
    if page is None:
        return {"status": "unavailable"}
    if isinstance(page, dict) and page.get("status") == "publication_changed":
        return {"status": "publication_changed"}
    try:
        size, following = page["total_bytes"], page["next_offset"]
        if (type(size) is not int or not offset < size <= MAX_IMAGE_BYTES or page["offset"] != offset
                or not valid_sha256(page["sha256"]) or page["mime_type"] not in IMAGE_MIMES.values()
                or not isinstance(page["data_base64"], str) or len(page["data_base64"]) > 4 * ((IMAGE_PAGE_BYTES + 2) // 3)):
            raise ValueError("invalid published image page metadata")
        amount = len(base64.b64decode(page["data_base64"], validate=True))
        if amount != min(IMAGE_PAGE_BYTES, size - offset) or following != (offset + amount if offset + amount < size else None):
            raise ValueError("image page byte range mismatch")
    except (ValueError, KeyError, TypeError, binascii.Error):
        return {"status": "unavailable"}
    return {"status": "ready", "method": method, "publication_ref": ref, "slice_id": slice_id, "image_index": image_index,
            **{name: page[name] for name in ("mime_type", "sha256", "total_bytes", "offset", "next_offset", "data_base64")}}
