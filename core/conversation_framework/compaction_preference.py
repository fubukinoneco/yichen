"""Owner-local settings for interactive checkpoints and model requests."""

from __future__ import annotations

import json
from pathlib import Path
from threading import RLock

from core.yichen_llm_workbench.v2.agent_runtime.context import (
    DEFAULT_COMPACTION_RETAIN_PERCENT, DEFAULT_INTERACTIVE_OUTPUT_TOKENS,
    valid_compaction_retain_percent, valid_interactive_output_tokens,
)
from core.yichen_llm_workbench.v2.store.store import (
    _PinnedDirectoryAuthority, _read_pinned_regular_file, _write_pinned_regular_file,
)

from .contracts import FrameworkError


GET_COMPACTION_PREFERENCE = "conversation.framework.compaction.preferences.get"
SET_COMPACTION_PREFERENCE = "conversation.framework.compaction.preferences.set"
COMPACTION_PREFERENCE_OPERATIONS = frozenset({GET_COMPACTION_PREFERENCE, SET_COMPACTION_PREFERENCE})
_MAX_REVISION = 2**53 - 1
_DEFAULTS = {"retain_percent": DEFAULT_COMPACTION_RETAIN_PERCENT,
             "max_output_tokens": DEFAULT_INTERACTIVE_OUTPUT_TOKENS, "revision": 0}


class CompactionPreference:
    def __init__(self, root: Path) -> None:
        self._root = root
        self._file = root / "interactive-compaction.v1.json"
        self._lock = RLock()

    def _read(self) -> dict:
        try:
            value = json.loads(_read_pinned_regular_file(self._file, max_bytes=1024))
        except FileNotFoundError:
            return dict(_DEFAULTS)
        except (OSError, RuntimeError, ValueError) as error:
            raise FrameworkError("compaction_preference_unavailable") from error
        if (type(value) is not dict or (value.keys() - {"max_output_tokens"}) != {"retain_percent", "revision"}
                or not valid_compaction_retain_percent(value["retain_percent"])
                or not valid_interactive_output_tokens(value.get("max_output_tokens", DEFAULT_INTERACTIVE_OUTPUT_TOKENS))
                or type(value["revision"]) is not int or not 0 < value["revision"] <= _MAX_REVISION):
            raise FrameworkError("compaction_preference_unavailable")
        return {**_DEFAULTS, **value}

    def retain_percent(self) -> int:
        return self.runtime_limits()[0]

    def runtime_limits(self) -> tuple[int, int]:
        with self._lock:
            try:
                settings = self._read()
            except FrameworkError:
                settings = _DEFAULTS
            return settings["retain_percent"], settings["max_output_tokens"]

    def dispatch(self, operation: str, payload: dict) -> dict:
        if operation == GET_COMPACTION_PREFERENCE and payload == {}:
            with self._lock:
                return self._read()
        if (operation != SET_COMPACTION_PREFERENCE or type(payload) is not dict
                or (payload.keys() - {"max_output_tokens"}) != {"retain_percent", "expected_revision"}
                or not valid_compaction_retain_percent(payload["retain_percent"])
                or ("max_output_tokens" in payload and not valid_interactive_output_tokens(payload["max_output_tokens"]))
                or type(payload["expected_revision"]) is not int
                or not 0 <= payload["expected_revision"] <= _MAX_REVISION):
            raise FrameworkError("compaction_preference_invalid")
        with self._lock, _PinnedDirectoryAuthority((self._root,), create=False):
            current = self._read()
            if current["revision"] != payload["expected_revision"]:
                raise FrameworkError("compaction_preference_conflict")
            output = payload.get("max_output_tokens", current["max_output_tokens"])
            if current["retain_percent"] == payload["retain_percent"] and current["max_output_tokens"] == output:
                return current
            if current["revision"] == _MAX_REVISION:
                raise FrameworkError("compaction_preference_unavailable")
            changed = {"retain_percent": payload["retain_percent"], "max_output_tokens": output,
                       "revision": current["revision"] + 1}
            on_disk = changed if output != DEFAULT_INTERACTIVE_OUTPUT_TOKENS else {
                "retain_percent": changed["retain_percent"], "revision": changed["revision"],
            }
            try:
                _write_pinned_regular_file(self._file, json.dumps(on_disk).encode("ascii"),
                                           create_only=current["revision"] == 0)
            except (OSError, RuntimeError, ValueError) as error:
                raise FrameworkError("compaction_preference_result_unknown") from error
            return changed
