"""Vision module - prompt content.

The module owns the prompt wording. YiChen/Beichen only inserts the rendered
block above the next user input; it never interprets the content.
"""

from __future__ import annotations

from .settings import VisionControlSettings


CONTROL_MODE_SHORTCUTS = (
    "\n【控制模式快捷指令】用户已开启控制模式，无需逐次确认。需要操作时调用 "
    "yichen.vision_control.pointer_click / pointer_move / scroll / text_input / hotkey。"
    "鼠标 x、y 必须属于最近截图坐标系，并同时传 frame_width、frame_height；"
    "允许统一使用 1000x1000 归一化坐标系（x、y 为 0..999）；"
    "不得提供全局坐标、窗口句柄或路径，也不得自行选窗或用快捷键绕过聚焦限制。"
    "每次操作开始时仅尝试将已绑定窗口置于前台一次，可能打断其他窗口的使用；Windows 拒绝时停止。"
    "操作中焦点或目标变化会立即停止；部分执行不得整次重试，也不会再次抢回焦点。"
    "snapshot_required 或 capture_target_changed 时按需重拍后重新决策，无需重新开启。"
    "只有目标丢失或会话结束才需用户重新开启。显示器键盘只使用主要位于该显示器的当前前台窗口。"
)

CAPTURE_SHORTCUT = (
    "\n需要查看当前画面或重新确认时，可按需调用 yichen.vision_control.capture，参数为空；"
    "只截取用户已选目标，不另选窗口或区域。不必每轮调用。"
)


def render_passive_prompt(settings: VisionControlSettings) -> str:
    configured = (settings.passive_prompt or "").strip()
    if configured:
        return configured
    return VisionControlSettings().passive_prompt


def render_active_prompt(settings: VisionControlSettings) -> str:
    configured = (settings.active_prompt or "").strip()
    if configured:
        return configured
    return VisionControlSettings().active_prompt


def render_module_prompt(
    settings: VisionControlSettings,
    *,
    active: bool = False,
) -> str:
    """Render the module dynamic prompt block that YiChen inserts above user input."""
    if not settings.enabled:
        return ""
    body = render_active_prompt(settings) if active else render_passive_prompt(settings)
    body = f"{body}{CAPTURE_SHORTCUT}"
    if settings.effective_mode == "full_control":
        body = f"{body}{CONTROL_MODE_SHORTCUTS}"
    return f"[视觉模块动态提示]\n{body}"


def render_conversation_prompt(
    settings: VisionControlSettings,
    *,
    has_snapshot: bool,
) -> str:
    """Simpler entry used when YiChen sends a normal user conversation.

    User conversations always capture a fresh image at the conversation
    resolution; the active sentinel loop is an optional extra and never replaces
    this flow.
    """
    return prepend_visual_prompt(
        "",
        settings=settings,
        active=False,
        has_snapshot=has_snapshot,
    )


def prepend_visual_prompt(
    user_text: str,
    *,
    settings: VisionControlSettings,
    active: bool = False,
    has_snapshot: bool,
) -> str:
    """Return user text with the module dynamic prompt inserted above it.

    The snapshot hint is always present so the model treats the attached image
    as the current visual content. When no snapshot is attached the prompt still
    says so explicitly instead of silently implying current visuals.
    """
    module_block = render_module_prompt(settings, active=active)
    if not module_block:
        return user_text
    snapshot_note = (
        "当前已附视觉快照，请以该快照作为当前视觉内容。"
        if has_snapshot
        else "本次未附带视觉快照，不得将旧图当作当前画面。"
    )
    trimmed = (user_text or "").strip()
    return f"{module_block}\n{snapshot_note}\n\n用户输入：{trimmed}".strip() if trimmed else f"{module_block}\n{snapshot_note}".strip()
