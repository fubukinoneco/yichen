"""Strict conversation attachment commands over the existing attachment owner."""

from base64 import b64encode
import hashlib
import mimetypes
import os
from collections import OrderedDict
from pathlib import Path
from threading import Lock
from time import monotonic
from typing import Literal
from uuid import uuid4

from pydantic import Field

from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGatewayError
from core.yichen_llm_workbench.v2.agent_runtime.contracts import ConversationRequest, InteractiveAttachmentSource, ObjectId

from .attachments import ATTACHMENT_COPY_LIMIT, ConversationAttachments, SelectedFile
from .contracts import FrameworkError
from .wire import Digest
from core.yichen_llm_workbench.v2.conversations.history import _open_events, _regular
from core.yichen_llm_workbench.v2.store.store import _PinnedDirectoryAuthority


class Select(ConversationRequest):
    request_id: ObjectId
    limit: int = Field(default=4, ge=1, le=4)
    shortcut_ref: ObjectId | None = None


class Add(ConversationRequest):
    request_id: ObjectId
    selection_ref: ObjectId


class Remove(ConversationRequest):
    request_id: ObjectId
    attachment_id: ObjectId


class Preview(ConversationRequest):
    attachment_id: ObjectId
    max_bytes: int = Field(default=65536, ge=1, le=65536)


class VisualPreview(ConversationRequest):
    attachment_id: ObjectId
    offset: int = Field(ge=0, lt=ATTACHMENT_COPY_LIMIT)
    expected_sha256: Digest | None = None


class Desktop(ConversationRequest):
    attachment_id: ObjectId
    admission_ref: ObjectId
    action: Literal["copy", "open", "reveal"]


class List(ConversationRequest):
    cursor: ObjectId | None = None
    limit: int = Field(default=50, ge=1, le=100)


OPERATIONS = {"conversation.framework.attachment." + name: model for name, model in
              {"select": Select, "add": Add, "remove": Remove, "preview": Preview, "list": List,
               "visual_preview": VisualPreview, "desktop": Desktop}.items()}


def _model_image(media: str, header: bytes) -> bool:
    if media == "image/png":
        return header.startswith(b"\x89PNG\r\n\x1a\n")
    if media == "image/jpeg":
        return header.startswith(b"\xff\xd8\xff")
    if media == "image/gif":
        return header.startswith((b"GIF87a", b"GIF89a"))
    if media == "image/webp":
        return header.startswith(b"RIFF") and header[8:12] == b"WEBP"
    return False


class AttachmentPort:
    def __init__(self, framework, root):
        self.framework = framework
        self._selections = OrderedDict()
        self._requests = OrderedDict()
        self._lock = Lock()
        self.owner = ConversationAttachments(root, authorize=framework.authorize_attachment,
            resolve_selection=self._resolve_selection, existing_access=self._existing_access)

    def close(self):
        with self._lock:
            self._selections.clear()
            self._requests.clear()
        self.owner.close()

    def _resolve_selection(self, conversation_id, selection_id):
        actor = self.framework._actor()
        with self._lock:
            found = self._selections.get(selection_id)
            if found is None or found[:2] != (actor, conversation_id) or found[3] <= monotonic():
                raise FrameworkError("attachment_selection_expired")
            return found[2]

    def _existing_access(self, conversation_id, path, operation):
        actor, scope = self.framework.attachment_scope(conversation_id, "read")
        for grant in scope.directory_grant_refs:
            root = self.framework.directory_authority.resolve_grant(actor, grant)
            if path.is_relative_to(root):
                with _PinnedDirectoryAuthority((root, path.parent), create=False) as pinned:
                    _regular(path)
                    pinned.verify()
                    return True
        return False

    @staticmethod
    def public(record):
        return {key: record[key] for key in ("id", "name", "size", "kind")}

    def dispatch(self, operation, payload):
        request = OPERATIONS[operation].model_validate(payload)
        actor = self.framework._actor()
        right = "read" if isinstance(request, (List, Preview, VisualPreview, Desktop)) else "attach"
        _, scope = self.framework.attachment_scope(request.conversation_id, right)
        if scope.project_id != request.project_id:
            raise FrameworkError("attachment_scope_denied")
        conversation = request.conversation_id
        if isinstance(request, Select):
            return self._select(actor, request)
        if isinstance(request, Add):
            attachment = self.owner.add(conversation, request_id=request.request_id, selection_id=request.selection_ref)
            return {"request_id": request.request_id, "attachment": self.public(attachment)}
        if isinstance(request, Remove):
            self.owner.remove(conversation, request_id=request.request_id, attachment_id=request.attachment_id)
            return {"request_id": request.request_id, "attachment_id": request.attachment_id, "removed": True}
        if isinstance(request, Preview):
            content = self.owner.read(conversation, request.attachment_id, limit=request.max_bytes + 1)
            return {"attachment_id": request.attachment_id, "bytes_base64": b64encode(content[:request.max_bytes]).decode(),
                    "truncated": len(content) > request.max_bytes}
        if isinstance(request, VisualPreview):
            content, sha256, total = self.owner.read_visual_chunk(conversation, request.attachment_id,
                offset=request.offset, expected_sha256=request.expected_sha256)
            return {"attachment_id": request.attachment_id, "offset": request.offset, "size_bytes": total,
                    "sha256": sha256, "bytes_base64": b64encode(content).decode()}
        if isinstance(request, Desktop):
            def dispatch(path, name, copied):
                self.framework.attachment_scope(conversation, "attach")
                return self.framework._native_request("attachment.desktop", {
                    **request.model_dump(), "path": str(path), "name": name, "copied": copied,
                }, timeout=10.0)

            result = self.owner.with_desktop_file(conversation, request.attachment_id, dispatch)
            if result != {"performed": True}:
                raise FrameworkError("attachment_unavailable")
            return result
        rows = sorted(self.owner.list(conversation), key=lambda item: item["id"])
        after = [row for row in rows if request.cursor is None or row["id"] > request.cursor]
        page = after[:request.limit]
        return {"attachments": [self.public(row) for row in page],
                "next_cursor": page[-1]["id"] if len(after) > request.limit else None}

    def input_source(self, actor, scope, attachment_id):
        _, current = self.framework.attachment_scope(scope.conversation_id, "read")
        if current != scope:
            raise FrameworkError("attachment_scope_denied")
        with self.owner._lock:
            record = self.owner._state(scope.conversation_id).records.get(attachment_id)
            if record is None:
                raise FrameworkError("attachment_unavailable")
            record = dict(record)
        media = mimetypes.guess_type(record["name"])[0] or "application/octet-stream"
        path = self.owner._record_path(scope.conversation_id, record)
        copied = record["kind"] == "copy"
        with _open_events(path) as stream:
            info = os.fstat(stream.fileno())
            if (info.st_size != record["size"] or not copied
                    and (info.st_dev, info.st_ino) != (record["device"], record["inode"])):
                raise FrameworkError("attachment_changed")
            send_image = copied and media.startswith("image/") and _model_image(media, stream.read(12))
        # Storage ownership and provider transport are independent. Keep documents
        # and other non-vision inputs in the conversation's local file owner.
        if not send_image:
            return InteractiveAttachmentSource(attachment_id, record["name"], "reference", record["size"],
                                               media, None, str(path))

        def read_bytes():
            if self.framework._bound_actor(actor.subject_id, actor.workspace_id) is not actor:
                raise FrameworkError("attachment_denied")
            token = self.framework._native_context.set(actor)
            try:
                _, active = self.framework.attachment_scope(scope.conversation_id, "read")
                if active != scope:
                    raise FrameworkError("attachment_scope_denied")
                chunks = []
                for offset in range(0, record["size"], 1024 * 1024):
                    chunks.append(self.owner.read(scope.conversation_id, attachment_id, offset=offset,
                                                  limit=min(1024 * 1024, record["size"] - offset)))
                content = b"".join(chunks)
                if len(content) != record["size"] or hashlib.sha256(content).hexdigest() != record["sha256"]:
                    raise FrameworkError("attachment_changed")
                # Empty copies still need the same live selection check.
                if not content:
                    self.owner.read(scope.conversation_id, attachment_id, limit=1)
                return content
            finally:
                self.framework._native_context.reset(token)

        return InteractiveAttachmentSource(attachment_id, record["name"], "copy", record["size"], media,
                                           record["sha256"], None, read_bytes)

    def _select(self, actor, request):
        key = (actor, request.conversation_id, request.request_id)
        with self._lock:
            previous = self._requests.get(key)
            if previous is not None:
                limit, shortcut, result = previous
                if (limit, shortcut) != (request.limit, request.shortcut_ref):
                    raise FrameworkError("attachment_selection_conflict")
                if result is None:
                    raise FrameworkError("attachment_selection_pending")
                return result
            if len(self._requests) >= 128:
                self._requests.popitem(last=False)
            self._requests[key] = (request.limit, request.shortcut_ref, None)
        # Unknown native selection is not automatically shown again.
        native_request = {
            "project_id": request.project_id, "conversation_id": request.conversation_id, "limit": request.limit,
        }
        if request.shortcut_ref is not None:
            native_request.update(shortcut_ref=request.shortcut_ref, request_id=request.request_id)
        try:
            native = self.framework._native_request("attachment.select", native_request, timeout=90.0)
        except SidecarHostGatewayError as error:
            if request.shortcut_ref is None and error.code == "sidecar.host_request_timed_out":
                raise FrameworkError("attachment_selection_timed_out") from error
            raise
        if (type(native) is not dict or set(native) not in ({"paths"}, {"paths", "clipboard_name"})
                or type(native["paths"]) is not list
                or len(native["paths"]) > request.limit or any(type(path) is not str or not Path(path).is_absolute()
                                                             for path in native["paths"])):
            raise FrameworkError("attachment_selection_invalid")
        clipboard_name = native.get("clipboard_name")
        if "clipboard_name" in native and (request.shortcut_ref is None or type(clipboard_name) is not str
                                           or len(native["paths"]) != 1):
            raise FrameworkError("attachment_selection_invalid")
        self.framework.attachment_scope(request.conversation_id, "attach")
        selections = [SelectedFile.inspect(Path(path), clipboard_name=clipboard_name) for path in native["paths"]]
        items = [{"selection_ref": uuid4().hex, "name": selected.name, "size": selected.path.stat().st_size}
                 for selected in selections]
        result = {"request_id": request.request_id, "status": "selected" if items else "cancelled", "items": items}
        with self._lock:
            for selected, item in zip(selections, items, strict=True):
                self._selections[item["selection_ref"]] = (actor, request.conversation_id, selected, monotonic() + 600)
                while len(self._selections) > 128:
                    self._selections.popitem(last=False)
            self._requests[key] = (request.limit, request.shortcut_ref, result)
        return result
