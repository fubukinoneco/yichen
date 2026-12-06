"""Local user preference only; reading or changing it never contacts Beichen."""

from __future__ import annotations

import json
from pathlib import Path
from threading import RLock

from core.yichen_llm_workbench.v2.store.store import (
    _PinnedDirectoryAuthority, _read_pinned_regular_file, _write_pinned_regular_file,
)

from .contracts import FrameworkError


GET_SEQUENCE_PREFERENCE = "conversation.framework.sequence.preferences.get"
SET_SEQUENCE_PREFERENCE = "conversation.framework.sequence.preferences.set"
SEQUENCE_PREFERENCE_OPERATIONS = frozenset({GET_SEQUENCE_PREFERENCE, SET_SEQUENCE_PREFERENCE})
_MAX_REVISION = 2**53 - 1


class SequencePreference:
    def __init__(self, root: Path) -> None:
        self._root = root
        self._file = root / "sequence-usage.v1.json"
        self._lock = RLock()

    def get(self) -> dict:
        with self._lock:
            return self._read()

    def _read(self) -> dict:
        try:
            value = json.loads(_read_pinned_regular_file(self._file, max_bytes=1024))
        except FileNotFoundError:
            return {"enabled": True, "revision": 0}
        except (OSError, RuntimeError, ValueError) as error:
            raise FrameworkError("sequence_preference_unavailable") from error
        if (type(value) is not dict or value.keys() != {"enabled", "revision"}
                or type(value["enabled"]) is not bool
                or type(value["revision"]) is not int or not 0 < value["revision"] <= _MAX_REVISION):
            raise FrameworkError("sequence_preference_unavailable")
        return value

    def dispatch(self, operation: str, payload: dict) -> dict:
        if operation == GET_SEQUENCE_PREFERENCE and payload == {}:
            return self.get()
        if (operation != SET_SEQUENCE_PREFERENCE or type(payload) is not dict
                or payload.keys() != {"enabled", "expected_revision"} or type(payload["enabled"]) is not bool
                or type(payload["expected_revision"]) is not int
                or not 0 <= payload["expected_revision"] < _MAX_REVISION):
            raise FrameworkError("sequence_preference_invalid")
        with self._lock, _PinnedDirectoryAuthority((self._root,), create=False):
            current = self._read()
            if current["revision"] != payload["expected_revision"]:
                raise FrameworkError("sequence_preference_conflict")
            if current["enabled"] == payload["enabled"]:
                return current
            changed = {"enabled": payload["enabled"], "revision": current["revision"] + 1}
            try:
                _write_pinned_regular_file(self._file, json.dumps(changed).encode("ascii"),
                                           create_only=current["revision"] == 0)
            except (OSError, RuntimeError, ValueError) as error:
                raise FrameworkError("sequence_preference_result_unknown") from error
            return changed
