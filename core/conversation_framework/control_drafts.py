"""Unsent text and original send intents, separate from published conversation history."""

from pydantic import Field

from core.yichen_llm_workbench.v2.agent_runtime.contracts import valid_object_id
from core.yichen_llm_workbench.v2.conversations.history import _load_json, _regular
from core.yichen_llm_workbench.v2.store.store import _atomic_write_bytes, _read_pinned_regular_file

from .contracts import FrameworkError
from .storage import STORAGE_FAILURES, canonical, digest
from .wire import ObjectId, StrictModel


class _Draft(StrictModel):
    revision: int = Field(default=0, ge=0, le=2**53 - 1)
    text: str = Field(default="", max_length=24576)
    pending: ObjectId | None = None
    operation: ObjectId | None = None
    fingerprint: str = ""
    receipt: dict | None = None


class _Document(StrictModel):
    version: int = Field(default=1, ge=1, le=1)
    drafts: dict[str, _Draft] = Field(default_factory=dict, max_length=8192)


class WorkbenchControlDrafts:
    """All calls are inside the existing conversation owner lock and target ACL."""

    def __init__(self, owner):
        self._owner = owner
        self._file = owner.root / "composer-drafts-v1.json"
        self._rows = None
        self._unknown = False

    def _key(self, session):
        self._owner._catalog.ensure_open()
        if self._unknown:
            raise FrameworkError("storage_result_unknown")
        if self._rows is None:
            try:
                self._rows = _Document.model_validate(_load_json(
                    _read_pinned_regular_file(self._file, max_bytes=8 * 1024**2))).drafts
            except FileNotFoundError:
                self._rows = {}
            except (*STORAGE_FAILURES, ValueError) as exc:
                raise FrameworkError("storage_unavailable") from exc
        return digest([session.owner_id, session.project_id, session.conversation_id])

    def _commit(self, key, row):
        updated = dict(self._rows)
        if row is None:
            updated.pop(key, None)
        else:
            updated[key] = row
        if len(updated) > 8192:
            raise FrameworkError("directory_capacity")
        raw = canonical(_Document(drafts=updated).model_dump(mode="json", exclude_none=True))
        if len(raw) > 8 * 1024**2:
            raise FrameworkError("directory_capacity")
        try:
            try:
                _regular(self._file)
            except FileNotFoundError:
                pass
            _atomic_write_bytes(self._file, raw, stage="conversation.framework.composer_drafts")
            self._owner._catalog.ensure_open()
        except STORAGE_FAILURES as exc:
            self._unknown = True
            raise FrameworkError("storage_result_unknown") from exc
        self._rows = updated

    @staticmethod
    def _view(row, include_text=False, offset=0, limit=512):
        if type(offset) is not int or offset < 0 or type(limit) is not int or not 1 <= limit <= 2048:
            raise FrameworkError("draft_invalid")
        return {"revision": row.revision, "byte_count": len(row.text.encode()), "has_text": bool(row.text),
                "send_pending": row.pending is not None, **({"text": row.text[offset:offset+limit],
                "next_offset": offset + limit if offset + limit < len(row.text) else None} if include_text else {})}

    def apply(self, session, action, operation_id, *, expected_revision=None, text=None, include_text=False,
              offset=0, limit=512, find=None, replace=None):
        key = self._key(session)
        row = self._rows.get(key, _Draft())
        if action == "draft_read":
            return self._view(row, include_text, offset, limit)
        if action not in {"draft_edit", "draft_patch", "draft_clear"} or not valid_object_id(operation_id):
            raise FrameworkError("draft_invalid")
        if (type(expected_revision) is not int or expected_revision < 0
                or any(value is not None and (not isinstance(value, str) or len(value) > 24576 or
                    any(0xd800 <= ord(char) <= 0xdfff or char == "\x00" for char in value))
                       for value in (text, find, replace))):
            raise FrameworkError("draft_invalid")
        fingerprint = digest([action, expected_revision, text, find, replace])
        if operation_id == row.operation and fingerprint == row.fingerprint:
            return self._view(row)
        if row.pending:
            raise FrameworkError("draft_send_unconfirmed")
        if row.operation == operation_id or expected_revision != row.revision:
            raise FrameworkError("draft_revision_conflict")
        if action == "draft_clear":
            text = ""
        if action == "draft_patch":
            if not isinstance(find, str) or not find or not isinstance(replace, str):
                raise FrameworkError("draft_invalid")
            at = row.text.find(find)
            if at < 0 or row.text.find(find, at + 1) != -1:
                raise FrameworkError("draft_patch_conflict")
            text = row.text[:at] + replace + row.text[at+len(find):]
        if not isinstance(text, str) or len(text.encode()) > 24576:
            raise FrameworkError("draft_invalid")
        row = _Draft(text=text, operation=operation_id, revision=row.revision + 1, fingerprint=fingerprint)
        self._commit(key, row)
        return self._view(row)

    def prepare_send(self, session, operation_id, expected_revision):
        key = self._key(session)
        row = self._rows.get(key, _Draft())
        fingerprint = digest(["draft_send", expected_revision])
        if row.operation == operation_id and row.fingerprint == fingerprint and row.receipt:
            return {"receipt": dict(row.receipt)}
        if row.pending:
            raise FrameworkError("draft_send_unconfirmed")
        if not valid_object_id(operation_id) or type(expected_revision) is not int or expected_revision < 0:
            raise FrameworkError("draft_invalid")
        if not row.text.strip():
            raise FrameworkError("draft_empty")
        if row.revision != expected_revision or row.operation == operation_id:
            raise FrameworkError("draft_revision_conflict")
        self._commit(key, row.model_copy(update={"pending": operation_id, "operation": operation_id,
                                                 "fingerprint": fingerprint, "receipt": None}))
        return {"request_id": operation_id, "text": row.text}

    def observe_send(self, session, operation_id):
        key = self._key(session)
        row = self._rows.get(key)
        if row and valid_object_id(operation_id) and row.operation == operation_id and (row.pending or row.receipt):
            return {"request_id": operation_id, **({"receipt": dict(row.receipt)} if row.receipt else {})}
        return None

    def finish_send(self, session, operation_id, *, receipt=None, not_executed=False):
        key = self._key(session)
        row = self._rows.get(key, _Draft())
        if row.pending != operation_id or not valid_object_id(operation_id):
            if row.operation == operation_id and row.receipt and isinstance(receipt, dict) and row.receipt == {
                    k: receipt.get(k) for k in row.receipt}:
                return self._view(row)
            raise FrameworkError("draft_send_unconfirmed")
        if receipt is None and not_executed:
            row = row.model_copy(update={"pending": None})
        elif (isinstance(receipt, dict) and receipt.get("action") == "start" and receipt.get("disposition") == "accepted"
              and receipt.get("request_id") == operation_id and valid_object_id(receipt.get("turn_id"))
              and valid_object_id(receipt.get("turn_epoch"))):
            minimal = {k: receipt[k] for k in ("action", "disposition", "request_id", "turn_id", "turn_epoch")}
            row = row.model_copy(update={"text": "", "revision": row.revision + 1, "pending": None, "receipt": minimal})
        else:
            raise FrameworkError("draft_send_unconfirmed")
        self._commit(key, row)
        return self._view(row)

    def retire(self, session):
        key = self._key(session)
        if key in self._rows:
            self._commit(key, None)
