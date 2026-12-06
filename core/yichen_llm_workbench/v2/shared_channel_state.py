"""Private authenticated host channel fence and in-process cache contract.

The native host sends host.beichen.channels.state on the authenticated stdio
session, never a renderer route. Its payload is a complete state: increasing
state_revision, status (ready/recovering/unavailable), catalog_revision,
channel_grants (ID to 64 lowercase hex), search_revision and search_grant.
Non-ready states have null revisions, an empty map and null search_grant.
The result acknowledges only state_revision, not physical provider retirement.
Before recovery or a mutation, pause and await a bounded ACK; on transport loss
fence the Workbench process and continue Beichen recovery without it.

The owner emits opaque grants from channel_safety_projection and search
safety_projection after a durable operation. Endpoints, model selectors and
capabilities, transport policy, limits, credential rotation, disabling and
removal invalidate old grants. Display/parameter-only edits just mark the
cache stale. Transport headers and option values are excluded from the grant;
their changes advance an owner-maintained generation. Do not log the frame
payload or expose it to the renderer.
"""

from __future__ import annotations

import re
import threading
import time
from contextlib import contextmanager
from dataclasses import dataclass
from types import MappingProxyType
from typing import Mapping

from core.llm_core.channel_permit import ChannelPermitUnavailable, physical_channel_permit
from core.llm_core.contracts import IDENTIFIER_PATTERN


HOST_CHANNEL_STATE_OPERATION = "host.beichen.channels.state"
CHANNEL_CACHE_STATUS = "llm.management.channel_cache.status"
CHANNEL_CACHE_REFRESH = "llm.management.channel_cache.refresh"
_DIGEST = re.compile(r"^[0-9a-f]{64}$")
_STATUS = frozenset({"ready", "recovering", "unavailable"})


class SharedChannelStateError(RuntimeError):
    def __init__(self, code: str):
        self.code = "llm.workbench.channels." + code
        super().__init__(self.code)


def _integer(value, minimum):
    return type(value) is int and minimum <= value <= 2**63 - 1


def _digest(value):
    return isinstance(value, str) and _DIGEST.fullmatch(value) is not None


def _cancelled(value):
    return value is not None and (value() if callable(value) else value.is_set())


@dataclass(frozen=True, slots=True)
class ChannelAuthorityState:
    state_revision: int
    status: str
    catalog_revision: int | None
    channel_grants: Mapping[str, str]
    search_revision: int | None
    search_grant: str | None

    @classmethod
    def parse(cls, payload: dict):
        if not isinstance(payload, dict) or set(payload) != {
            "state_revision", "status", "catalog_revision", "channel_grants", "search_revision", "search_grant",
        }:
            raise SharedChannelStateError("state_invalid")
        status, grants = payload["status"], payload["channel_grants"]
        if (not _integer(payload["state_revision"], 1) or not isinstance(status, str) or status not in _STATUS
                or not isinstance(grants, dict) or len(grants) > 256
                or any(not isinstance(key, str) or not 1 <= len(key) <= 128
                       or re.fullmatch(IDENTIFIER_PATTERN, key) is None or not _digest(value)
                       for key, value in grants.items())):
            raise SharedChannelStateError("state_invalid")
        model, search, search_grant = payload["catalog_revision"], payload["search_revision"], payload["search_grant"]
        if status == "ready":
            if not _integer(model, 1) or not _integer(search, 0) or (
                search_grant is not None and not _digest(search_grant)
            ):
                raise SharedChannelStateError("state_invalid")
        elif model is not None or search is not None or search_grant is not None or grants:
            raise SharedChannelStateError("state_invalid")
        return cls(payload["state_revision"], status, model, MappingProxyType(dict(grants)), search, search_grant)


class ChannelAuthorityFence:
    def __init__(self):
        self._condition = threading.Condition()
        self._state = ChannelAuthorityState(0, "unavailable", None, MappingProxyType({}), None, None)

    def current(self) -> ChannelAuthorityState:
        with self._condition:
            return self._state

    def publish(self, payload: dict) -> ChannelAuthorityState:
        state = ChannelAuthorityState.parse(payload)
        with self._condition:
            if state.state_revision <= self._state.state_revision:
                raise SharedChannelStateError("state_stale")
            self._state = state
            self._condition.notify_all()
        return state

    def stop(self) -> None:
        with self._condition:
            self._state = ChannelAuthorityState(
                self._state.state_revision + 1, "unavailable", None, MappingProxyType({}), None, None,
            )
            self._condition.notify_all()

    def wait_ready(self, *, timeout_seconds: float, cancelled=None) -> ChannelAuthorityState:
        until = time.monotonic() + timeout_seconds
        with self._condition:
            while True:
                if _cancelled(cancelled):
                    raise SharedChannelStateError("cancelled")
                state = self._state
                if state.status == "ready":
                    return state
                remaining = until - time.monotonic()
                if state.status == "unavailable" or remaining <= 0:
                    raise SharedChannelStateError(state.status)
                self._condition.wait(min(remaining, 0.05) if cancelled is not None else remaining)

    def require_same_ready(self, state: ChannelAuthorityState) -> None:
        with self._condition:
            if self._state is not state:
                raise SharedChannelStateError(
                    self._state.status if self._state.status != "ready" else "refresh_changed",
                )

    @contextmanager
    def adopt_ready(self, state: ChannelAuthorityState):
        """Only the short, already-prepared publication is inside this fence."""
        with self._condition:
            self.require_same_ready(state)
            yield

    @contextmanager
    def effect_permit(self, root, channel_id, capacity, grant, *, timeout_seconds, cancelled=None, search=False):
        until = time.monotonic() + timeout_seconds
        while True:
            state = self.wait_ready(timeout_seconds=max(0.0, until - time.monotonic()), cancelled=cancelled)
            remaining = until - time.monotonic()
            self._require_grant(state, channel_id, grant, search)
            if remaining <= 0:
                raise ChannelPermitUnavailable("channel permit timed out")
            try:
                with physical_channel_permit(
                    root, channel_id, capacity, timeout_seconds=remaining,
                    cancelled=lambda: _cancelled(cancelled) or self.current().status != "ready",
                ):
                    if not self._begin_effect(channel_id, grant, search, cancelled):
                        continue  # Release before waiting for recovery.
                    yield
                    return
            except ChannelPermitUnavailable:
                if not _cancelled(cancelled) and self.current().status == "recovering":
                    continue
                raise

    def _begin_effect(self, channel_id, grant, search, cancelled):
        # Physical admission linearizes here, immediately before the caller
        # invokes its already prepared provider adapter. A state publication
        # after this point cannot recall that one attempt; no state lock is
        # held over I/O or a remote response.
        with self._condition:
            if _cancelled(cancelled):
                raise SharedChannelStateError("cancelled")
            state = self._state
            if state.status != "ready":
                return False
            self._require_grant(state, channel_id, grant, search)
            return True

    @staticmethod
    def _require_grant(state, channel_id, grant, search):
        allowed = state.search_grant if search else state.channel_grants.get(channel_id)
        if grant is None or allowed != grant:
            raise SharedChannelStateError("revoked")
