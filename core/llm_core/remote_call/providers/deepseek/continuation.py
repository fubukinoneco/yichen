"""Ephemeral tool continuations for one conversation Run."""
from __future__ import annotations

import json
from collections.abc import Sequence
from hashlib import sha256
from threading import Lock

from ....contracts import LLMRoute, ToolCall


class DeepSeekToolContinuation:
    __slots__ = ("_lock", "_rows", "_size")

    def __init__(self) -> None:
        self._lock = Lock()
        self._rows: dict[tuple[str, str, bytes], str | None] = {}
        self._size = 0

    @staticmethod
    def _key(route: LLMRoute, calls: Sequence[ToolCall]) -> tuple[str, str, bytes]:
        tool_batch = [(call.call_id, call.name, call.arguments) for call in calls]
        digest = sha256(json.dumps(tool_batch, sort_keys=True, ensure_ascii=True,
                                   separators=(",", ":")).encode("ascii")).digest()
        return route.channel_id, route.model_id, digest

    def remember(self, route: LLMRoute, calls: Sequence[ToolCall], reasoning: str) -> None:
        if not calls:
            return
        key = self._key(route, calls)
        with self._lock:
            if key in self._rows:
                if self._rows[key] != reasoning:
                    # Conflicting reuse of the same provider IDs is not proof of either value.
                    self._rows[key] = None
            elif len(self._rows) < 128 and self._size + len(reasoning) <= 2_000_000:
                self._rows[key] = reasoning
                self._size += len(reasoning)

    def lookup(self, route: LLMRoute, calls: Sequence[ToolCall]) -> str | None:
        if not calls:
            return None
        key = self._key(route, calls)
        with self._lock:
            return self._rows.get(key)
