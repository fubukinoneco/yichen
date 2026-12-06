"""Conversation-owned provider continuation, outside public/model rollouts."""

from __future__ import annotations

import hashlib
import json
from pathlib import Path
import re

from ..agent_runtime.contracts import valid_object_id
from .history import ConversationHistory, HistoryError, MAX_EVENT_BYTES, _regular, require_id


_DIGEST = re.compile(r"[a-f0-9]{64}\Z")
_MAX_ITEMS = 8192
_MAX_MATERIAL_BYTES = 96 * 1024


def protocol_key(value) -> bool:
    return type(value) is str and _DIGEST.fullmatch(value) is not None


def valid_material(value) -> bool:
    if type(value) is not dict or len(value) != 1:
        return False
    if "deepseek_reasoning" in value:
        text = value["deepseek_reasoning"]
        return type(text) is str and len(text.encode()) <= _MAX_MATERIAL_BYTES
    if "responses_reasoning" not in value:
        return False
    items = value["responses_reasoning"]
    return (type(items) is list and 0 < len(items) <= 32
            and all(type(item) is dict and item.keys() == {"type", "id", "summary", "encrypted_content"}
                    and item["type"] == "reasoning" and type(item["id"]) is str and 0 < len(item["id"]) <= 256
                    and item["summary"] == [] and type(item["encrypted_content"]) is str
                    and 0 < len(item["encrypted_content"]) <= _MAX_MATERIAL_BYTES for item in items)
            and sum(len(item["encrypted_content"].encode()) for item in items) <= _MAX_MATERIAL_BYTES)


def _id(route, authority, item_id):
    return hashlib.sha256(f"{route}:{authority}:{item_id}".encode("ascii")).hexdigest()[:32]


class ProviderProtocolRecords:
    """Own sealed local files under the existing pinned JSONL writer.

    These files are not OS-encrypted. Existing project tooling is barred from
    the Workbench data root; neither public event pages nor summaries read them.
    """

    def __init__(self, root: Path):
        self.history = ConversationHistory(root)

    def read(self, conversation_id, *, route, authority, item_ids):
        if (not protocol_key(route) or not protocol_key(authority) or len(item_ids) > _MAX_ITEMS
                or not all(valid_object_id(uid) for uid in item_ids)):
            raise HistoryError("conversation.provider_protocol_invalid")
        try:
            _regular(self.history.root / require_id(conversation_id), directory=True)
        except FileNotFoundError:
            return {}
        rows = self.history.events_by_id(conversation_id, tuple(_id(route, authority, uid) for uid in item_ids))
        result = {}
        for event in rows:
            payload = event["payload"]
            if (event["kind"] != "provider.protocol" or payload.keys() != {"item_id", "material"}
                    or not valid_object_id(payload["item_id"]) or event["event_id"] != _id(route, authority, payload["item_id"])
                    or not valid_material(payload["material"])):
                raise HistoryError("conversation.provider_protocol_invalid")
            result[payload["item_id"]] = payload["material"]
        return result

    def put(self, conversation_id, *, route, authority, uid, material):
        if not protocol_key(route) or not protocol_key(authority) or not valid_object_id(uid) or not valid_material(material):
            raise HistoryError("conversation.provider_protocol_invalid")
        key = _id(route, authority, uid)
        try:
            _regular(self.history.root / require_id(conversation_id), directory=True)
        except FileNotFoundError:
            self.history.ensure_empty(conversation_id)
        count, incomplete, event = self.history.locate(conversation_id, event_id=key)
        if incomplete:
            raise HistoryError("conversation.provider_protocol_unknown")
        payload = {"item_id": uid, "material": material}
        if event is not None:
            if event["kind"] != "provider.protocol" or event["payload"] != payload:
                raise HistoryError("conversation.provider_protocol_conflict")
            return
        if count >= _MAX_ITEMS:
            raise HistoryError("conversation.provider_protocol_limit")
        if len(json.dumps(payload, ensure_ascii=False).encode()) > MAX_EVENT_BYTES - 512:
            raise HistoryError("conversation.provider_protocol_limit")
        self.history.append(conversation_id, event_id=key, kind="provider.protocol", payload=payload, expected_sequence=count)

    def delete(self, conversation_id):
        self.history.delete_records(conversation_id)

    def close(self):
        self.history.close()
