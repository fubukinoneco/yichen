"""Vision module - prompt content.

The module owns the prompt wording. YiChen/Beichen only inserts the rendered
block above the next user input; it never interprets the content.
"""

from __future__ import annotations

from .settings import VisionControlSettings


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
