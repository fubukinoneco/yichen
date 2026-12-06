from __future__ import annotations

import json
import re
from collections.abc import Mapping
from dataclasses import dataclass


AI_AVATAR_CONTROL_PROMPT_REFERENCE = "yichen.dynamic.ai_avatar.current_model_control"
AI_AVATAR_CONTROL_PROMPT_TOKEN = "{{" + AI_AVATAR_CONTROL_PROMPT_REFERENCE + "}}"

_MODES = frozenset({"off", "live2d", "vrm3d", "desktop_pet"})
_PROFILE_MODES = {
    "off": "off",
    "live2d.hiyori": "live2d",
    "live2d.none": "live2d",
    "vrm3d.standard": "vrm3d",
    "vrm3d.none": "vrm3d",
    "desktop_pet.codex_v2": "desktop_pet",
    "desktop_pet.none": "desktop_pet",
}
AI_AVATAR_ACTIONS_BY_PROFILE = {
    "off": (),
    # A retired profile can still be present in an old context. It cannot
    # advertise or consume actions previously associated with bundled assets.
    "live2d.hiyori": (),
    "live2d.none": (),
    "vrm3d.standard": (
        "vrm3d.idle",
        "vrm3d.wave",
        "vrm3d.nod",
        "vrm3d.think",
        "vrm3d.reply",
    ),
    "vrm3d.none": (),
    "desktop_pet.codex_v2": tuple(
        f"desktop_pet.{cue}"
        for cue in (
            "processing",
            "thinking",
            "tool",
            "reply",
            "idle",
            "wave",
            "jump",
            "fail",
            "wait",
            "work",
            "review",
            "roam-left",
            "roam-right",
            "climb-window",
            "grab",
            "drag-left",
            "drag-right",
            "throw",
            "recover",
            "speaking",
        )
    ),
    "desktop_pet.none": (),
}

_FENCE_OPEN = re.compile(r"^[ \t]{0,3}(`{3,}|~{3,})")
_MAX_PENDING_LINE_CHARACTERS = 512


class _JsonObjectPairs(list[tuple[str, object]]):
    """Keep top-level JSON key count so duplicate keys cannot look exact."""


@dataclass(frozen=True)
class AiAvatarOutputSegment:
    kind: str
    value: str


def normalize_ai_avatar_mode(value: object) -> str:
    return value if isinstance(value, str) and value in _MODES else "off"


def normalize_ai_avatar_control_profile(value: object) -> str | None:
    if isinstance(value, str) and value in _PROFILE_MODES:
        return value
    return None


def resolve_ai_avatar_control_profile(
    mode: object,
    control_profile: object,
) -> str | None:
    normalized_mode = normalize_ai_avatar_mode(mode)
    normalized_profile = normalize_ai_avatar_control_profile(control_profile)
    if (
        normalized_profile is None
        or _PROFILE_MODES[normalized_profile] != normalized_mode
    ):
        return None
    return normalized_profile


def ai_avatar_mode_from_metadata(metadata: Mapping[str, object]) -> str:
    page_context = metadata.get("page_context")
    if not isinstance(page_context, Mapping):
        return "off"
    return normalize_ai_avatar_mode(page_context.get("ai_avatar_mode"))


def ai_avatar_control_profile_from_metadata(
    metadata: Mapping[str, object],
) -> str | None:
    page_context = metadata.get("page_context")
    if not isinstance(page_context, Mapping):
        return None
    return resolve_ai_avatar_control_profile(
        page_context.get("ai_avatar_mode"),
        page_context.get("ai_avatar_control_profile"),
    )


def allowed_ai_avatar_actions(
    mode: object,
    control_profile: object,
) -> tuple[str, ...]:
    resolved_profile = resolve_ai_avatar_control_profile(mode, control_profile)
    if resolved_profile is None:
        return ()
    return AI_AVATAR_ACTIONS_BY_PROFILE[resolved_profile]


def render_ai_avatar_control(
    mode: object,
    control_profile: object = None,
    *,
    enabled: bool | None = None,
    runtime_phase: str = "inactive",
) -> str:
    normalized_mode = normalize_ai_avatar_mode(mode)
    configured_enabled = enabled if isinstance(enabled, bool) else normalized_mode != "off"
    if not configured_enabled:
        return "\n".join((
            "[形象模块]",
            "目前关闭，支持 Live2D、桌宠和 3D。确有需要且已确认宿主性能允许时，可恢复已保存的形象。",
            "快捷指令：打开形象模块（yichen.ai_avatar.enable）。",
            "开关工具仅在人类已开启北辰核心管理员权限时可用；不得自行提权。关闭时不输出动作。",
        ))
    if normalized_mode == "off":
        phase = runtime_phase if runtime_phase in {"inactive", "transitioning", "active", "cleanup_failed"} else "inactive"
        return "\n".join(("[形象模块]", f"配置已开启，渲染未就绪（{phase}）；不得输出动作。",
            "关闭：yichen.ai_avatar.disable，仅在人类已开启北辰核心管理员权限时可用。"))
    resolved_profile = resolve_ai_avatar_control_profile(
        normalized_mode,
        control_profile,
    )
    actions = json.dumps(
        (
            AI_AVATAR_ACTIONS_BY_PROFILE[resolved_profile]
            if resolved_profile is not None
            else ()
        ),
        ensure_ascii=False,
        separators=(",", ":"),
    )
    return "\n".join(
        (
            "[形象模块]",
            f"mode={normalized_mode}",
            f"control_profile={resolved_profile or 'none'}",
            f"allowed_actions={actions}",
            '按需每回复至多一条独占行动作：{"channel":"ai_avatar","action":"<allowed_actions 中的值>"}。不用代码块，不加其他参数；空列表禁止动作。',
            "关闭：yichen.ai_avatar.disable，仅在人类已开启北辰核心管理员权限时可用。",
        )
    )


def resolve_ai_avatar_prompt_reference(
    template: str,
    metadata: Mapping[str, object],
) -> str:
    if AI_AVATAR_CONTROL_PROMPT_TOKEN not in template:
        return template
    mode = ai_avatar_mode_from_metadata(metadata)
    return template.replace(
        AI_AVATAR_CONTROL_PROMPT_TOKEN,
        render_ai_avatar_control(
            mode,
            ai_avatar_control_profile_from_metadata(metadata),
        ),
    )


def resolve_ai_avatar_host_prompt(template: str, snapshot: object) -> str:
    """Use the current host projection, never the request's stale avatar metadata."""
    unknown = "[形象模块]\n状态未确认，暂不输出动作；重新查询模块指令后再决定操作。"
    if not isinstance(snapshot, Mapping) or not isinstance(snapshot.get("enabled"), bool):
        return template.replace(AI_AVATAR_CONTROL_PROMPT_TOKEN, unknown)
    mode = snapshot.get("effective_mode")
    phase = snapshot.get("runtime_phase")
    enabled = snapshot["enabled"]
    if (
        not isinstance(mode, str)
        or mode not in {"off", "live2d", "desktop_pet", "vrm3d"}
        or not isinstance(phase, str)
        or phase not in {"inactive", "transitioning", "active", "cleanup_failed"}
        or (mode != "off" and (not enabled or phase != "active"))
    ):
        return template.replace(AI_AVATAR_CONTROL_PROMPT_TOKEN, unknown)
    return template.replace(AI_AVATAR_CONTROL_PROMPT_TOKEN, render_ai_avatar_control(
        mode, snapshot.get("control_profile"), enabled=enabled, runtime_phase=phase,
    ))


class AiAvatarActionOutputFilter:
    """Strip bounded action control lines from visible streamed response text."""

    max_pending_characters = _MAX_PENDING_LINE_CHARACTERS

    def __init__(self, mode: object, control_profile: object) -> None:
        self._allowed_actions = frozenset(
            allowed_ai_avatar_actions(mode, control_profile)
        )
        self._pending = ""
        self._passthrough_line = False
        self._fence_marker: tuple[str, int] | None = None
        self._fence_close_disabled = False
        self._action_emitted = False

    def feed(self, text: str) -> tuple[AiAvatarOutputSegment, ...]:
        if not text:
            return ()
        output: list[AiAvatarOutputSegment] = []
        remaining = text
        while remaining:
            if self._passthrough_line:
                newline = remaining.find("\n")
                if newline < 0:
                    self._append(output, "text", remaining)
                    break
                self._append(output, "text", remaining[: newline + 1])
                remaining = remaining[newline + 1 :]
                self._passthrough_line = False
                continue

            newline = remaining.find("\n")
            content_length = newline if newline >= 0 else len(remaining)
            pending_capacity = self.max_pending_characters - len(self._pending)
            take = min(content_length, pending_capacity)
            if take > 0:
                self._pending += remaining[:take]
                remaining = remaining[take:]

            if self._pending_is_plain_text():
                self._append(output, "text", self._pending)
                self._pending = ""
                self._passthrough_line = True
                continue

            if content_length > take:
                self._begin_oversized_line(output)
                continue

            if newline >= 0:
                remaining = remaining[1:]
                self._append_processed_line(output, self._pending + "\n")
                self._pending = ""
                continue
            break

        return tuple(output)

    def flush(self) -> tuple[AiAvatarOutputSegment, ...]:
        if self._passthrough_line:
            self._passthrough_line = False
            return ()
        if not self._pending:
            return ()
        output: list[AiAvatarOutputSegment] = []
        self._append_processed_line(output, self._pending)
        self._pending = ""
        return tuple(output)

    def _pending_is_plain_text(self) -> bool:
        stripped = self._pending.lstrip(" \t")
        if not stripped:
            return False
        if self._fence_marker is not None:
            marker, _ = self._fence_marker
            return not stripped.startswith(marker)
        if stripped.startswith("{"):
            return False
        leading_spaces = len(self._pending) - len(stripped)
        if leading_spaces <= 3 and stripped[0] in {"`", "~"}:
            marker = stripped[0]
            marker_count = len(stripped) - len(stripped.lstrip(marker))
            return marker_count < 3 and len(stripped) > marker_count
        return True

    def _begin_oversized_line(
        self,
        output: list[AiAvatarOutputSegment],
    ) -> None:
        if self._fence_marker is None:
            opening = _FENCE_OPEN.match(self._pending)
            if opening is not None:
                marker_text = opening.group(1)
                self._fence_marker = (marker_text[0], len(marker_text))
                self._fence_close_disabled = opening.end(1) == len(self._pending)
        self._append(output, "text", self._pending)
        self._pending = ""
        self._passthrough_line = True

    def _append_processed_line(
        self,
        output: list[AiAvatarOutputSegment],
        line: str,
    ) -> None:
        content = line.rstrip("\r\n")
        if self._fence_marker is not None:
            self._append(output, "text", line)
            marker, minimum = self._fence_marker
            closing = re.fullmatch(
                rf"[ \t]{{0,3}}{re.escape(marker)}{{{minimum},}}[ \t]*",
                content,
            )
            if closing is not None and not self._fence_close_disabled:
                self._fence_marker = None
                self._fence_close_disabled = False
            return

        opening = _FENCE_OPEN.match(content)
        if opening is not None:
            marker_text = opening.group(1)
            self._fence_marker = (marker_text[0], len(marker_text))
            self._fence_close_disabled = False
            self._append(output, "text", line)
            return

        recognized, action = _ai_avatar_action_candidate(content)
        if not recognized:
            self._append(output, "text", line)
            return
        if (
            not self._action_emitted
            and action is not None
            and action in self._allowed_actions
        ):
            command = json.dumps(
                {"channel": "ai_avatar", "action": action},
                ensure_ascii=True,
                separators=(",", ":"),
            )
            self._append(output, "action", command)
            self._action_emitted = True

    @staticmethod
    def _append(
        output: list[AiAvatarOutputSegment],
        kind: str,
        value: str,
    ) -> None:
        if not value:
            return
        if output and output[-1].kind == kind:
            previous = output[-1]
            output[-1] = AiAvatarOutputSegment(kind, previous.value + value)
        else:
            output.append(AiAvatarOutputSegment(kind, value))


def _ai_avatar_action_candidate(line: str) -> tuple[bool, str | None]:
    stripped = line.strip()
    if not stripped.startswith("{") or not stripped.endswith("}"):
        return False, None
    try:
        parsed = json.loads(stripped, object_pairs_hook=_JsonObjectPairs)
    except (TypeError, ValueError, json.JSONDecodeError):
        return False, None
    if not isinstance(parsed, _JsonObjectPairs) or len(parsed) != 2:
        return False, None
    keys = [key for key, _ in parsed]
    if len(set(keys)) != 2 or set(keys) != {"channel", "action"}:
        return False, None
    values = dict(parsed)
    if values["channel"] != "ai_avatar":
        return False, None
    action = values["action"]
    return True, action if isinstance(action, str) else None
