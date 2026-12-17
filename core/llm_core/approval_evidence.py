"""Bounded data exchanged only by the private approval reviewer."""

from __future__ import annotations

from dataclasses import dataclass, field


MAX_REVIEW_INPUT_BYTES = 8192
MAX_REVIEW_USER_BYTES = 2048
MAX_REVIEW_USER_MESSAGES = 3
MAX_REVIEW_PUBLIC_CHARS = 512


def _plain_text(value: object, *, max_chars: int) -> bool:
    return (type(value) is str and 0 < len(value) <= max_chars and bool(value.strip())
            and not any(ord(char) < 32 and char not in "\t\r\n" for char in value))


def _user_message_bytes(value: object) -> int | None:
    if not _plain_text(value, max_chars=MAX_REVIEW_USER_BYTES):
        return None
    try:
        return len(value.encode("utf-8"))
    except UnicodeError:
        return None


def review_public_text(value: object) -> str | None:
    if not _plain_text(value, max_chars=MAX_REVIEW_PUBLIC_CHARS):
        return None
    try:
        value.encode("utf-8")
    except UnicodeError:
        return None
    return value.strip()


@dataclass(frozen=True, slots=True)
class ReviewUserIntent:
    messages: tuple[str, ...] = field(repr=False)
    complete: bool

    def payload(self) -> dict:
        return {"source": "direct_workbench_user", "messages": list(self.messages), "complete": self.complete}


def bounded_review_user_intent(messages: tuple[str, ...], *, complete: bool) -> ReviewUserIntent | None:
    # Never cut the end off a quoted instruction; it may contain a restriction.
    kept = []
    remaining = MAX_REVIEW_USER_BYTES
    for message in messages:
        size = _user_message_bytes(message)
        if size is None or size > remaining or len(kept) >= MAX_REVIEW_USER_MESSAGES:
            complete = False
            continue
        kept.append(message)
        remaining -= size
    return ReviewUserIntent(tuple(kept), complete) if kept or not complete else None


def valid_review_user_intent(payload: object) -> bool:
    if payload is None:
        return True
    if (type(payload) is not dict or payload.keys() != {"source", "messages", "complete"}
            or payload["source"] != "direct_workbench_user" or type(payload["messages"]) is not list
            or len(payload["messages"]) > MAX_REVIEW_USER_MESSAGES or type(payload["complete"]) is not bool):
        return False
    values = tuple(payload["messages"])
    checked = bounded_review_user_intent(values, complete=payload["complete"])
    return checked is not None and checked.payload() == payload
