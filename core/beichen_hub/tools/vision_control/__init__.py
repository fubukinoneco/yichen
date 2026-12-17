"""Beichen Hub vision_control module.

Independent, self-contained module. YiChen binds the selected capture target
and invokes this module through its own bridge; no other code imports
Beichen/Desktop internals.
"""

from __future__ import annotations

from .prompts import (
    prepend_visual_prompt,
    render_active_prompt,
    render_module_prompt,
    render_passive_prompt,
)
from .screen_capture import (
    VisionCaptureUnavailableError,
    available,
    capture_target_png,
)
from .settings import (
    VisionControlSettings,
    VisionControlSettingsStore,
)
from .targets import (
    VisionCaptureTargetUnavailableError,
    capture_target_available,
    enumerate_capture_targets,
)

__all__ = [
    "VisionCaptureUnavailableError",
    "VisionCaptureTargetUnavailableError",
    "VisionControlSettings",
    "VisionControlSettingsStore",
    "available",
    "capture_target_available",
    "capture_target_png",
    "enumerate_capture_targets",
    "prepend_visual_prompt",
    "render_active_prompt",
    "render_module_prompt",
    "render_passive_prompt",
]
