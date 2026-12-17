"""Owned conversation files, independent of Task retention and execution."""

from __future__ import annotations

from array import array
from bisect import bisect_right
from collections import OrderedDict, deque
from contextlib import contextmanager
from dataclasses import dataclass, field
import hashlib
from itertools import islice
import json
import math
import os
from pathlib import Path
import re
import stat
from threading import RLock

from core.openai_wire import ASSISTANT_MESSAGE_PHASES
from core.shared.sequence_mcp_wire import MCP_HISTORY_FIELD, _interactive_history_binding_valid
from core.shared.sequence_edit_wire import EDIT_HISTORY_FIELD, valid_edit_history

from ..agent_runtime.context import (
    RolloutCheckpoint, RolloutEntry, RolloutRef, RolloutSnapshot, exchange_index_text, exchange_projection,
    source_digest, valid_rollout_event,
)
from ..store.store import (
    LedgerCorruptionError,
    StoreUnavailableError,
    TaskExecutionStore,
    _DetachedWriterFileLock,
    _PinnedDirectoryAuthority,
    _WriterFileLock,
    _fsync_directory,
    _open_windows_regular_file,
    _write_pinned_regular_file,
)


class HistoryError(RuntimeError):
    pass


class HistoryWriteUnknown(HistoryError):
    def __init__(self, conversation_id: str, sequence: int, event_id: str):
        super().__init__("conversation.event_write_unknown")
        self.conversation_id = conversation_id
        self.sequence = sequence
        self.event_id = event_id


@dataclass(frozen=True, slots=True)
class TerminalTurn:
    turn_epoch: str
    state: str
    reply_excerpt: str | None = None


_ID = re.compile(r"[a-f0-9]{32}\Z")
MAX_EVENT_BYTES = 256 * 1024
MAX_PAGE_EVENTS = 100
MAX_PAGE_BYTES = 512 * 1024
MAX_SEED_BYTES = 16 * 1024 * 1024
_INDEX_STRIDE = 128
_MAX_CACHED_INDEXES = 32
_MAX_INDEX_BYTES = 8 * 1024 * 1024
_MAX_ROLLOUT_READ_BYTES = 16 * 1024 * 1024
_EVENT_FIELDS = {"version", "sequence", "event_id", "kind", "payload"}
HISTORY_EVENT_VERSIONS = (1, 2)


def require_id(value: str) -> str:
    if type(value) is not str or not _ID.fullmatch(value):
        raise HistoryError("conversation.invalid_id")
    return value


def _own_writer(path: Path) -> _DetachedWriterFileLock:
    try:
        _regular(path)
    except FileNotFoundError:
        pass
    writer = _WriterFileLock(path, blocking=False)
    writer.__enter__()
    try:
        # A context-owned lock is reentrant and cannot be held by this service.
        owned = writer._detach_for_live_epoch()
    except BaseException:
        writer.__exit__(None, None, None)
        raise
    try:
        owned.verify_live_epoch_hold()
    except BaseException:
        owned.close()
        raise
    return owned


def _regular(path: Path, *, directory: bool = False) -> os.stat_result:
    value = path.lstat()
    if TaskExecutionStore._is_redirected_path(path):
        raise HistoryError("conversation.link_rejected")
    if directory:
        if not stat.S_ISDIR(value.st_mode):
            raise HistoryError("conversation.storage_unavailable")
    elif not stat.S_ISREG(value.st_mode) or value.st_nlink != 1:
        raise HistoryError("conversation.storage_unavailable")
    return value


def _signature(value: os.stat_result) -> tuple[int, int, int, int]:
    return value.st_dev, value.st_ino, value.st_size, value.st_mtime_ns


@contextmanager
def _open_events(path: Path, *, writable: bool = False):
    with _PinnedDirectoryAuthority((path.parent,), create=False) as parent:
        expected = _regular(path)
        if os.name == "nt":
            stream, _ = _open_windows_regular_file(
                path,
                desired_access=0xC0000000 if writable else 0x80000000,
                share_mode=0x00000001 | 0x00000002,  # no FILE_SHARE_DELETE
                creation_disposition=3,  # OPEN_EXISTING
                flags_and_attributes=0x00000080 | 0x00200000,  # NORMAL | OPEN_REPARSE_POINT
                descriptor_flags=(os.O_RDWR if writable else os.O_RDONLY) | os.O_BINARY,
                mode="r+b" if writable else "rb",
            )
        else:
            flags = (os.O_RDWR if writable else os.O_RDONLY) | getattr(os, "O_NOFOLLOW", 0)
            stream = os.fdopen(os.open(path, flags), "r+b" if writable else "rb")
        with stream:
            opened = os.fstat(stream.fileno())
            if (not stat.S_ISREG(opened.st_mode) or opened.st_nlink != 1
                    or _signature(opened) != _signature(expected)):
                raise HistoryError("conversation.history_changed")
            parent.verify_live_epoch_hold()
            yield stream
            if _signature(os.fstat(stream.fileno())) != _signature(_regular(path)):
                raise HistoryError("conversation.history_changed")


def _unique_object(pairs: list[tuple[str, object]]) -> dict:
    value = {}
    for key, item in pairs:
        if key in value:
            raise ValueError("duplicate JSON field")
        value[key] = item
    return value


def _reject_nonfinite(_value: str):
    raise ValueError("non-finite JSON value")


def _finite_float(value: str) -> float:
    decoded = float(value)
    if not math.isfinite(decoded):
        raise ValueError("non-finite JSON value")
    return decoded


def _load_json(content: bytes):
    return json.loads(content.decode("utf-8"), object_pairs_hook=_unique_object,
                      parse_constant=_reject_nonfinite, parse_float=_finite_float)


def _kind_valid(kind: object) -> bool:
    return type(kind) is str and 1 <= len(kind) <= 80


def _event_version(kind: str, payload: dict) -> int:
    if kind == "queue.state":
        entry = payload.get("_entry")
        if "_promotion" in payload or (type(entry) is dict and "_question_ui" in entry):
            return 2
    if (kind == "turn.command" and "question_reply" in payload
            or kind == "turn.state" and "workbench_question" in payload):
        return 2
    if kind in {"approval.requested", "approval.resolved"}:
        preview = payload.get("preview")
        if ({"reviewer_reason", "_reviewer_reason_subject", "_approval_preview_subject", "feedback_pending"} & payload.keys()
                or (kind == "approval.requested" and type(preview) is dict and "model_explanation" in preview)):
            return 2
    if (kind == "tool.state" and payload.get("state") == "approval_feedback_pending"
            or kind == "item.completed" and payload.get("status") == "approval_feedback_pending"):
        return 2
    return 1


def _decode_event(line: bytes, sequence: int | None) -> dict:
    if not 0 < len(line) <= MAX_EVENT_BYTES or not line.endswith(b"\n"):
        raise HistoryError("conversation.history_incomplete")
    try:
        event = _load_json(line)
        if (type(event) is not dict or event.keys() != _EVENT_FIELDS
                or type(event["version"]) is not int or event["version"] not in HISTORY_EVENT_VERSIONS
                or type(event["sequence"]) is not int or event["sequence"] < 1
                or (sequence is not None and event["sequence"] != sequence)
                or not _kind_valid(event["kind"]) or type(event["payload"]) is not dict):
            raise ValueError("invalid event envelope")
        # Some development histories already carry these fields under v1.
        # Read them in place; only new extension frames use the v2 tag.
        if event["version"] == 2 and _event_version(event["kind"], event["payload"]) != 2:
            raise ValueError("invalid history extension")
        require_id(event["event_id"])
    except (ValueError, HistoryError, RecursionError) as error:
        raise HistoryError("conversation.history_invalid") from error
    return event


def _encode_event(event: dict) -> bytes:
    try:
        encoded = (json.dumps(event, ensure_ascii=False, sort_keys=True, separators=(",", ":"),
                              allow_nan=False) + "\n").encode("utf-8")
    except (ValueError, TypeError, RecursionError) as error:
        raise HistoryError("conversation.event_invalid") from error
    if len(encoded) > MAX_EVENT_BYTES:
        raise HistoryError("conversation.event_too_large")
    return encoded


@dataclass(frozen=True, slots=True)
class EventPage:
    events: tuple[dict, ...]
    next_sequence: int
    has_more: bool
    tail_incomplete: bool = False


def _read_window_ending_at(stream, end: int, limit: int, *, count: int | None) -> EventPage:
    # One extra full event covers a crash fragment; one byte finds its delimiter.
    start = max(0, end - MAX_PAGE_BYTES - MAX_EVENT_BYTES - 1)
    stream.seek(start)
    block = stream.read(end - start)
    if len(block) != end - start:
        raise HistoryError("conversation.history_changed")
    complete_end = len(block) if not block or block.endswith(b"\n") else block.rfind(b"\n") + 1
    incomplete = complete_end != len(block)
    if incomplete and (count is not None or len(block) - complete_end > MAX_EVENT_BYTES
                       or (start and not complete_end)):
        raise HistoryError("conversation.history_invalid")
    cursor = count
    events = []
    position = complete_end
    while position and len(events) < limit:
        delimiter = block.rfind(b"\n", 0, position - 1)
        if delimiter < 0 and start:
            break
        first = delimiter + 1
        if complete_end - first > MAX_PAGE_BYTES:
            break
        event = _decode_event(block[first:position], None if cursor is None else cursor - len(events))
        if cursor is None:
            cursor = event["sequence"]
        if (event["sequence"] == 1) != (start + first == 0):
            raise HistoryError("conversation.history_invalid")
        events.append(event)
        position = first
    if complete_end and not events:
        raise HistoryError("conversation.history_invalid")
    return EventPage(tuple(reversed(events)), cursor or 0, False, incomplete)


@dataclass(frozen=True, slots=True)
class UsageEventPage:
    events: tuple[dict, ...]
    next_sequence: int
    through_sequence: int
    history_identity: tuple[int, int]
    has_more: bool
    tail_incomplete: bool
    legacy_coverage: bool


@dataclass(slots=True)
class _PartialMessage:
    role: str
    turn: tuple[str, str] | None
    attachment_ids: tuple[str, ...]
    positions: list[int] = field(default_factory=list)
    digest: object = field(default_factory=hashlib.sha256)
    size_bytes: int = 0
    phase: str | None = None


def _turn(payload: dict) -> tuple[str, str] | None:
    turn, epoch = payload.get("turn_id"), payload.get("turn_epoch")
    return (turn, epoch) if all(type(value) is str and _ID.fullmatch(value) for value in (turn, epoch)) else None


@dataclass(slots=True)
class _HistoryIndex:
    offsets: array
    count: int
    signature: tuple[int, int, int, int]
    tail_incomplete: bool = False
    event_positions: dict[str, int] = field(default_factory=dict)
    receipt_positions: dict[str, int] = field(default_factory=dict)
    message_positions: deque[tuple[int, ...]] = field(default_factory=lambda: deque(maxlen=100))
    partial_messages: dict[str, _PartialMessage] = field(default_factory=dict)
    unsettled_turns: dict[str, tuple[str, str]] = field(default_factory=dict)
    last_terminal_turn: tuple[int, int] | None = None
    pending_continuations: dict[str, tuple[int, int]] = field(default_factory=dict)
    unsettled_effects: set[str] = field(default_factory=set)
    sequence_mcp_positions: dict[str, int] = field(default_factory=dict)
    sequence_mcp_malformed: set[str] = field(default_factory=set)
    sequence_edit_positions: dict[str, int] = field(default_factory=dict)
    sequence_edit_malformed: set[str] = field(default_factory=set)
    pending_approvals: dict[str, int] = field(default_factory=dict)
    timing_positions: dict[str, tuple[int, int]] = field(default_factory=dict)
    open_timing_ids: set[str] = field(default_factory=set)
    queue_position: int = 0
    queue_entry_positions: dict[str, int] = field(default_factory=dict)
    rollout_positions: dict[int, RolloutRef] = field(default_factory=dict)
    rollout_items: dict[str, RolloutRef] = field(default_factory=dict)
    rollout_replacements: dict[str, int] = field(default_factory=dict)
    checkpoint: RolloutCheckpoint | None = None
    checkpoint_covered: set[int] = field(default_factory=set)
    checkpoint_visible: dict[int, RolloutRef] | None = None
    usage_positions: array = field(default_factory=lambda: array("Q"))
    usage_offsets: array = field(default_factory=lambda: array("Q"))
    legacy_model_waits: set[tuple[str, str]] = field(default_factory=set)
    recorded_usage_turns: set[tuple[str, str]] = field(default_factory=set)
    usage_steps: set[str] = field(default_factory=set)
    model_usage_gaps: set[str] = field(default_factory=set)
    workbench_context_position: int = 0
    workbench_compactions: dict[str, int] = field(default_factory=dict)

    def note(self, event: dict, *, offset: int, rollout_checked: bool = False, timing=()) -> None:
        sequence, kind, payload = event["sequence"], event["kind"], event["payload"]
        self.event_positions.setdefault(event["event_id"], sequence)
        for segment in timing:
            uid = segment["segment_id"]
            self.timing_positions[uid] = sequence, offset
            if segment["state"] == "open":
                self.open_timing_ids.add(uid)
            else:
                self.open_timing_ids.discard(uid)
            if segment["kind"] in {"model", "compaction"}:
                step = segment["model_step_id"]
                if segment.get("outcome") == "not_executed" or step in self.usage_steps:
                    self.model_usage_gaps.discard(step)
                else:
                    self.model_usage_gaps.add(step)
                if (key := _turn(segment)) is not None:
                    self.recorded_usage_turns.add(key)
                    self.legacy_model_waits.discard(key)
        if kind == "model.usage":
            self.usage_positions.append(sequence)
            self.usage_offsets.append(offset)
            step = payload.get("step_id")
            if type(step) is str and _ID.fullmatch(step):
                self.usage_steps.add(step)
                self.model_usage_gaps.discard(step)
            if (key := _turn(payload)) is not None:
                self.recorded_usage_turns.add(key)
                self.legacy_model_waits.discard(key)
        elif kind == "turn.state" and payload.get("state") == "waiting_model":
            if (key := _turn(payload)) is not None and key not in self.recorded_usage_turns:
                self.legacy_model_waits.add(key)
        if kind == "message" and payload.get("role") in ("user", "assistant") and type(payload.get("text")) is str:
            self.note_message(sequence, payload)
        if (kind == "item.completed" and payload.get("item_type") in ("user_message", "assistant_message")
                and type(payload.get("text")) is str):
            self.note_message(sequence, {**payload, "message_id": payload.get("item_id"),
                "role": "user" if payload["item_type"] == "user_message" else "assistant"})
        if kind == "rollout.exchange":
            if not rollout_checked:
                self.validate_rollout(event)
            text_size_bytes, text_sha256 = exchange_index_text(payload["messages"])
            ref = RolloutRef((sequence,), self._digest_payload(payload), _turn(payload), "exchange",
                             authority_revision=payload["authority_revision"],
                             replaces_item_ids=tuple(payload["replaces_item_ids"]),
                             text_size_bytes=text_size_bytes, text_sha256=text_sha256)
            self.rollout_positions[sequence] = ref
            for item_id in ref.replaces_item_ids:
                self.rollout_replacements[item_id] = sequence
            if self.checkpoint_visible is not None and self.checkpoint_for(ref.authority_revision) is not None:
                for item_id in ref.replaces_item_ids:
                    self.checkpoint_visible.pop(self.rollout_items[item_id].sequence, None)
                self.checkpoint_visible[sequence] = ref
        elif kind == "rollout.compacted":
            if not rollout_checked:
                self.validate_rollout(event)
            if payload["previous_checkpoint_id"] is None:
                self.checkpoint_covered.clear()
            self.checkpoint_covered.update(payload["covered_sequences"])
            self.checkpoint = RolloutCheckpoint(sequence, {key: value for key, value in payload.items()
                                                          if key not in {"turn_id", "turn_epoch"}})
            if self.checkpoint_visible is None or payload["previous_checkpoint_id"] is None:
                self.checkpoint_visible = {ref.sequence: ref for ref in self._visible_rollout_raw(payload["authority_revision"])}
            else:
                for covered in payload["covered_sequences"]:
                    self.checkpoint_visible.pop(covered, None)
        elif kind == "queue.state":
            from ..agent_runtime.queue import validate_queue_event
            if not validate_queue_event(payload):
                raise HistoryError("conversation.history_invalid")
            self.queue_position = sequence
            remaining = {entry["entry_id"] for entry in payload["entries"]}
            self.queue_entry_positions = {uid: pos for uid, pos in self.queue_entry_positions.items() if uid in remaining}
            if "_entry" in payload:
                self.queue_entry_positions[payload["_entry"]["entry_id"]] = sequence
            if remaining != self.queue_entry_positions.keys():
                raise HistoryError("conversation.history_invalid")
            if "_receipt" in payload:
                self.receipt_positions.setdefault(payload["_receipt"]["request_id"], sequence)
            if "_activated" in payload:
                active = payload["_activated"]
                self.unsettled_turns[active["turn_id"]] = (active["turn_epoch"], "queued")
        request_id = payload.get("request_id")
        if kind == "turn.command" and type(request_id) is str and _ID.fullmatch(request_id):
            self.receipt_positions.setdefault(request_id, sequence)
        if kind == "context.state":
            self.workbench_context_position = sequence
        approval_id = payload.get("approval_id")
        if type(approval_id) is str and _ID.fullmatch(approval_id):
            if kind == "approval.requested":
                self.pending_approvals[approval_id] = sequence
            elif kind == "approval.resolved":
                self.pending_approvals.pop(approval_id, None)
        effect_id = payload.get("effect_id")
        if kind == "effect.state" and type(effect_id) is str:
            if payload.get("state") in ("dispatching", "unknown"):
                self.unsettled_effects.add(effect_id)
                for field_name, positions, malformed, valid in (
                    (MCP_HISTORY_FIELD, self.sequence_mcp_positions, self.sequence_mcp_malformed, _interactive_history_binding_valid),
                    (EDIT_HISTORY_FIELD, self.sequence_edit_positions, self.sequence_edit_malformed, valid_edit_history),
                ):
                    if field_name in payload:
                        if payload.get("state") != "dispatching" or effect_id in positions or not valid(payload[field_name]):
                            malformed.add(effect_id)
                        else:
                            positions[effect_id] = sequence
            elif payload.get("state") in ("observed", "resolved"):
                self.unsettled_effects.discard(effect_id)
                self.sequence_mcp_positions.pop(effect_id, None)
                self.sequence_mcp_malformed.discard(effect_id)
                self.sequence_edit_positions.pop(effect_id, None)
                self.sequence_edit_malformed.discard(effect_id)
        turn_id, epoch = payload.get("turn_id"), payload.get("turn_epoch")
        if (type(turn_id) is not str or not _ID.fullmatch(turn_id)
                or type(epoch) is not str or not _ID.fullmatch(epoch)):
            return
        if (kind == "turn.command" and payload.get("action") in ("start", "queue", "context.compact")
                and payload.get("disposition") in ("accepted", "queued")):
            self.unsettled_turns.setdefault(turn_id, (epoch, "queued"))
            if payload["action"] == "context.compact":
                self.workbench_compactions[turn_id] = sequence
            if payload.get("action") == "start" and isinstance(payload.get("continuation_of"), dict):
                owner = payload.get("_continuation_owner")
                if isinstance(owner, str):
                    self.pending_continuations.pop(owner, None)
        elif kind == "turn.state":
            state = payload.get("state")
            if state in ("completed", "failed", "interrupted", "unknown"):
                prior = self.unsettled_turns.pop(turn_id, None)
                self.workbench_compactions.pop(turn_id, None)
                self.last_terminal_turn = (sequence, offset) if prior is not None and prior[0] == epoch else None
                owner = payload.get("_continuation_owner")
                if (self.last_terminal_turn is not None and state == "failed" and payload.get("continuable") is True
                        and isinstance(owner, str)):
                    self.pending_continuations[owner] = (sequence, offset)
            elif state in ("queued", "running", "waiting_model", "waiting_tool", "waiting_approval", "cancelling"):
                self.unsettled_turns[turn_id] = (epoch, state)

    @staticmethod
    def _digest_payload(payload) -> str:
        return hashlib.sha256(json.dumps(payload, ensure_ascii=False, sort_keys=True, separators=(",", ":"),
                                         allow_nan=False).encode("utf-8")).hexdigest()

    def _add_message(self, message: _PartialMessage, uid: str | None) -> None:
        positions = tuple(message.positions)
        self.message_positions.append(positions)
        digest = message.digest.hexdigest()
        ref = RolloutRef(positions, self._digest_payload([message.role, message.turn, positions,
                         message.attachment_ids, message.phase, digest]), message.turn, message.role, uid,
                         message.attachment_ids, text_sha256=digest, text_size_bytes=message.size_bytes,
                         phase=message.phase)
        self.rollout_positions[ref.sequence] = ref
        if uid is not None:
            self.rollout_items[uid] = ref
        if self.checkpoint_visible is not None:
            self.checkpoint_visible[ref.sequence] = ref

    def note_message(self, sequence: int, payload: dict) -> None:
        uid, index, complete = payload.get("message_id"), payload.get("part_index"), payload.get("complete")
        raw_ids = payload.get("attachment_ids", [])
        attachment_ids = (tuple(raw_ids) if type(raw_ids) is list and len(raw_ids) <= 4 and all(
            type(value) is str and _ID.fullmatch(value) for value in raw_ids) else ())
        role, turn = payload["role"], _turn(payload)
        channel = payload.get("channel")
        phase = channel if role == "assistant" and channel in ASSISTANT_MESSAGE_PHASES else None
        if index is None and complete is None and (uid is None or (type(uid) is str and _ID.fullmatch(uid))):
            encoded = payload["text"].encode("utf-8")
            self._add_message(_PartialMessage(role, turn, attachment_ids, [sequence],
                                              hashlib.sha256(encoded), len(encoded), phase), uid)
            return
        if type(uid) is not str or not _ID.fullmatch(uid) or type(index) is not int or type(complete) is not bool:
            return
        if index == 0:
            # There is only one writer; cap stale/incomplete partial-message metadata.
            if len(self.partial_messages) >= 8:
                self.partial_messages.pop(next(iter(self.partial_messages)))
            self.partial_messages[uid] = _PartialMessage(role, turn, attachment_ids, phase=phase)
        partial = self.partial_messages.get(uid)
        if (partial is None or partial.role != role or partial.turn != turn or partial.phase != phase or not 0 <= index < 1024
                or index != len(partial.positions)):
            self.partial_messages.pop(uid, None)
            return
        partial.positions.append(sequence)
        encoded = payload["text"].encode("utf-8")
        partial.digest.update(encoded)
        partial.size_bytes += len(encoded)
        if complete:
            self.partial_messages.pop(uid)
            self._add_message(partial, uid)

    def checkpoint_for(self, authority: str | None) -> RolloutCheckpoint | None:
        if self.checkpoint is not None and self.checkpoint.payload["authority_revision"] == authority:
            return self.checkpoint
        return None

    def visible_rollout(self, authority: str | None):
        if self.checkpoint_visible is not None and self.checkpoint_for(authority) is not None:
            yield from self.checkpoint_visible.values()
            return
        yield from self._visible_rollout_raw(authority)

    def _visible_rollout_raw(self, authority: str | None):
        covered = self.checkpoint_covered if self.checkpoint_for(authority) is not None else ()
        for ref in self.rollout_positions.values():
            if ref.sequence in covered:
                continue
            if ref.kind == "exchange" and ref.authority_revision != authority:
                continue
            if ref.item_id is not None and ref.item_id in self.rollout_replacements:
                exchange = self.rollout_positions[self.rollout_replacements[ref.item_id]]
                if exchange.authority_revision == authority:
                    continue
            yield ref

    def validate_rollout(self, event: dict) -> None:
        kind, payload = event["kind"], event["payload"]
        if not valid_rollout_event(kind, payload):
            raise HistoryError("conversation.rollout_invalid")
        authority = payload["authority_revision"]
        if kind == "rollout.exchange":
            positions = payload["replaces_item_ids"]
            if not positions:
                return
            text = payload["messages"][0]["content"].encode("utf-8")
            consumed, prior = 0, 0
            for uid in positions:
                ref = self.rollout_items.get(uid)
                if (ref is None or ref.kind != "assistant" or ref.turn != _turn(payload) or uid in self.rollout_replacements
                        or ref.sequence <= prior or ref.sequence in self.checkpoint_covered):
                    raise HistoryError("conversation.rollout_conflict")
                end = consumed + ref.text_size_bytes
                if hashlib.sha256(text[consumed:end]).hexdigest() != ref.text_sha256:
                    raise HistoryError("conversation.rollout_conflict")
                consumed, prior = end, ref.sequence
            if consumed != len(text):
                raise HistoryError("conversation.rollout_conflict")
            return

        turn = _turn(payload)
        if (self.pending_approvals or self.unsettled_effects or any(
                (uid, epoch) != turn or state not in {"running", "waiting_model"}
                for uid, (epoch, state) in self.unsettled_turns.items())):
            raise HistoryError("conversation.rollout_unsettled")
        checkpoint = self.checkpoint_for(authority)
        previous = None if checkpoint is None else checkpoint.payload["checkpoint_id"]
        if previous != payload["previous_checkpoint_id"]:
            raise HistoryError("conversation.rollout_conflict")
        visible = tuple(self.visible_rollout(authority))
        latest_active_exchange = max((ref.sequence for ref in visible if ref.kind == "exchange" and ref.turn == turn), default=0)
        claimed = set(payload["covered_sequences"])
        covered = []
        for ref in visible:
            if ref.sequence > payload["covered_until_sequence"]:
                break
            if ref.attachment_ids:
                continue
            if ref.turn == turn:
                if (ref.kind != "exchange" or ref.replaces_item_ids or ref.sequence == latest_active_exchange
                        or ref.sequence not in claimed):
                    continue
            covered.append(ref)
        if ([ref.sequence for ref in covered] != payload["covered_sequences"]
                or source_digest(previous, covered) != payload["source_sha256"]):
            raise HistoryError("conversation.rollout_conflict")
        user_sequences = {ref.sequence for ref in covered if ref.kind == "user"}
        if checkpoint is not None:
            user_sequences.update(checkpoint.payload["retained_user_sequences"])
        if not set(payload["retained_user_sequences"]) <= user_sequences:
            raise HistoryError("conversation.rollout_conflict")


class ConversationHistory:
    """One writer for a host-private root; JSONL is the only content source.

    The framework owns identity, admission, and authorization. It supplies
    stable event IDs bound to the original append sequence, never changes
    that sequence to retry an unknown append, and never replays effects.
    """

    def __init__(self, root: Path):
        self._root = Path(os.path.abspath(root))
        self._guard = RLock()
        self._writer = _own_writer(self.root / ".writer.lock")
        self._closed = False
        self._offsets: OrderedDict[str, _HistoryIndex] = OrderedDict()

    @property
    def root(self) -> Path:
        return self._root

    def close(self) -> None:
        with self._guard:
            if not self._closed:
                self._closed = True
                self._offsets.clear()
                self._writer.close()

    def _directory(self, conversation_id: str) -> Path:
        if self._closed:
            raise HistoryError("conversation.store_closed")
        self._writer.verify_live_epoch_hold()
        return self.root / require_id(conversation_id)

    def create(self, conversation_id: str) -> None:
        with self._guard:
            path = self._directory(conversation_id)
            path.mkdir(exist_ok=False)
            events_path = path / "events.jsonl"
            try:
                _write_pinned_regular_file(events_path, b"", create_only=True)
                _fsync_directory(self.root)
            except BaseException:
                # Leave a possibly committed file for explicit owner recovery.
                try:
                    path.rmdir()
                except OSError:
                    pass
                raise
            self._cache(conversation_id, _HistoryIndex(array("Q"), 0, _signature(_regular(events_path))))

    def ensure_empty(self, conversation_id: str) -> None:
        """Reconcile a not-yet-published creation without overwriting any history."""
        with self._guard:
            path = self._directory(conversation_id)
            try:
                _regular(path, directory=True)
            except FileNotFoundError:
                self.create(conversation_id)
                return
            with _PinnedDirectoryAuthority((path,), create=False) as owner:
                events_path = path / "events.jsonl"
                with os.scandir(path) as entries:
                    if any(entry.name != events_path.name for entry in entries):
                        raise HistoryError("conversation.unrecognized_owned_file")
                owner.verify_live_epoch_hold()
                try:
                    existing = _regular(events_path)
                except FileNotFoundError:
                    _write_pinned_regular_file(events_path, b"", create_only=True)
                    existing = _regular(events_path)
                if existing.st_size:
                    raise HistoryError("conversation.history_not_empty")
                _fsync_directory(self.root)
                self._cache(conversation_id, _HistoryIndex(array("Q"), 0, _signature(existing)))

    @staticmethod
    def encode_seed(events: tuple[tuple[str, str, dict], ...]) -> bytes:
        encoded = bytearray()
        for sequence, (event_id, kind, payload) in enumerate(events, 1):
            require_id(event_id)
            if kind not in {"item.completed", "turn.state"}:
                raise HistoryError("conversation.seed_invalid")
            encoded.extend(_encode_event({"version": _event_version(kind, payload), "sequence": sequence, "event_id": event_id,
                                          "kind": kind, "payload": payload}))
            if len(encoded) > MAX_SEED_BYTES:
                raise HistoryError("conversation.seed_too_large")
        if not encoded:
            raise HistoryError("conversation.seed_invalid")
        return bytes(encoded)

    def ensure_seeded(self, conversation_id: str, encoded: bytes) -> None:
        """Complete an exact history seed before the owner publishes the new session."""
        if not 0 < len(encoded) <= MAX_SEED_BYTES:
            raise HistoryError("conversation.seed_invalid")
        with self._guard:
            path = self._directory(conversation_id)
            try:
                _regular(path, directory=True)
            except FileNotFoundError:
                self.create(conversation_id)
            events_path = path / "events.jsonl"
            with _PinnedDirectoryAuthority((path,), create=False) as owner:
                with os.scandir(path) as entries:
                    if any(entry.name != events_path.name for entry in entries):
                        raise HistoryError("conversation.unrecognized_owned_file")
                owner.verify_live_epoch_hold()
                try:
                    _regular(events_path)
                except FileNotFoundError:
                    _write_pinned_regular_file(events_path, b"", create_only=True)
                self._offsets.pop(conversation_id, None)
                with _open_events(events_path, writable=True) as stream:
                    existing = stream.read(len(encoded) + 1)
                    if not encoded.startswith(existing):
                        raise HistoryError("conversation.seed_conflict")
                    # A crash may have persisted only a byte prefix. No conflicting
                    # bytes are ever truncated or overwritten on recovery.
                    remaining = memoryview(encoded)[len(existing):]
                    if remaining and stream.write(remaining) != len(remaining):
                        raise OSError("incomplete conversation seed write")
                    stream.flush()
                    os.fsync(stream.fileno())
                _fsync_directory(self.root)

    def _cache(self, conversation_id: str, index: _HistoryIndex) -> None:
        self._offsets[conversation_id] = index
        self._offsets.move_to_end(conversation_id)
        while len(self._offsets) > 1 and (len(self._offsets) > _MAX_CACHED_INDEXES or sum(
                len(item.offsets) * item.offsets.itemsize
                + len(item.usage_positions) * item.usage_positions.itemsize
                + len(item.usage_offsets) * item.usage_offsets.itemsize
                + 128 * (len(item.legacy_model_waits) + len(item.recorded_usage_turns)
                         + len(item.usage_steps) + len(item.model_usage_gaps))
                + 128 * (len(item.event_positions) + len(item.receipt_positions) + 3 * len(item.rollout_positions)
                         + len(item.timing_positions))
                for item in self._offsets.values()) > _MAX_INDEX_BYTES):
            self._offsets.popitem(last=False)

    def _index(self, conversation_id: str, stream) -> _HistoryIndex:
        signature = _signature(os.fstat(stream.fileno()))
        index = self._offsets.get(conversation_id)
        if index is None or index.signature != signature:
            index = _HistoryIndex(array("Q"), 0, signature)
            stream.seek(0)
            while True:
                offset = stream.tell()
                line = stream.readline(MAX_EVENT_BYTES + 1)
                if not line:
                    break
                if len(line) <= MAX_EVENT_BYTES and not line.endswith(b"\n"):
                    index.tail_incomplete = True
                    break
                event = _decode_event(line, index.count + 1)
                index.note(event, offset=offset, timing=self._validate_timing(stream, index, event))
                if index.count % _INDEX_STRIDE == 0:
                    index.offsets.append(offset)
                index.count += 1
            if _signature(os.fstat(stream.fileno())) != signature:
                raise HistoryError("conversation.history_changed")
        self._cache(conversation_id, index)
        return index

    @staticmethod
    def _seek(stream, index: _HistoryIndex, after_sequence: int) -> None:
        stream.seek(index.offsets[after_sequence // _INDEX_STRIDE])
        for _ in range(after_sequence % _INDEX_STRIDE):
            line = stream.readline(MAX_EVENT_BYTES + 1)
            if not 0 < len(line) <= MAX_EVENT_BYTES or not line.endswith(b"\n"):
                raise HistoryError("conversation.history_changed")

    @classmethod
    def _at(cls, stream, index: _HistoryIndex, sequence: int) -> dict:
        cls._seek(stream, index, sequence - 1)
        return _decode_event(stream.readline(MAX_EVENT_BYTES + 1), sequence)

    @staticmethod
    def _timing_at(stream, index: _HistoryIndex, segment_id: str) -> dict | None:
        from ..agent_runtime.timeline import timing_facts

        if not (position := index.timing_positions.get(segment_id)):
            return None
        sequence, offset = position
        stream.seek(offset)
        event = _decode_event(stream.readline(MAX_EVENT_BYTES + 1), sequence)
        return next(segment for segment in timing_facts(event["kind"], event["payload"])
                    if segment["segment_id"] == segment_id)

    @classmethod
    def _validate_timing(cls, stream, index: _HistoryIndex, event: dict) -> tuple[dict, ...]:
        from ..agent_runtime.timeline import TIMING_EVENT, timing_facts, valid_timing_update

        if event["kind"] != TIMING_EVENT and "timing" not in event["payload"]:
            return ()
        offset = stream.tell()
        try:
            facts = timing_facts(event["kind"], event["payload"])
            if any(not valid_timing_update(cls._timing_at(stream, index, fact["segment_id"]), fact)
                   for fact in facts):
                raise ValueError("out-of-order timing fact")
        except (ValueError, StopIteration) as error:
            raise HistoryError("conversation.history_invalid") from error
        finally:
            stream.seek(offset)
        return facts

    def append(self, conversation_id: str, *, event_id: str, kind: str, payload: dict,
               expected_sequence: int) -> dict:
        require_id(event_id)
        if (not _kind_valid(kind) or type(payload) is not dict
                or type(expected_sequence) is not int or expected_sequence < 0):
            raise HistoryError("conversation.event_invalid")
        sequence = expected_sequence + 1
        event = {"version": _event_version(kind, payload), "sequence": sequence,
                 "event_id": event_id, "kind": kind, "payload": payload}
        encoded = _encode_event(event)
        with self._guard:
            path = self._directory(conversation_id) / "events.jsonl"
            started = False
            try:
                with _open_events(path, writable=True) as stream:
                    index = self._index(conversation_id, stream)
                    if index.count > expected_sequence:
                        self._seek(stream, index, expected_sequence)
                        previous = _decode_event(stream.readline(MAX_EVENT_BYTES + 1), sequence)
                        if previous["event_id"] != event_id:
                            raise HistoryError("conversation.sequence_conflict")
                        if _encode_event(previous) != _encode_event({**event, "version": previous["version"]}):
                            raise HistoryError("conversation.event_id_conflict")
                        # Settle a retry of the same event without another write.
                        started = True
                        os.fsync(stream.fileno())
                        return previous
                    if index.count != expected_sequence:
                        raise HistoryError("conversation.sequence_conflict")
                    if index.tail_incomplete:
                        raise HistoryError("conversation.history_incomplete")
                    if kind in ("rollout.exchange", "rollout.compacted"):
                        index.validate_rollout(event)
                    timing = self._validate_timing(stream, index, event)
                    stream.seek(0, os.SEEK_END)
                    if _signature(os.fstat(stream.fileno())) != index.signature:
                        raise HistoryError("conversation.history_changed")
                    offset = stream.tell()
                    started = True
                    if stream.write(encoded) != len(encoded):
                        raise OSError("incomplete conversation event write")
                    stream.flush()
                    os.fsync(stream.fileno())
                    if index.count % _INDEX_STRIDE == 0:
                        index.offsets.append(offset)
                    index.count += 1
                    index.note(event, offset=offset, rollout_checked=True, timing=timing)
                    index.signature = _signature(os.fstat(stream.fileno()))
                    self._cache(conversation_id, index)
            except (HistoryError, OSError, StoreUnavailableError, LedgerCorruptionError) as error:
                if started:
                    self._offsets.pop(conversation_id, None)
                    raise HistoryWriteUnknown(conversation_id, sequence, event_id) from error
                raise
            return _decode_event(encoded, sequence)

    def locate(self, conversation_id: str, *, event_id: str | None = None,
               request_id: str | None = None) -> tuple[int, bool, dict | None]:
        """Read the sequence and one durable receipt from the same pinned snapshot."""
        if event_id is not None and request_id is not None:
            raise HistoryError("conversation.invalid_lookup")
        with self._guard:
            path = self._directory(conversation_id) / "events.jsonl"
            with _open_events(path) as stream:
                index = self._index(conversation_id, stream)
                sequence = (index.event_positions.get(require_id(event_id)) if event_id is not None else
                            index.receipt_positions.get(require_id(request_id)) if request_id is not None else None)
                event = None
                if sequence is not None:
                    event = self._at(stream, index, sequence)
                return index.count, index.tail_incomplete, event

    def queue_snapshot(self, conversation_id: str, *, preview: bool) -> dict:
        from ..agent_runtime.queue import empty_queue, queue_view

        with self._guard:
            path = self._directory(conversation_id) / "events.jsonl"
            with _open_events(path) as stream:
                index = self._index(conversation_id, stream)
                if not index.queue_position:
                    return empty_queue()
                result = queue_view(self._at(stream, index, index.queue_position)["payload"])
                if not preview:
                    result["entries"] = [self._at(stream, index, index.queue_entry_positions[item["entry_id"]])
                                         ["payload"]["_entry"] for item in result["entries"]]
                return result

    def events_by_id(self, conversation_id: str, event_ids: tuple[str, ...]) -> tuple[dict, ...]:
        """Read selected private records using one pinned snapshot and index."""
        with self._guard:
            path = self._directory(conversation_id) / "events.jsonl"
            with _open_events(path) as stream:
                index = self._index(conversation_id, stream)
                if index.tail_incomplete:
                    raise HistoryError("conversation.history_incomplete")
                positions = sorted({position for uid in event_ids if (position := index.event_positions.get(require_id(uid)))})
                return tuple(self._at(stream, index, position) for position in positions)

    def context_messages(self, conversation_id: str, max_bytes: int) -> tuple[tuple[str, str], ...]:
        if type(max_bytes) is not int or not 1 <= max_bytes <= 192 * 1024:
            raise HistoryError("conversation.cursor_invalid")
        with self._guard:
            path = self._directory(conversation_id) / "events.jsonl"
            with _open_events(path) as stream:
                index = self._index(conversation_id, stream)
                messages = []
                used = 0
                for positions in reversed(index.message_positions):
                    parts = []
                    for sequence in positions:
                        payload = self._at(stream, index, sequence)["payload"]
                        used += len(payload["text"].encode("utf-8"))
                        if used > max_bytes:
                            return tuple(reversed(messages))
                        parts.append(payload["text"])
                    role = payload.get("role") or ("user" if payload["item_type"] == "user_message" else "assistant")
                    messages.append((role, "".join(parts)))
                return tuple(reversed(messages))

    def rollout_context(self, conversation_id: str, *, authority_revision: str | None = None) -> RolloutSnapshot:
        """Rebuild model context, never the commands/effects that produced it."""
        from ..agent_runtime.provider_items import PRIVATE_EXCHANGE, PRIVATE_ITEM_ID

        with self._guard:
            path = self._directory(conversation_id) / "events.jsonl"
            with _open_events(path) as stream:
                index = self._index(conversation_id, stream)
                if index.tail_incomplete:
                    raise HistoryError("conversation.history_incomplete")
                checkpoint = index.checkpoint_for(authority_revision)
                retained_refs = (() if checkpoint is None else tuple(index.rollout_positions[sequence]
                                 for sequence in checkpoint.payload["retained_user_sequences"]))
                refs = tuple(index.visible_rollout(authority_revision))
                if sum(ref.text_size_bytes + 256 for ref in (*retained_refs, *refs)) > _MAX_ROLLOUT_READ_BYTES:
                    raise HistoryError("conversation.rollout_too_large")
                owners = {position: ref for ref in (*retained_refs, *refs) for position in ref.positions}
                records = {}
                stream_sequence = 0
                for sequence in sorted(owners):
                    if stream_sequence == 0 or (sequence - 1) // _INDEX_STRIDE != (stream_sequence - 1) // _INDEX_STRIDE:
                        self._seek(stream, index, sequence - 1)
                        stream_sequence = sequence - 1
                    while stream_sequence < sequence:
                        line = stream.readline(MAX_EVENT_BYTES + 1)
                        if not 0 < len(line) <= MAX_EVENT_BYTES or not line.endswith(b"\n"):
                            raise HistoryError("conversation.history_changed")
                        stream_sequence += 1
                    payload = _decode_event(line, sequence)["payload"]
                    if owners[sequence].kind == "exchange":
                        message = exchange_projection(payload["messages"])
                        if (provider_id := payload.get("_provider_item_id")) and owners[sequence].text_sha256 is None:
                            message.update({PRIVATE_ITEM_ID: provider_id, PRIVATE_EXCHANGE: payload["messages"]})
                        records[sequence] = message
                    else:
                        records[sequence] = payload["text"]

                def entry(ref):
                    if ref.kind == "exchange":
                        message = records.pop(ref.sequence)
                    else:
                        text = "".join(records.pop(position) for position in ref.positions)
                        # Rebuild references as metadata only. Old attachment bytes are not
                        # authorized by conversation history and are never rematerialized.
                        if ref.attachment_ids:
                            text += ("\n" if text else "") + "Historical attachment references (not uploaded): " + ", ".join(ref.attachment_ids)
                        message = {"role": ref.kind, "content": text,
                                   **({"phase": ref.phase} if ref.phase is not None else {})}
                        if ref.kind == "assistant" and ref.item_id is not None:
                            message[PRIVATE_ITEM_ID] = ref.item_id
                    return RolloutEntry(ref, message)

                return RolloutSnapshot(tuple(entry(ref) for ref in refs), checkpoint,
                    bool(index.pending_approvals or index.unsettled_effects), tuple(entry(ref) for ref in retained_refs),
                    authority_revision, frozenset((uid, epoch) for uid, (epoch, _) in index.unsettled_turns.items()))

    def unresolved_turns(self, conversation_id: str) -> tuple[tuple[str, str, str], ...]:
        with self._guard:
            path = self._directory(conversation_id) / "events.jsonl"
            with _open_events(path) as stream:
                index = self._index(conversation_id, stream)
                if index.tail_incomplete:
                    raise HistoryError("conversation.history_incomplete")
                return tuple((turn_id, epoch, state) for turn_id, (epoch, state) in index.unsettled_turns.items())

    def unsettled_turn_epoch(self, conversation_id: str, turn_id: str) -> str | None:
        require_id(turn_id)
        with self._guard:
            path = self._directory(conversation_id) / "events.jsonl"
            with _open_events(path) as stream:
                index = self._index(conversation_id, stream)
                active = index.unsettled_turns.get(turn_id)
                return None if index.tail_incomplete or active is None else active[0]

    def queue_promotion_status(self, conversation_id: str, receipt: dict, text: str) -> str | None:
        """An accepted queue removal is not proof the current turn sampled it."""
        with self._guard:
            path = self._directory(conversation_id) / "events.jsonl"
            with _open_events(path) as stream:
                index = self._index(conversation_id, stream)
                if index.tail_incomplete:
                    return None
                target = receipt["turn_id"], receipt["turn_epoch"]
                item = index.rollout_items.get(receipt["request_id"])
                if (item is not None and item.turn == target and item.kind == "user"
                        and item.text_sha256 == hashlib.sha256(text.encode("utf-8")).hexdigest()):
                    return "included"
                active = index.unsettled_turns.get(target[0])
                return "pending" if active is not None and active[0] == target[1] else "not_included"

    def current_question(self, conversation_id: str, owner: str) -> dict | None:
        """Read just the latest completed question, not an older or in-flight turn."""
        with self._guard:
            with _open_events(self._directory(conversation_id) / "events.jsonl") as stream:
                index = self._index(conversation_id, stream)
                if (index.tail_incomplete or index.last_terminal_turn is None or index.unsettled_turns
                        or index.pending_approvals or index.unsettled_effects):
                    return None
                sequence, offset = index.last_terminal_turn
                stream.seek(offset)
                event = _decode_event(stream.readline(MAX_EVENT_BYTES + 1), sequence)
                payload = event["payload"]
                if (event["kind"] != "turn.state" or payload.get("state") != "completed"
                        or payload.get("_question_owner") != owner or "workbench_question" not in payload):
                    return None
                return payload

    def continuation_candidate(self, conversation_id: str, owner: str) -> dict | None:
        """Return the unconsumed settled failure for this exact conversation owner."""
        with self._guard:
            with _open_events(self._directory(conversation_id) / "events.jsonl") as stream:
                index = self._index(conversation_id, stream)
                pending = index.pending_continuations.get(owner)
                if (index.tail_incomplete or pending is None or index.unsettled_turns
                        or index.pending_approvals or index.unsettled_effects):
                    return None
                sequence, offset = pending
                stream.seek(offset)
                event = _decode_event(stream.readline(MAX_EVENT_BYTES + 1), sequence)
                payload = event["payload"]
                key = _turn(payload)
                if (event["kind"] != "turn.state" or key is None or payload.get("state") != "failed"
                        or payload.get("continuable") is not True or payload.get("_continuation_owner") != owner):
                    return None
                errors = payload.get("_continuation_reply_errors")
                prompt = payload.get("_continuation_prompt")
                return {"turn_id": key[0], "turn_epoch": key[1],
                        "reply_errors": errors if isinstance(errors, list) else [],
                        **({"prompt": prompt[:1024]} if isinstance(prompt, str) and prompt else {})}

    def latest_terminal_turn(self, conversation_id: str, turn_id: str, *, reply_bytes: int = 0) -> TerminalTurn | None:
        """Observe the latest admitted terminal; do not run recovery or read another turn's reply."""
        require_id(turn_id)
        if type(reply_bytes) is not int or not 0 <= reply_bytes <= 8192:
            raise HistoryError("conversation.cursor_invalid")
        with self._guard:
            path = self._directory(conversation_id) / "events.jsonl"
            with _open_events(path) as stream:
                index = self._index(conversation_id, stream)
                terminal = index.last_terminal_turn
                if index.tail_incomplete or terminal is None or turn_id in index.unsettled_turns:
                    return None
                sequence, offset = terminal
                stream.seek(offset)
                event = _decode_event(stream.readline(MAX_EVENT_BYTES + 1), sequence)
                payload = event["payload"]
                key, state = _turn(payload), payload.get("state")
                if (event["kind"] != "turn.state" or key is None or key[0] != turn_id
                        or state not in ("completed", "failed", "interrupted", "unknown")):
                    return None
                excerpt = None
                if reply_bytes and state != "unknown":
                    for positions in reversed(index.message_positions):
                        ref = index.rollout_positions[positions[-1]]
                        if ref.turn != key or ref.sequence >= sequence:
                            continue
                        if ref.kind == "assistant":
                            prefix = bytearray()
                            for position in positions:
                                part = self._at(stream, index, position)["payload"]
                                if _turn(part) != key:
                                    raise HistoryError("conversation.history_changed")
                                prefix.extend(part["text"].encode("utf-8")[:reply_bytes - len(prefix)])
                                if len(prefix) == reply_bytes:
                                    break
                            excerpt = prefix.decode("utf-8", "ignore")
                        break
                return TerminalTurn(key[1], state, excerpt)

    def confirms_completed_turn(self, conversation_id: str, turn_id: str, turn_epoch: str) -> bool:
        """Verify a graph's latest completed turn against the original log."""
        require_id(turn_id)
        require_id(turn_epoch)
        with self._guard:
            path = self._directory(conversation_id) / "events.jsonl"
            with _open_events(path) as stream:
                index = self._index(conversation_id, stream)
                terminal = index.last_terminal_turn
                if index.tail_incomplete or terminal is None or turn_id in index.unsettled_turns:
                    return False
                sequence, offset = terminal
                stream.seek(offset)
                event = _decode_event(stream.readline(MAX_EVENT_BYTES + 1), sequence)
                return (event["kind"] == "turn.state" and _turn(event["payload"]) == (turn_id, turn_epoch)
                        and event["payload"].get("state") == "completed")

    def pending_effects(self, conversation_id: str) -> bool:
        with self._guard:
            path = self._directory(conversation_id) / "events.jsonl"
            with _open_events(path) as stream:
                index = self._index(conversation_id, stream)
                return index.tail_incomplete or bool(index.unsettled_effects)

    def pending_effect_dispatch(self, conversation_id: str, *, event_id: str) -> dict | None:
        require_id(event_id)
        with self._guard:
            with _open_events(self._directory(conversation_id) / "events.jsonl") as stream:
                index = self._index(conversation_id, stream)
                position = index.event_positions.get(event_id)
                if index.tail_incomplete or position is None:
                    return None
                entry = self._at(stream, index, position)
                payload = entry["payload"]
                if (entry["kind"] == "effect.state" and payload.get("state") == "dispatching"
                        and type(payload.get("effect_id")) is str and payload["effect_id"] in index.unsettled_effects):
                    return entry
                return None

    def _sequence_mcp_responsibilities(self, conversation_id: str, *, limit: int = 4,
                                      event_id: str | None = None) -> tuple[dict, ...]:
        return self._sequence_responsibilities(conversation_id, limit=limit, event_id=event_id, edit=False)

    def _sequence_edit_responsibilities(self, conversation_id: str, *, event_id: str | None = None) -> tuple[dict, ...]:
        return self._sequence_responsibilities(conversation_id, limit=4, event_id=event_id, edit=True)

    def _sequence_responsibilities(self, conversation_id, *, limit, event_id, edit):
        if type(limit) is not int or not 1 <= limit <= 16:
            raise HistoryError("conversation.invalid_lookup")
        with self._guard:
            with _open_events(self._directory(conversation_id) / "events.jsonl") as stream:
                index = self._index(conversation_id, stream)
                if index.tail_incomplete:
                    return ()
                saved = index.sequence_edit_positions if edit else index.sequence_mcp_positions
                malformed = index.sequence_edit_malformed if edit else index.sequence_mcp_malformed
                if event_id is not None:
                    position = index.event_positions.get(require_id(event_id))
                    if position is None:
                        return ()
                    entry = self._at(stream, index, position)
                    effect = entry["payload"].get("effect_id")
                    return ((entry,) if type(effect) is str and saved.get(effect) == position
                            and effect in index.unsettled_effects and effect not in malformed else ())
                positions = (position for effect_id, position in saved.items()
                             if effect_id in index.unsettled_effects and effect_id not in malformed)
                return tuple(self._at(stream, index, position) for position in islice(positions, limit))

    def timing_segment(self, conversation_id: str, segment_id: str) -> dict | None:
        require_id(segment_id)
        with self._guard:
            path = self._directory(conversation_id) / "events.jsonl"
            with _open_events(path) as stream:
                return self._timing_at(stream, self._index(conversation_id, stream), segment_id)

    def open_timing(self, conversation_id: str) -> tuple[dict, ...]:
        with self._guard:
            path = self._directory(conversation_id) / "events.jsonl"
            with _open_events(path) as stream:
                index = self._index(conversation_id, stream)
                return tuple(self._timing_at(stream, index, uid) for uid in sorted(index.open_timing_ids))

    def pending_approval_events(self, conversation_id: str) -> tuple[dict, ...]:
        with self._guard:
            path = self._directory(conversation_id) / "events.jsonl"
            with _open_events(path) as stream:
                index = self._index(conversation_id, stream)
                results = []
                for sequence in index.pending_approvals.values():
                    self._seek(stream, index, sequence - 1)
                    results.append(_decode_event(stream.readline(MAX_EVENT_BYTES + 1), sequence)["payload"])
                return tuple(results)

    def usage_events(self, conversation_id: str, *, after_sequence: int = 0,
                     through_sequence: int | None = None, limit: int = 256) -> UsageEventPage:
        """Read only physical usage evidence, with a bounded exact journal prefix."""
        if (type(after_sequence) is not int or after_sequence < 0 or type(limit) is not int or not 1 <= limit <= 256
                or (through_sequence is not None and (type(through_sequence) is not int
                                                      or through_sequence < after_sequence))):
            raise HistoryError("conversation.cursor_invalid")
        with self._guard:
            path = self._directory(conversation_id) / "events.jsonl"
            _regular(path.parent, directory=True)
            with _open_events(path) as stream:
                index = self._index(conversation_id, stream)
                through = index.count if through_sequence is None else through_sequence
                if not after_sequence <= through <= index.count:
                    raise HistoryError("conversation.cursor_ahead")
                start = bisect_right(index.usage_positions, after_sequence)
                end = bisect_right(index.usage_positions, through)
                last = min(start + limit, end)
                events = []
                used = 0
                for position in range(start, last):
                    stream.seek(index.usage_offsets[position])
                    line = stream.readline(MAX_EVENT_BYTES + 1)
                    used += len(line)
                    if used > MAX_PAGE_BYTES:
                        break
                    events.append(_decode_event(line, index.usage_positions[position]))
                has_more = start + len(events) < end
                after = events[-1]["sequence"] if has_more else through
                return UsageEventPage(tuple(events), after, through, index.signature[:2], has_more,
                                      index.tail_incomplete, bool(index.legacy_model_waits or index.model_usage_gaps))

    def read(self, conversation_id: str, *, after_sequence: int = 0,
             limit: int = MAX_PAGE_EVENTS) -> EventPage:
        if (type(after_sequence) is not int or after_sequence < 0
                or type(limit) is not int or not 1 <= limit <= MAX_PAGE_EVENTS):
            raise HistoryError("conversation.cursor_invalid")
        with self._guard:
            path = self._directory(conversation_id) / "events.jsonl"
            with _open_events(path) as stream:
                index = self._index(conversation_id, stream)
                if after_sequence > index.count:
                    raise HistoryError("conversation.cursor_ahead")
                events = []
                used = 0
                if after_sequence < index.count:
                    self._seek(stream, index, after_sequence)
                    for step in range(min(limit, index.count - after_sequence)):
                        line = stream.readline(MAX_EVENT_BYTES + 1)
                        if used + len(line) > MAX_PAGE_BYTES:
                            break
                        events.append(_decode_event(line, after_sequence + step + 1))
                        used += len(line)
                if _signature(os.fstat(stream.fileno())) != index.signature:
                    raise HistoryError("conversation.history_changed")
            next_sequence = after_sequence + len(events)
            return EventPage(tuple(events), next_sequence, next_sequence < index.count, index.tail_incomplete)

    def preview_tail(self, conversation_id: str, *, limit: int) -> EventPage:
        """Locate recent display records without constructing a cold index."""
        if type(limit) is not int or not 1 <= limit <= MAX_PAGE_EVENTS:
            raise HistoryError("conversation.cursor_invalid")
        with self._guard:
            path = self._directory(conversation_id) / "events.jsonl"
            with _open_events(path) as stream:
                signature = _signature(os.fstat(stream.fileno()))
                page = _read_window_ending_at(stream, signature[2], limit, count=None)
                if _signature(os.fstat(stream.fileno())) != signature:
                    raise HistoryError("conversation.history_changed")
                return page

    def read_window(self, conversation_id: str, *, limit: int, through_sequence: int | None = None) -> EventPage:
        """Read an indexed suffix ending at an inclusive sequence, without replaying that prefix."""
        if (type(limit) is not int or not 1 <= limit <= MAX_PAGE_EVENTS
                or (through_sequence is not None and (type(through_sequence) is not int or through_sequence < 0))):
            raise HistoryError("conversation.cursor_invalid")
        with self._guard:
            path = self._directory(conversation_id) / "events.jsonl"
            with _open_events(path) as stream:
                index = self._index(conversation_id, stream)
                through = index.count if through_sequence is None else through_sequence
                if through > index.count:
                    raise HistoryError("conversation.cursor_ahead")
                if through < index.count:
                    self._seek(stream, index, through)
                    end = stream.tell()
                elif index.tail_incomplete:
                    page = _read_window_ending_at(stream, index.signature[2], limit, count=None)
                    if (not page.tail_incomplete or page.next_sequence != through
                            or _signature(os.fstat(stream.fileno())) != index.signature):
                        raise HistoryError("conversation.history_changed")
                    return page
                else:
                    end = index.signature[2]
                page = _read_window_ending_at(stream, end, limit, count=through)
                if _signature(os.fstat(stream.fileno())) != index.signature:
                    raise HistoryError("conversation.history_changed")
                return EventPage(page.events, through, through < index.count, index.tail_incomplete)

    def workbench_window_facts(self, conversation_id: str, request_ids: tuple[str, ...]) -> dict:
        """Select current facts by the owning index, independently of the visible page."""
        with self._guard:
            path = self._directory(conversation_id) / "events.jsonl"
            with _open_events(path) as stream:
                index = self._index(conversation_id, stream)
                if index.tail_incomplete:
                    raise HistoryError("conversation.history_incomplete")
                if len(index.unsettled_turns) > 101 or len(index.pending_approvals) > 32:
                    raise HistoryError("conversation.window_state_unavailable")
                terminal = None
                if index.last_terminal_turn is not None:
                    sequence, offset = index.last_terminal_turn
                    stream.seek(offset)
                    terminal = _decode_event(stream.readline(MAX_EVENT_BYTES + 1), sequence)
                return {
                    "active_turns": [{"turn_id": uid, "turn_epoch": epoch, "state": state}
                                     for uid, (epoch, state) in index.unsettled_turns.items()],
                    "approvals": tuple(self._at(stream, index, pos) for pos in index.pending_approvals.values()),
                    "terminal": terminal,
                    "context": self._at(stream, index, index.workbench_context_position)
                               if index.workbench_context_position else None,
                    "compacting": bool(index.workbench_compactions),
                    "receipts": [self._at(stream, index, pos) if (pos := index.receipt_positions.get(uid)) else None
                                 for uid in request_ids],
                }

    def delete_records(self, conversation_id: str) -> None:
        """Idempotent owned-file cleanup after durable closing and grant revocation."""
        with self._guard:
            directory = self._directory(conversation_id)
            try:
                _regular(directory, directory=True)
            except FileNotFoundError:
                self._offsets.pop(conversation_id, None)
                return
            with _PinnedDirectoryAuthority((directory,), create=False) as owner:
                with os.scandir(directory) as children:
                    if any(child.name != "events.jsonl" for child in children):
                        raise HistoryError("conversation.unrecognized_owned_file")
                path = directory / "events.jsonl"
                try:
                    _regular(path)
                except FileNotFoundError:
                    pass
                else:
                    if os.name == "nt":
                        path.unlink()
                    else:
                        descriptor = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
                        try:
                            held = owner.identity_for(directory)
                            current = os.fstat(descriptor)
                            if (current.st_dev, current.st_ino) != (held.volume_or_device, held.file_id):
                                raise HistoryError("conversation.storage_unavailable")
                            os.unlink(path.name, dir_fd=descriptor)
                        finally:
                            os.close(descriptor)
            directory.rmdir()
            _fsync_directory(self.root)
            self._offsets.pop(conversation_id, None)
