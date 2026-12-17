"""Safe timing facts in the conversation journal, not a second runtime or ledger."""

from __future__ import annotations

from dataclasses import dataclass
from hashlib import sha256
from threading import Lock
from time import monotonic_ns, time_ns
from uuid import uuid4

from .contracts import valid_object_id


TIMING_EVENT = "timing.segment"
_CLOCK_EPOCH = uuid4().hex
_MONO_ORIGIN = monotonic_ns()
_UTC_ORIGIN = time_ns() // 1_000_000
_LIMIT = 2**53 - 1
_CLOCK_FIELDS = ("start_unix_ms", "start_offset_ms", "end_offset_ms", "duration_ms")
_KEYS = frozenset({"turn_id", "turn_epoch", "segment_id", "clock_epoch", "kind", "state", *_CLOCK_FIELDS})
_LANE_KEYS = frozenset({"lane_agent_uid", "parent_turn_id"})
_LINKS = {
    "queue": frozenset({"queue_entry_id"}), "approval": frozenset({"approval_id"}),
    "model": frozenset({"model_step_id"}), "compaction": frozenset({"model_step_id"}),
    "tool": frozenset({"tool_effect_id", "tool_attempt_id"}),
}
_EMBEDDED = {"queue.state": {"queue"}, "approval.requested": {"approval"},
             "approval.resolved": {"approval"}, "effect.state": {"model", "compaction", "tool"}}
_OUTCOMES = {
    "queue": {"activated", "removed", "promoted"},
    "approval": {"approved", "denied", "expired", "invalidated", "escalated"},
    "model": {"succeeded", "failed", "cancelled", "not_executed"},
    "compaction": {"succeeded", "failed", "cancelled", "not_executed"},
    "tool": {"succeeded", "failed", "cancelled", "not_executed"},
}


def _offset(sample_ns: int) -> int:
    return (sample_ns - _MONO_ORIGIN) // 1_000_000


def _uid(*parts: str) -> str:
    return sha256(":".join(parts).encode("ascii")).hexdigest()[:32]


def segment_event_id(segment: dict) -> str:
    state = segment["state"]
    phase = "unknown_observed" if state == "unknown" and segment["end_offset_ms"] is not None else state
    return _uid(TIMING_EVENT, segment["segment_id"], phase)


def _segment(kind: str, uid: str, turn_id: str, turn_epoch: str, **links) -> dict:
    return {"turn_id": turn_id, "turn_epoch": turn_epoch, "segment_id": uid, "clock_epoch": _CLOCK_EPOCH,
            "kind": kind, "state": "open", **dict.fromkeys(_CLOCK_FIELDS), **links}


def _started(segment: dict, offset: int) -> dict:
    return {**segment, "start_unix_ms": _UTC_ORIGIN + offset, "start_offset_ms": offset}


def _finish(segment: dict, *, outcome: str, state: str, end_offset: int | None = None) -> dict:
    start = segment["start_offset_ms"]
    return {**segment, "state": state, "outcome": outcome, "end_offset_ms": end_offset,
            "duration_ms": None if end_offset is None else end_offset - start}


def wait_segment(kind: str, identity: str, turn_id: str, turn_epoch: str, *, phase="wait", lane=None) -> dict:
    (link,) = _LINKS[kind]
    return _started(_segment(kind, _uid(kind, identity, phase), turn_id, turn_epoch,
                             **{link: identity}, **(lane or {})), _offset(monotonic_ns()))


def finish_wait(segment: dict, outcome: str) -> dict:
    if segment["clock_epoch"] != _CLOCK_EPOCH or segment["state"] != "open":
        raise ValueError("cannot finish wait outside its original live clock")
    return _finish(segment, outcome=outcome, state="interrupted" if outcome == "invalidated" else "completed",
                   end_offset=_offset(monotonic_ns()))


def recover_timing(segment: dict) -> dict:
    return _finish(segment, outcome="unknown", state="unknown")


def queue_timing_id(entry_id: str) -> str:
    return _uid("queue", entry_id, "wait")


def queue_wait_facts(previous: dict, following: dict, lookup) -> list[dict]:
    receipt = following.get("_receipt", {})
    if receipt.get("action") == "queue" and (entry := following.get("_entry")) is not None:
        return [wait_segment("queue", entry["entry_id"], entry["turn_id"], entry["turn_epoch"])]
    if "_activated" in following or "_promotion" in following or receipt.get("action") == "queue.remove":
        remaining = {entry["entry_id"] for entry in following["entries"]}
        removed = [entry for entry in previous["entries"] if entry["entry_id"] not in remaining]
        if (len(removed) == 1 and (segment := lookup(queue_timing_id(removed[0]["entry_id"]))) is not None
                and segment["state"] == "open" and segment["clock_epoch"] == _CLOCK_EPOCH):
            outcome = "activated" if "_activated" in following else "promoted" if "_promotion" in following else "removed"
            return [finish_wait(segment, outcome)]
    return []


def binding_lane(binding) -> dict:
    if binding.child is None:
        return {}
    return {"lane_agent_uid": binding.agent_uid, "parent_turn_id": binding.child.ancestors[-1].turn_id}


def valid_effect_timing(event_id: str, payload: dict, lane: dict) -> bool:
    try:
        facts = timing_facts("effect.state", payload)
    except ValueError:
        return False
    if not facts:
        return True
    (fact,) = facts
    physical_id = fact.get("tool_attempt_id") if fact["kind"] == "tool" else fact.get("model_step_id")
    return (event_id == segment_event_id(fact) and payload.get("effect_id") == "attempt-" + physical_id
            and "approval_id" not in fact and (fact["state"] == "open") == (payload.get("state") == "dispatching")
            and all(fact[key] == payload.get(key) for key in ("turn_id", "turn_epoch"))
            and {key: fact[key] for key in _LANE_KEYS if key in fact} == lane)


@dataclass(slots=True)
class PhysicalTiming:
    marker: dict
    span: tuple[int, int] | None = None

    @classmethod
    def model(cls, kind, step_id, turn_id, epoch, *, approval_id=None, lane=None):
        return cls(_segment(kind, _uid("model", step_id), turn_id, epoch, model_step_id=step_id,
                            **({"approval_id": approval_id} if approval_id else {}), **(lane or {})))

    @classmethod
    def tool(cls, effect_id, attempt_id, turn_id, epoch, *, lane=None):
        return cls(_segment("tool", _uid("tool", attempt_id), turn_id, epoch,
                            tool_effect_id=effect_id, tool_attempt_id=attempt_id, **(lane or {})))

    def observe(self, started_ns: int, ended_ns: int) -> None:
        if self.span is None and _MONO_ORIGIN <= started_ns <= ended_ns:
            self.span = (_offset(started_ns), _offset(ended_ns))

    def settle(self, outcome: str) -> dict:
        state = ("unknown" if outcome == "unknown" else "interrupted"
                 if outcome in ("cancelled", "not_executed") else "completed")
        if self.span is None:
            return (_finish(self.marker, outcome=outcome, state=state) if outcome == "not_executed"
                    else recover_timing(self.marker))
        start, end = self.span
        return _finish(_started(self.marker, start), outcome=outcome, state=state, end_offset=end)

    def observation(self, payload: dict) -> dict:
        if (span := payload.get("physical_span_ns")) is not None:
            self.observe(*span)
        return self.settle(payload.get("physical_outcome", "unknown"))


def valid_timing_segment(value: object) -> bool:
    if type(value) is not dict or not _KEYS <= value.keys():
        return False
    kind, state = value["kind"], value["state"]
    if (type(kind) is not str or kind not in _LINKS or type(state) is not str
            or state not in {"open", "completed", "interrupted", "unknown"}):
        return False
    extra = value.keys() - _KEYS
    allowed = _LINKS[kind] | _LANE_KEYS | {"outcome"} | ({"approval_id"} if kind == "model" else set())
    if not _LINKS[kind] <= extra <= allowed or bool(extra & _LANE_KEYS) != (_LANE_KEYS <= extra):
        return False
    if not all(valid_object_id(value[key]) for key in (extra - {"outcome"}) | {
            "turn_id", "turn_epoch", "segment_id", "clock_epoch"}):
        return False
    utc, start, end, duration = (value[key] for key in _CLOCK_FIELDS)
    if any(item is not None and (type(item) is not int or not 0 <= item <= _LIMIT)
           for item in (utc, start, end, duration)):
        return False
    if ((utc is None) != (start is None) or (end is None) != (duration is None)
            or (end is not None and (start is None or end - start != duration))):
        return False
    wait = kind in {"queue", "approval"}
    if state == "open":
        return "outcome" not in value and end is None and wait == (start is not None)
    outcome = value.get("outcome")
    if state == "unknown":
        return outcome == "unknown" and (not wait or (start is not None and end is None))
    if type(outcome) is not str or outcome not in _OUTCOMES[kind]:
        return False
    if outcome == "not_executed":
        return state == "interrupted" and start is None and end is None
    return end is not None and state == ("interrupted" if outcome in {"cancelled", "invalidated"} else "completed")


def timing_facts(kind: str, payload: dict) -> tuple[dict, ...]:
    """Validate the timing payload without inspecting other conversation content."""
    if kind == TIMING_EVENT:
        if "timing" in payload or not valid_timing_segment(payload):
            raise ValueError("invalid timeline segment")
        return (payload,)
    if "timing" not in payload:
        return ()
    values = payload["timing"]
    if (kind not in _EMBEDDED or type(values) is not list or not 1 <= len(values) <= (2 if kind == "approval.requested" else 1)
            or not all(valid_timing_segment(item) and item["kind"] in _EMBEDDED[kind] for item in values)
            or len({item["segment_id"] for item in values}) != len(values)):
        raise ValueError("invalid embedded timeline segments")
    return tuple(values)


def valid_timing_update(previous: dict | None, value: dict) -> bool:
    if previous is None:
        return value["state"] == "open"
    if value["state"] == "open" or previous["state"] not in ("open", "unknown"):
        return False
    stable = value.keys() - {"state", "outcome", *_CLOCK_FIELDS}
    if stable != previous.keys() - {"state", "outcome", *_CLOCK_FIELDS} or any(value[key] != previous[key] for key in stable):
        return False
    if (previous["state"] == value["state"] == "unknown"
            and (previous["end_offset_ms"] is not None or value["end_offset_ms"] is None)):
        return False
    return all(previous[key] is None or previous[key] == value[key] for key in _CLOCK_FIELDS)


class ReviewObservation:
    """Project only timing and counters from the existing reviewer execution."""

    def __init__(self, step_id, append):
        self.step_id = step_id
        self._append = append
        self._guard = Lock()
        self._admitted = False
        self._observation = None
        self._published = None

    def wire(self, kind, payload):
        with self._guard:
            if kind == "model_request":
                self._append("start", self.step_id, None)
                self._admitted = True
            elif kind == "model_response":
                self._observation = {key: payload.get(key) for key in (
                    "physical_span_ns", "physical_outcome", "timings", "reported_usage")}

    def finish(self, output, *, uncertain=False):
        with self._guard:
            if not self._admitted:
                return
            observation = self._observation
            if observation is None and uncertain:
                # No physical endpoint observed yet. Leave the durable marker
                # open for the existing responsibility callback or cold recovery.
                return
            if observation is None:
                observation = {"physical_outcome": "not_executed"}
            if self._published is None:
                self._append("finish", self.step_id, observation)
                self._published = observation["physical_outcome"]
            if self._published == "not_executed":
                return
            from .ledger import usage_fact
            usage = None if output is None else output.get("usage")
            self._append("usage", self.step_id, usage_fact(self.step_id, kind="approval_review",
                usage=observation.get("reported_usage") if usage is None else usage,
                unknown=uncertain or self._published == "unknown",
                timings=observation.get("timings")))
