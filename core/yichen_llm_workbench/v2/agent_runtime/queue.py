"""Bounded durable queue records; the existing scheduler owns turn execution."""

from __future__ import annotations

import json
import re

from .contracts import InteractiveError, check_text, valid_object_id


MAX_QUEUE_ENTRIES = 100
_MAX_QUEUE_TEXT_BYTES = 512 * 1024
_PREVIEW_CHARS = 256


def empty_queue() -> dict:
    return {"revision": 0, "paused": False, "entries": []}


def queue_view(payload: dict) -> dict:
    return {key: payload[key] for key in ("revision", "paused", "entries")}


def queue_notification(payload: dict, *, subject: str | None = None) -> dict:
    promotion = {}
    if "_promotion" in payload and payload["_receipt_subject"] == subject:
        receipt = payload["_receipt"]
        promotion["promotion"] = {**{key: receipt[key] for key in ("request_id", "entry_id", "turn_id", "turn_epoch")},
                                  "text": payload["_promotion"]["text"], "status": "pending"}
    return {**queue_view(payload), **({"activated": payload["_activated"]} if "_activated" in payload else {}),
            **promotion, **({"timing": payload["timing"]} if "timing" in payload else {})}


def entry_preview(entry: dict) -> dict:
    return {**entry_view(entry), "text": entry["text"][:_PREVIEW_CHARS]}


def entry_view(entry: dict) -> dict:
    return {key: value for key, value in entry.items() if key not in {"_owner", "_question_ui"}}


def validate_size(entries) -> None:
    if len(entries) > MAX_QUEUE_ENTRIES or sum(
        len(json.dumps(item["text"], ensure_ascii=False).encode("utf-8")) for item in entries
    ) > _MAX_QUEUE_TEXT_BYTES:
        raise InteractiveError("llm.interactive.queue_full")


def queue_event(previous: dict, entries: list, *, paused: bool, receipt=None, receipt_subject=None,
                record=None, activated=None, promotion=None) -> dict:
    validate_size(entries)
    return {"revision": previous["revision"] + 1, "paused": paused,
            "entries": [entry_preview(entry) for entry in entries],
            **({"_receipt": receipt, "_receipt_subject": receipt_subject} if receipt is not None else {}),
            **({"_entry": record} if record is not None else {}),
            **({"_activated": activated} if activated is not None else {}),
            **({"_promotion": promotion} if promotion is not None else {})}


def _entry_valid(value, *, preview: bool) -> bool:
    return (type(value) is dict
        and value.keys() - ({"_question_ui"} if not preview and value.get("_question_ui") is True else set())
            == {"entry_id", "turn_id", "turn_epoch", "text", "model_option_ref", "attachment_ids"}
            | (set() if preview else {"_owner"})
        and all(valid_object_id(value[key]) for key in ("entry_id", "turn_id", "turn_epoch"))
        and type(value["text"]) is str and len(value["text"].encode()) <= 24 * 1024
        and (not preview or len(value["text"]) <= _PREVIEW_CHARS)
        and (value["model_option_ref"] is None or
             (type(value["model_option_ref"]) is str and 1 <= len(value["model_option_ref"]) <= 256))
        and type(value["attachment_ids"]) is list and len(value["attachment_ids"]) <= 4
        and all(valid_object_id(uid) for uid in value["attachment_ids"])
        and (preview or _owner_valid(value["_owner"])))


def _owner_valid(owner) -> bool:
    return (type(owner) is dict and owner.keys() == {"subject_id", "owner_epoch", "revision"}
            and type(owner["subject_id"]) is str and 0 < len(owner["subject_id"]) <= 256
            and type(owner["owner_epoch"]) is int and owner["owner_epoch"] >= 0
            and (owner["revision"] is None or type(owner["revision"]) is str and 0 < len(owner["revision"]) <= 128))


def _promotion_valid(value, entries) -> bool:
    promotion, receipt = value["_promotion"], value.get("_receipt")
    if ("_entry" in value or "_activated" in value or not _entry_valid(promotion, preview=False)
            or promotion["attachment_ids"] or type(receipt) is not dict
            or receipt.get("action") != "queue.start" or receipt.get("disposition") != "queued"
            or receipt.get("entry_id") != promotion["entry_id"]
            or any(entry["entry_id"] == promotion["entry_id"] for entry in entries)
            or receipt.get("turn_id") == promotion["turn_id"]
            or receipt.get("turn_epoch") != promotion["turn_epoch"]
            or not valid_object_id(receipt.get("turn_id")) or not valid_object_id(receipt.get("turn_epoch"))
            or promotion["_owner"]["subject_id"] != value.get("_receipt_subject")
            or type(receipt.get("request_sha256")) is not str
            or re.fullmatch(r"[a-f0-9]{64}", receipt["request_sha256"]) is None):
        return False
    try:
        check_text(promotion["text"])
    except InteractiveError:
        return False
    return True


def validate_queue_event(value: dict) -> bool:
    if not {"revision", "paused", "entries"} <= value.keys() <= {
        "revision", "paused", "entries", "_receipt", "_receipt_subject", "_entry", "_activated", "_promotion", "timing"
    }:
        return False
    entries = value["entries"]
    if (type(value["revision"]) is not int or not 1 <= value["revision"] <= 2**53 - 1
            or type(value["paused"]) is not bool or type(entries) is not list or len(entries) > MAX_QUEUE_ENTRIES
            or not all(_entry_valid(entry, preview=True) for entry in entries)):
        return False
    if len({entry["entry_id"] for entry in entries}) != len(entries):
        return False
    if "_entry" in value and (not _entry_valid(value["_entry"], preview=False)
                              or entry_preview(value["_entry"]) not in entries):
        return False
    if "_activated" in value:
        active = value["_activated"]
        if (type(active) is not dict or active.keys() != {"turn_id", "turn_epoch"}
                or not all(valid_object_id(uid) for uid in active.values())):
            return False
    if "_receipt" in value:
        receipt = value["_receipt"]
        if (type(receipt) is not dict or not valid_object_id(receipt.get("request_id"))
                or receipt.get("revision") != value["revision"] or type(value.get("_receipt_subject")) is not str):
            return False
    return "_promotion" not in value or _promotion_valid(value, entries)
