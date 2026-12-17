"""Conversation-owned copies and revocable references to user-selected files.

Native selection and subject authorization belong to the framework host. A wire
path is never accepted as proof of a file selection, and external originals are
never candidates for deletion.
"""

from __future__ import annotations

from collections import OrderedDict
from collections.abc import Callable
from contextlib import AbstractContextManager
from dataclasses import asdict, dataclass, field
import hashlib
import os
from pathlib import Path
import re
from threading import RLock

from core.yichen_llm_workbench.v2.conversations.history import (
    ConversationHistory, HistoryWriteUnknown, _open_events, _regular, _signature, require_id,
)
from core.yichen_llm_workbench.v2.store.store import _PinnedDirectoryAuthority, _write_pinned_regular_file


ATTACHMENT_COPY_LIMIT = 10 * 1024 * 1024
PUBLIC_VIDEO_COPY_LIMIT = 16 * 1024 * 1024
MAX_READ_BYTES = 1024 * 1024


class AttachmentError(RuntimeError):
    def __init__(self, code: str):
        super().__init__(code)
        self.code = code


@dataclass(frozen=True, slots=True)
class SelectedFile:
    """A host-resolved native selector receipt, not a renderer request model."""

    path: Path
    device: int
    inode: int
    clipboard_name: str | None = None

    @property
    def name(self) -> str:
        return self.path.name if self.clipboard_name is None else self.clipboard_name

    @classmethod
    def inspect(cls, path: Path, *, clipboard_name: str | None = None) -> "SelectedFile":
        path = Path(os.path.abspath(path))
        with _PinnedDirectoryAuthority((path.parent,), create=False):
            info = _regular(path)
            if clipboard_name is not None and (clipboard_name not in {"clipboard.png", "clipboard.jpg", "clipboard.webp", "clipboard.gif"}
                                                or not 0 < info.st_size <= ATTACHMENT_COPY_LIMIT):
                raise AttachmentError("conversation.selection_invalid")
            return cls(path, info.st_dev, info.st_ino, clipboard_name)


@dataclass(slots=True)
class _Projection:
    sequence: int
    records: dict[str, dict]
    receipts: dict[str, dict]
    generated: dict[tuple[str, str, int, str, str], dict[str, GeneratedAttachmentOrigin]] = field(default_factory=dict)

    def add(self, record):
        if "generated_origin" in record:
            origin = GeneratedAttachmentOrigin(**record["generated_origin"])
            self.generated.setdefault(origin.turn, {})[record["id"]] = origin
        self.records[record["id"]] = record

    def remove(self, attachment_id):
        record = self.records.pop(attachment_id, None)
        if record is not None and "generated_origin" in record:
            turn = GeneratedAttachmentOrigin(**record["generated_origin"]).turn
            group = self.generated[turn]
            del group[attachment_id]
            if not group:
                del self.generated[turn]


@dataclass(frozen=True, slots=True)
class GeneratedAttachmentOrigin:
    project_id: str
    conversation_id: str
    owner_epoch: int
    turn_id: str
    turn_epoch: str
    tool_effect_id: str
    tool_timing_id: str
    attempt_ref: str
    attachment_ref: str
    proof_sha256: str

    @property
    def turn(self):
        return self.project_id, self.conversation_id, self.owner_epoch, self.turn_id, self.turn_epoch


class ConversationAttachments:
    def __init__(self, root: Path, *, authorize: Callable[[str, str], bool],
                 resolve_selection: Callable[[str, str], SelectedFile],
                 existing_access: Callable[[str, Path, str], bool]):
        self.root = Path(os.path.abspath(root))
        self.root.mkdir(parents=True, exist_ok=True)
        with _PinnedDirectoryAuthority((self.root,), create=False):
            for name in ("records", "copies"):
                (self.root / name).mkdir(exist_ok=True)
                _regular(self.root / name, directory=True)
        self._history = ConversationHistory(self.root / "records")
        self._authorize = authorize
        self._resolve_selection = resolve_selection
        self._existing_access = existing_access
        self._lock = RLock()
        self._cache: OrderedDict[str, _Projection] = OrderedDict()

    def close(self) -> None:
        with self._lock:
            self._cache.clear()
            self._history.close()

    def _allowed(self, conversation_id: str, operation: str) -> None:
        require_id(conversation_id)
        if self._authorize(conversation_id, operation) is not True:
            raise AttachmentError("conversation.attachment_denied")

    def _state(self, conversation_id: str, *, create: bool = False) -> _Projection:
        require_id(conversation_id)
        known = self._cache.get(conversation_id)
        if known is not None:
            self._cache.move_to_end(conversation_id)
            return known
        path = self.root / "records" / conversation_id
        if not path.exists():
            if not create:
                return _Projection(0, {}, {})
            self._history.create(conversation_id)
        value = _Projection(0, {}, {})
        while True:
            page = self._history.read(conversation_id, after_sequence=value.sequence)
            if page.tail_incomplete:
                raise AttachmentError("conversation.attachment_history_incomplete")
            for event in page.events:
                record = event["payload"]
                attachment_id = require_id(record.get("id"))
                if event["kind"] == "attachment.added":
                    if record.get("kind") not in {"copy", "reference"} or record.get("id") != event["event_id"]:
                        raise AttachmentError("conversation.attachment_history_invalid")
                    value.add(record)
                elif event["kind"] == "attachment.removed":
                    value.remove(attachment_id)
                else:
                    raise AttachmentError("conversation.attachment_history_invalid")
                value.receipts[event["event_id"]] = {"kind": event["kind"], "payload": record}
            value.sequence = page.next_sequence
            if not page.has_more:
                break
        self._cache[conversation_id] = value
        while len(self._cache) > 32:
            self._cache.popitem(last=False)
        return value

    def _append(self, conversation_id: str, state: _Projection, event_id: str, kind: str, payload: dict) -> None:
        try:
            self._history.append(conversation_id, event_id=event_id, kind=kind, payload=payload,
                                 expected_sequence=state.sequence)
        except HistoryWriteUnknown:
            self._cache.pop(conversation_id, None)
            raise
        state.sequence += 1
        state.receipts[event_id] = {"kind": kind, "payload": payload}

    @staticmethod
    def _public(record: dict) -> dict:
        return {key: record[key] for key in ("id", "name", "size", "kind")} | (
            {"path": record["path"], "temporary_read": True} if record["kind"] == "reference" else {})

    def list(self, conversation_id: str) -> tuple[dict, ...]:
        with self._lock:
            self._allowed(conversation_id, "read")
            return tuple(self._public(item) for item in self._state(conversation_id).records.values())

    def generated_for_turns(self, conversation_id, project_id, owner_epoch, turns):
        """Read current records in commit order; only the caller proves delivery."""
        with self._lock:
            self._allowed(conversation_id, "read")
            state = self._state(conversation_id)
            result = {}
            for turn in turns:
                rows = []
                for uid, origin in state.generated.get((project_id, conversation_id, owner_epoch, *turn), {}).items():
                    record = state.records[uid]
                    dimensions = {key: record[key] for key in ("width", "height") if key in record}
                    # Presentation anchor only. Reads still require this exact live attachment and scope.
                    rows.append((self._public(record) | dimensions | {"media_ref": "artifact:" + record["sha256"]}, origin))
                if rows:
                    result[turn] = rows
            return result

    def add(self, conversation_id: str, *, request_id: str, selection_id: str) -> dict:
        require_id(request_id)
        if type(selection_id) is not str or not 1 <= len(selection_id) <= 256:
            raise AttachmentError("conversation.selection_invalid")
        with self._lock:
            self._allowed(conversation_id, "attach")
            state = self._state(conversation_id, create=True)
            previous = state.receipts.get(request_id)
            if previous is not None:
                record = previous["payload"]
                if previous["kind"] != "attachment.added" or record.get("selection_id") != selection_id:
                    raise AttachmentError("conversation.attachment_request_conflict")
                if request_id not in state.records:
                    raise AttachmentError("conversation.attachment_removed")
                return self._public(record)
            selected = self._resolve_selection(conversation_id, selection_id)
            if type(selected) is not SelectedFile:
                raise AttachmentError("conversation.selection_invalid")
            source = selected.path
            with _open_events(source) as stream:
                info = os.fstat(stream.fileno())
                if (info.st_dev, info.st_ino) != (selected.device, selected.inode):
                    raise AttachmentError("conversation.selected_file_changed")
                if selected.clipboard_name is not None and not 0 < info.st_size <= ATTACHMENT_COPY_LIMIT:
                    raise AttachmentError("conversation.selected_file_changed")
                record = {"id": request_id, "selection_id": selection_id, "name": selected.name,
                          "size": info.st_size, "kind": "reference", "path": str(source),
                          "device": info.st_dev, "inode": info.st_ino}
                if info.st_size <= ATTACHMENT_COPY_LIMIT:
                    content = stream.read(ATTACHMENT_COPY_LIMIT + 1)
                    if len(content) != info.st_size:
                        raise AttachmentError("conversation.selected_file_changed")
                    destination = self.root / "copies" / conversation_id
                    destination.mkdir(exist_ok=True)
                    with _PinnedDirectoryAuthority((destination,), create=False):
                        target = destination / request_id
                        if target.exists():
                            # A previous uncertain append may have left this owned copy. Never overwrite it.
                            raise AttachmentError("conversation.attachment_copy_pending_reconciliation")
                        _write_pinned_regular_file(target, content, create_only=True)
                    record = {key: record[key] for key in ("id", "selection_id", "name", "size")} | {
                        "kind": "copy", "sha256": hashlib.sha256(content).hexdigest()}
                current = os.fstat(stream.fileno())
                if (current.st_size, current.st_mtime_ns) != (info.st_size, info.st_mtime_ns):
                    raise AttachmentError("conversation.selected_file_changed")
            self._allowed(conversation_id, "attach")
            self._append(conversation_id, state, request_id, "attachment.added", record)
            state.add(record)
            return self._public(record)

    def publish_generated(
        self, conversation_id: str, *, request_id: str, name: str, content: bytes,
        sha256: str, receipt_ref: str, commit_guard: Callable[[], AbstractContextManager],
        origin: GeneratedAttachmentOrigin | None = None,
    ) -> dict:
        """Commit the exact owned PNG, not a renderer-selected file or path."""
        require_id(request_id)
        if (not isinstance(name, str) or re.fullmatch(r"[a-z][a-z0-9_-]{0,79}\.png", name) is None
                or type(content) is not bytes or not 0 < len(content) <= ATTACHMENT_COPY_LIMIT
                or not content.startswith(b"\x89PNG\r\n\x1a\n")
                or hashlib.sha256(content).hexdigest() != sha256
                or not isinstance(receipt_ref, str) or not 1 <= len(receipt_ref) <= 192):
            raise AttachmentError("conversation.generated_attachment_invalid")
        record = {"id": request_id, "name": name, "size": len(content), "kind": "copy",
                  "sha256": sha256, "generated_receipt_ref": receipt_ref}
        if origin is not None:
            if origin.conversation_id != conversation_id:
                raise AttachmentError("conversation.generated_attachment_invalid")
            record["generated_origin"] = asdict(origin)
            self._png_dimensions(record, content)
        return self._publish_owned_copy(conversation_id, request_id, content, record, commit_guard)

    @staticmethod
    def _png_dimensions(record, content):
        if len(content) >= 24 and content[8:16] == b"\0\0\0\rIHDR":
            width, height = int.from_bytes(content[16:20], "big"), int.from_bytes(content[20:24], "big")
            if 0 < width < 2**31 and 0 < height < 2**31:
                record.update(width=width, height=height)

    def publish_public_media(
        self, conversation_id: str, *, request_id: str, name: str, content: bytes, mime_type: str,
        source_url: str, sha256: str, receipt_ref: str, commit_guard: Callable[[], AbstractContextManager],
        origin: GeneratedAttachmentOrigin,
    ) -> dict:
        """Own a proven public import without authorizing any local selection or file path."""
        from core.web_search.public_media import PublicMediaError, canonical_media_url, has_mp4_signature

        require_id(request_id)
        try:
            canonical = canonical_media_url(source_url)
        except PublicMediaError as error:
            raise AttachmentError("conversation.generated_attachment_invalid") from error
        image = mime_type == "image/png"
        video = mime_type == "video/mp4"
        extension = "png" if image else "mp4"
        if (not (image or video) or canonical != source_url
                or type(origin) is not GeneratedAttachmentOrigin or origin.conversation_id != conversation_id
                or not isinstance(name, str) or re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,95}\." + extension, name) is None
                or type(content) is not bytes or not 0 < len(content) <= (8 * 1024 * 1024 if image else PUBLIC_VIDEO_COPY_LIMIT)
                or (image and not content.startswith(b"\x89PNG\r\n\x1a\n"))
                or (video and not has_mp4_signature(content))
                or hashlib.sha256(content).hexdigest() != sha256
                or not isinstance(receipt_ref, str) or not 1 <= len(receipt_ref) <= 192):
            raise AttachmentError("conversation.generated_attachment_invalid")
        record = {"id": request_id, "name": name, "size": len(content), "kind": "copy", "sha256": sha256,
                  "generated_receipt_ref": receipt_ref, "generated_origin": asdict(origin),
                  "public_media_mime": mime_type, "source_url": source_url}
        if image:
            self._png_dimensions(record, content)
        return self._publish_owned_copy(conversation_id, request_id, content, record, commit_guard)

    def _publish_owned_copy(self, conversation_id, request_id, content, record, commit_guard):
        with self._lock:
            self._allowed(conversation_id, "attach")
            with commit_guard():
                pass
            state = self._state(conversation_id, create=True)
            previous = state.receipts.get(request_id)
            if previous is not None:
                if previous != {"kind": "attachment.added", "payload": record}:
                    raise AttachmentError("conversation.attachment_request_conflict")
                if request_id not in state.records:
                    raise AttachmentError("conversation.attachment_removed")
                with commit_guard():
                    return self._public(record)
            destination = self.root / "copies" / conversation_id
            destination.mkdir(exist_ok=True)
            remove_on_denial = False
            with _PinnedDirectoryAuthority((destination,), create=False):
                target = destination / request_id
                if target.exists():
                    with _open_events(target) as stream:
                        if stream.read(len(content) + 1) != content:
                            raise AttachmentError("conversation.generated_attachment_conflict")
                else:
                    _write_pinned_regular_file(target, content, create_only=True)
                    remove_on_denial = "public_media_mime" in record
            try:
                self._allowed(conversation_id, "attach")
                with commit_guard():
                    # Once append starts, the original outcome may be unknown.
                    remove_on_denial = False
                    self._append(conversation_id, state, request_id, "attachment.added", record)
                    state.add(record)
            finally:
                if remove_on_denial:
                    self._delete_copy(conversation_id, request_id)
            return self._public(record)

    @staticmethod
    def _copy_limit(record):
        if record.get("public_media_mime") == "video/mp4" and "generated_origin" in record:
            return PUBLIC_VIDEO_COPY_LIMIT
        return ATTACHMENT_COPY_LIMIT

    def _delete_copy(self, conversation_id: str, attachment_id: str) -> None:
        directory = self.root / "copies" / require_id(conversation_id)
        if not directory.exists():
            return
        with _PinnedDirectoryAuthority((directory,), create=False):
            path = directory / require_id(attachment_id)
            try:
                _regular(path)
            except FileNotFoundError:
                return
            path.unlink()

    def _record_path(self, conversation_id: str, record: dict) -> Path:
        if record["kind"] == "copy":
            return self.root / "copies" / require_id(conversation_id) / require_id(record["id"])
        return Path(record["path"])

    def remove(self, conversation_id: str, *, attachment_id: str, request_id: str) -> None:
        require_id(attachment_id)
        require_id(request_id)
        with self._lock:
            self._allowed(conversation_id, "attach")
            state = self._state(conversation_id, create=True)
            prior = state.receipts.get(request_id)
            if prior is not None:
                if prior != {"kind": "attachment.removed", "payload": {"id": attachment_id}}:
                    raise AttachmentError("conversation.attachment_request_conflict")
            else:
                if attachment_id not in state.records:
                    raise AttachmentError("conversation.attachment_unavailable")
                self._append(conversation_id, state, request_id, "attachment.removed", {"id": attachment_id})
                state.remove(attachment_id)
            # Only a generated internal copy path is eligible, never a metadata path or original file.
            self._delete_copy(conversation_id, attachment_id)

    def read(self, conversation_id: str, attachment_id: str, *, offset: int = 0, limit: int = 64 * 1024) -> bytes:
        require_id(attachment_id)
        if type(offset) is not int or offset < 0 or type(limit) is not int or not 1 <= limit <= MAX_READ_BYTES:
            raise AttachmentError("conversation.attachment_range_invalid")
        with self._lock:
            self._allowed(conversation_id, "read")
            record = self._state(conversation_id).records.get(attachment_id)
            if record is None:
                raise AttachmentError("conversation.attachment_unavailable")
            path = self._record_path(conversation_id, record)
            with _open_events(path) as stream:
                info = os.fstat(stream.fileno())
                if record["kind"] == "reference" and (info.st_dev, info.st_ino) != (record["device"], record["inode"]):
                    raise AttachmentError("conversation.selected_file_changed")
                stream.seek(offset)
                content = stream.read(limit)
                current = os.fstat(stream.fileno())
                if (current.st_size, current.st_mtime_ns) != (info.st_size, info.st_mtime_ns):
                    raise AttachmentError("conversation.selected_file_changed")
            self._allowed(conversation_id, "read")
            return content

    def read_for_tool(self, conversation_id: str, attachment_id: str, *, signature: tuple[int, int, int, int],
                      offset: int, limit: int) -> bytes:
        """Read from the exact file approved by the conversation's tool policy."""
        require_id(attachment_id)
        with self._lock:
            self._allowed(conversation_id, "read")
            record = self._state(conversation_id).records.get(attachment_id)
            if record is None:
                raise AttachmentError("conversation.attachment_unavailable")
            with _open_events(self._record_path(conversation_id, record)) as stream:
                info = os.fstat(stream.fileno())
                if _signature(info) != signature or info.st_size != record["size"]:
                    raise AttachmentError("conversation.selected_file_changed")
                if record["kind"] == "copy":
                    if info.st_size > self._copy_limit(record):
                        raise AttachmentError("conversation.selected_file_changed")
                    data = stream.read(info.st_size + 1)
                    if len(data) != info.st_size or hashlib.sha256(data).hexdigest() != record["sha256"]:
                        raise AttachmentError("conversation.selected_file_changed")
                    content = data[offset:offset + limit]
                else:
                    if (info.st_dev, info.st_ino) != (record["device"], record["inode"]):
                        raise AttachmentError("conversation.selected_file_changed")
                    stream.seek(offset)
                    content = stream.read(limit)
                if _signature(os.fstat(stream.fileno())) != signature:
                    raise AttachmentError("conversation.selected_file_changed")
            self._allowed(conversation_id, "read")
            return content

    def read_visual_chunk(self, conversation_id: str, attachment_id: str, *, offset: int,
                          expected_sha256: str | None) -> tuple[bytes, str, int]:
        """Return one bounded part of an exact owned copy, never an external file stream."""
        require_id(attachment_id)
        with self._lock:
            self._allowed(conversation_id, "read")
            record = self._state(conversation_id).records.get(attachment_id)
            if (record is None or record["kind"] != "copy" or not 0 < record["size"] <= self._copy_limit(record)
                    or offset < 0 or offset >= record["size"] or offset % MAX_READ_BYTES != 0):
                raise AttachmentError("conversation.attachment_unavailable")
            sha256, total = record["sha256"], record["size"]
            if (offset == 0 and expected_sha256 is not None) or (offset > 0 and expected_sha256 != sha256):
                raise AttachmentError("conversation.attachment_changed")
            length = min(MAX_READ_BYTES, total - offset)
            content = self.read(conversation_id, attachment_id, offset=offset, limit=length)
            if len(content) != length:
                raise AttachmentError("conversation.attachment_changed")
            return content, sha256, total

    def grants_path(self, conversation_id: str, path: Path, operation: str) -> bool:
        """Selection grants only reading; pre-existing framework rights remain independent."""
        if operation not in {"read", "write"}:
            return False
        with self._lock:
            self._allowed(conversation_id, "read")
            path = Path(os.path.abspath(path))
            if self._existing_access(conversation_id, path, operation) is True:
                return True
            if operation != "read":
                return False
            for record in self._state(conversation_id).records.values():
                if record["kind"] != "reference" or Path(record["path"]) != path:
                    continue
                with _PinnedDirectoryAuthority((path.parent,), create=False):
                    info = _regular(path)
                    return (info.st_dev, info.st_ino) == (record["device"], record["inode"])
            return False

    def with_desktop_file(self, conversation_id: str, attachment_id: str, dispatch: Callable):
        """Keep the owned regular file and its parent pinned across native dispatch."""
        require_id(attachment_id)
        with self._lock:
            self._allowed(conversation_id, "read")
            record = self._state(conversation_id).records.get(attachment_id)
            if record is None:
                raise AttachmentError("conversation.attachment_unavailable")
            copied = record["kind"] == "copy"
            path = self._record_path(conversation_id, record)
            with _open_events(path) as stream:
                info = os.fstat(stream.fileno())
                if copied:
                    if info.st_size != record["size"] or info.st_size > self._copy_limit(record):
                        raise AttachmentError("conversation.selected_file_changed")
                    if hashlib.sha256(stream.read(info.st_size + 1)).hexdigest() != record["sha256"]:
                        raise AttachmentError("conversation.selected_file_changed")
                elif (info.st_dev, info.st_ino) != (record["device"], record["inode"]):
                    raise AttachmentError("conversation.selected_file_changed")
                self._allowed(conversation_id, "read")
                return dispatch(path, record["name"], copied)

    def delete_owned(self, conversation_id: str) -> None:
        """Framework-only cleanup after session revocation and all effect owners have settled."""
        require_id(conversation_id)
        with self._lock:
            directory = self.root / "copies" / conversation_id
            if directory.exists():
                with _PinnedDirectoryAuthority((directory,), create=False):
                    names = tuple(path.name for path in directory.iterdir())
                    for name in names:
                        require_id(name)
                        _regular(directory / name)
                    for name in names:
                        self._delete_copy(conversation_id, name)
                directory.rmdir()
            self._history.delete_records(conversation_id)
            self._cache.pop(conversation_id, None)
