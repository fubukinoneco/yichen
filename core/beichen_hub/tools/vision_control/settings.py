"""Vision module - self-contained settings store.

The module keeps its own runtime state inside this folder only; it does not
touch any Yichen/Beichen state directories or other code.
"""

from __future__ import annotations

import json
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any

MODULE_DIR = Path(__file__).resolve().parent
DEFAULT_STATE_PATH = MODULE_DIR / ".runtime" / "settings.json"

VALID_MODE_NAMES = frozenset({"vision_only", "full_control"})
VALID_RESOLUTIONS = frozenset({"720p", "1080p", "2k", "4k"})
MAX_CACHE_FILES = 10
DEFAULT_CACHE_CLEANUP_COUNT = 5
LEGACY_DEFAULT_PASSIVE_PROMPT = (
    "【视觉上下文】当前对话已自动附带你当前屏幕的视觉快照。"
    "请以当前视觉内容为准，结合用户文字回答问题；若快照缺失请明确指出。"
)
LEGACY_DEFAULT_ACTIVE_PROMPTS = frozenset(
    {
        "【视觉主动巡检】这是模块按计划发起的一次自动巡检，不是用户发言。"
        "以下视觉快照是所选目标的当前画面；请自行判断是否需要处理，"
        "只有确有必要时才通知用户，无需通知时保持静默。若快照缺失请记录本次无法巡检。",
        "【视觉主动轮询】这是模块按计划发起的一次自动轮询，不是用户发言。"
        "以下视觉快照是所选目标的当前画面；请自行判断是否需要处理，"
        "只有确有必要时才通知用户，无需通知时保持静默。若快照缺失请记录本次无法轮询。",
    }
)


@dataclass(frozen=True)
class VisionControlSettings:
    enabled: bool = False
    mode_name: str = "vision_only"

    capture_display_id: str | None = None
    capture_window_title: str | None = None
    capture_object: str = "display"  # display | window

    conversation_resolution: str = "720p"
    sentinel_resolution: str = "720p"
    sentinel_enabled: bool = False
    sentinel_interval_seconds: int = 30
    cache_max_files: int = MAX_CACHE_FILES
    cache_cleanup_count: int = DEFAULT_CACHE_CLEANUP_COUNT

    passive_prompt: str = (
        "结合用户文字与所选目标的实际快照回答，不臆测未看到的画面。"
    )
    active_prompt: str = (
        "本次为主动轮询，不是用户发言。基于实际快照判断是否需要处理，"
        "仅在确有必要时通知用户；缺图时不臆测。"
    )

    @property
    def effective_mode(self) -> str:
        return self.mode_name if self.mode_name in VALID_MODE_NAMES else "vision_only"

    @property
    def is_vision_only(self) -> bool:
        return self.effective_mode == "vision_only"


@dataclass
class VisionControlSettingsStore:
    path: Path = DEFAULT_STATE_PATH

    def default_settings(self) -> VisionControlSettings:
        return VisionControlSettings()

    def load(self) -> VisionControlSettings:
        if not self.path.is_file():
            return self.default_settings()
        try:
            raw = json.loads(self.path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            return self.default_settings()
        if not isinstance(raw, dict):
            return self.default_settings()
        settings_payload = raw.get("settings")
        if not isinstance(settings_payload, dict):
            return self.default_settings()
        return self._from_mapping(settings_payload)

    def save(self, settings: VisionControlSettings) -> None:
        self.path.parent.mkdir(parents=True, exist_ok=True)
        payload = {"schema_version": 1, "settings": asdict(settings)}
        self.path.write_text(
            json.dumps(payload, ensure_ascii=False, indent=2, sort_keys=True),
            encoding="utf-8",
        )

    def update(self, mapping: dict[str, Any]) -> VisionControlSettings:
        current = asdict(self.load())
        current.update({k: v for k, v in mapping.items() if k in current})
        settings = self._from_mapping(current)
        self.save(settings)
        return settings

    def _from_mapping(self, raw: dict[str, Any]) -> VisionControlSettings:
        known = asdict(self.default_settings())
        for key in known:
            if key in raw:
                known[key] = raw[key]
        if known["mode_name"] not in VALID_MODE_NAMES:
            known["mode_name"] = "vision_only"
        if known["conversation_resolution"] not in VALID_RESOLUTIONS:
            known["conversation_resolution"] = "720p"
        if known["sentinel_resolution"] not in VALID_RESOLUTIONS:
            known["sentinel_resolution"] = "720p"
        try:
            known["sentinel_interval_seconds"] = max(5, int(known["sentinel_interval_seconds"]))
        except (TypeError, ValueError):
            known["sentinel_interval_seconds"] = 30
        try:
            known["cache_max_files"] = max(
                1, min(MAX_CACHE_FILES, int(known["cache_max_files"]))
            )
        except (TypeError, ValueError):
            known["cache_max_files"] = MAX_CACHE_FILES
        try:
            cleanup = int(known["cache_cleanup_count"])
        except (TypeError, ValueError):
            cleanup = -1
        if cleanup <= 0:
            cleanup = max(
                1,
                min(DEFAULT_CACHE_CLEANUP_COUNT, known["cache_max_files"]),
            )
        else:
            cleanup = min(cleanup, known["cache_max_files"])
        known["cache_cleanup_count"] = cleanup
        if known["capture_object"] not in {"display", "window"}:
            known["capture_object"] = "display"
        if (
            not isinstance(known["passive_prompt"], str)
            or known["passive_prompt"] == LEGACY_DEFAULT_PASSIVE_PROMPT
        ):
            known["passive_prompt"] = self.default_settings().passive_prompt
        if (
            not isinstance(known["active_prompt"], str)
            or known["active_prompt"] in LEGACY_DEFAULT_ACTIVE_PROMPTS
        ):
            known["active_prompt"] = self.default_settings().active_prompt
        return VisionControlSettings(**known)
