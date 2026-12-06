"""Project a completed, exact conversation prefix into an independent text history."""

from dataclasses import dataclass, field

from core.openai_wire import ASSISTANT_MESSAGE_PHASES
from core.yichen_llm_workbench.v2.agent_runtime.contracts import valid_object_id
from core.yichen_llm_workbench.v2.conversations.history import ConversationHistory, MAX_SEED_BYTES

from .contracts import FrameworkError
from .storage import digest
from .wire import BranchSource

_MAX_PREFIX_EVENTS = 50_000
_MESSAGE_TYPES = {"user_message": "user", "assistant_message": "assistant"}
_TERMINAL_STATES = {"completed", "failed", "interrupted", "unknown"}


@dataclass(slots=True)
class _Text:
    role: str
    channel: str | None
    typed: bool
    parts: list[str] = field(default_factory=list)
    complete_at: int = 0


def branch_seed(history: ConversationHistory, source: BranchSource, destination_id: str) -> tuple[tuple[str, str, dict], ...]:
    """Only user/assistant text and confirmation of completed answers cross the boundary."""
    target = (source.turn_id, source.turn_epoch)
    rows: dict[tuple[str, str, str], _Text] = {}
    confirmations: dict[tuple[str, str], tuple[str, ...]] = {}
    cursor, used = 0, 0
    while cursor < _MAX_PREFIX_EVENTS:
        page = history.read(source.conversation_id, after_sequence=cursor)
        for event in page.events:
            sequence, kind, payload = event["sequence"], event["kind"], event["payload"]
            if sequence > _MAX_PREFIX_EVENTS:
                raise FrameworkError("branch_history_too_large")
            turn = (payload.get("turn_id"), payload.get("turn_epoch"))
            if not all(valid_object_id(uid) for uid in turn):
                continue
            if kind == "turn.state" and payload.get("state") in _TERMINAL_STATES:
                final = payload.get("final_item_id")
                confirmed = _confirmed_items(payload, turn, final, rows)
                if confirmed:
                    confirmations[turn] = confirmed
                else:
                    confirmations.pop(turn, None)
                if turn == target:
                    if not confirmed or final != source.final_item_id:
                        raise FrameworkError("branch_boundary_invalid")
                    return _project(rows, confirmations, (*target, final), destination_id)
                continue
            typed = kind in {"item.started", "item.completed"}
            if typed:
                role, uid = _MESSAGE_TYPES.get(payload.get("item_type")), payload.get("item_id")
            elif kind == "message":
                role, uid = payload.get("role"), payload.get("item_id", payload.get("message_id"))
            else:
                continue
            if role not in {"user", "assistant"} or not valid_object_id(uid):
                continue
            key = (*turn, uid)
            row = rows.get(key)
            if row is not None and row.typed and not typed:
                continue  # A typed item owns the rendered row, not its legacy mirror.
            channel = payload.get("channel")
            if row is None or (typed and not row.typed):
                row = rows[key] = _Text(role, channel, typed)
            if kind == "item.started":
                continue
            text = payload.get("text")
            if type(text) is not str:
                continue
            if (payload.get("part_index", 0) != len(row.parts) or row.complete_at or row.role != role
                    or (row.channel != channel and row.parts)):
                raise FrameworkError("branch_history_unavailable")
            row.channel = channel
            row.parts.append(text)
            used += len(text.encode("utf-8")) + 384
            if used > MAX_SEED_BYTES:
                raise FrameworkError("branch_history_too_large")
            if payload.get("complete", True) is True:
                row.complete_at = sequence
        if not page.has_more:
            raise FrameworkError("branch_boundary_invalid")
        cursor = page.next_sequence
    raise FrameworkError("branch_history_too_large")


def _confirmed_items(payload: dict, turn: tuple[str, str], final: str | None,
                     rows: dict[tuple[str, str, str], _Text]) -> tuple[str, ...]:
    if not valid_object_id(final) or payload["state"] != "completed" or payload.get("code") is not None:
        return ()
    items = payload.get("final_item_ids", [final])
    if type(items) is not list or not 1 <= len(items) <= 128 or items[-1] != final or not all(valid_object_id(uid) for uid in items):
        return ()
    prior_position = 0
    for uid in items:
        row = rows.get((*turn, uid))
        if (row is None or row.role != "assistant" or row.channel not in (None, "final_answer")
                or row.complete_at <= prior_position or not any(part.strip() for part in row.parts)):
            return ()
        prior_position = row.complete_at
    return tuple(items)


def _project(rows: dict[tuple[str, str, str], _Text], confirmations: dict[tuple[str, str], tuple[str, ...]],
             boundary: tuple[str, str, str], destination_id: str) -> tuple[tuple[str, str, dict], ...]:
    def identifier(*values):
        return digest(["workbench.branch.v1", destination_id, *values])[:32]

    cutoff = rows[boundary].complete_at
    projected: list[tuple[str, str, dict]] = []
    for key, row in rows.items():
        if not 0 < row.complete_at <= cutoff or not any(row.parts):
            continue
        turn, epoch, item = key
        scope = {"turn_id": identifier("turn", turn, epoch), "turn_epoch": identifier("epoch", turn, epoch)}
        uid = identifier("message", turn, epoch, item)
        for index, part in enumerate(row.parts):
            payload = {**scope, "item_id": uid, "item_type": row.role + "_message", "text": part,
                       "part_index": index, "complete": index == len(row.parts) - 1}
            if row.channel in ASSISTANT_MESSAGE_PHASES:
                payload["channel"] = row.channel
            projected.append((identifier("part", uid, index), "item.completed", payload))
        items = confirmations.get((turn, epoch), ())
        if items and items[-1] == item:
            remapped = [identifier("message", turn, epoch, part_id) for part_id in items]
            projected.append((identifier("confirmed", uid), "turn.state", {
                **scope, "state": "completed", "final_item_id": uid,
                **({"final_item_ids": remapped} if len(remapped) > 1 else {}),
            }))
        if key == boundary:
            break
    return tuple(projected)
