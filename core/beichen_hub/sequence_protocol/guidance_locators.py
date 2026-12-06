"""Exact legacy references routed to guide reading, without changing their identity."""
from __future__ import annotations

from dataclasses import dataclass

from core.shared.workbench_control_wire import WORKBENCH_CONTROL_GUIDE_ID

from .guidance import (
    BEICHEN_OPERATING_GUIDE_ID,
    SEQUENCE_AUTHORING_GUIDE_ID,
    STANDARD_GUIDE_IDS,
    WORKBENCH_USE_PURPOSE,
    XINGSHI_OPERATING_GUIDE_ID,
    YICHEN_OPERATING_GUIDE_ID,
)


@dataclass(frozen=True, slots=True)
class GuidanceLocator:
    requested_locator: str
    guide_id: str
    default_purpose: str
    locator_kind: str


# These are presentation targets only, never protocol aliases or new content pins.
_COMPATIBILITY_TARGETS: dict[str, tuple[str, str, str]] = {
    XINGSHI_OPERATING_GUIDE_ID: (BEICHEN_OPERATING_GUIDE_ID, "xingshi", "guide_ref"),
    "handbooks/component_install.md": (YICHEN_OPERATING_GUIDE_ID, "component_publish", "handbook_ref"),
    "handbooks/conversation_plugin_install.md": (YICHEN_OPERATING_GUIDE_ID, "component_plugin", "handbook_ref"),
    "handbooks/component_view_style_install.md": (YICHEN_OPERATING_GUIDE_ID, "component_publish", "handbook_ref"),
    "handbooks/beichen_capability_protocol_install.md": (SEQUENCE_AUTHORING_GUIDE_ID, "create_import", "handbook_ref"),
    "handbooks/sequencer_protocol_install.md": (SEQUENCE_AUTHORING_GUIDE_ID, "create_import", "handbook_ref"),
    "handbooks/xingshi_graph_design_install.md": (BEICHEN_OPERATING_GUIDE_ID, "xingshi_change", "handbook_ref"),
    "handbooks/resource_index_data_install.md": (YICHEN_OPERATING_GUIDE_ID, "modules_resources", "handbook_ref"),
    "handbooks/resource_associated_info_install.md": (YICHEN_OPERATING_GUIDE_ID, "modules_resources", "handbook_ref"),
}

for _reference in (
    "adr0011.profile_generation",
    "beichen.lifecycle.same_version_replacement",
    "adr0011.repair_shell",
    "beichen.runtime_state.recovery",
    "beichen.llm_gateway.recovery",
    "beichen.native_dialogue.recovery",
    "beichen.capability_registry.recovery",
    "beichen.sequence_protocol.recovery",
    "beichen.authorization_governance.recovery",
    "beichen.experience_journal.recovery",
    "beichen.automation.recovery",
    "beichen.agent_tasks.recovery",
    "beichen.connectors.recovery",
):
    _COMPATIBILITY_TARGETS[_reference] = (BEICHEN_OPERATING_GUIDE_ID, "diagnostics", "recovery_ref")
for _reference in ("xingshi.basic_store.recovery", "xingshi.recovery.handbook"):
    _COMPATIBILITY_TARGETS[_reference] = (BEICHEN_OPERATING_GUIDE_ID, "xingshi_recovery", "recovery_ref")

# Exact first-party standard-tool manual_refs from the reviewed inventory.
# There is intentionally no manual.* wildcard or dynamic-package fallback.
for _reference in (
    "manual.annotation_store",
    "manual.yichen.annotation_store.delete",
    "manual.yichen.annotation_store.list",
    "manual.yichen.annotation_store.upsert",
    "manual.collection",
    "manual.collection_render",
    "manual.component_user_data",
    "manual.yichen.component_user_data.atomic_replace",
    "manual.yichen.component_user_data.delete",
    "manual.yichen.component_user_data.list",
    "manual.yichen.component_user_data.read",
    "manual.document_io",
    "manual.document_io_convert",
    "manual.document_reader",
    "manual.document_reader_session",
    "manual.media_player",
    "manual.media_player_open_network_reference",
    "manual.media_player_open_reference",
    "manual.media_player_playback",
    "manual.media_player_release_reference",
    "manual.music",
    "manual.music_control_playback",
    "manual.music_open_local_source",
    "manual.music_open_network_source",
    "manual.music_parse_lyrics",
    "manual.music_release_source",
    "manual.music_sync_lyrics",
    "manual.operation_feedback",
    "manual.yichen.operation_feedback.confirmation",
    "manual.yichen.operation_feedback.form_validation",
    "manual.yichen.operation_feedback.task_progress",
    "manual.spreadsheet_io",
    "manual.spreadsheet_io_export_xlsx",
    "manual.system_file_picker",
    "manual.system_file_picker_enumerate",
    "manual.system_file_picker_prepare_asset_reference",
    "manual.system_file_picker_read",
    "manual.system_file_picker_release",
    "manual.system_file_picker_renew",
    "manual.system_file_picker_save_destination",
    "manual.system_file_picker_select",
    "manual.text_editor",
    "manual.text_editor_compose",
    "manual.timed_text",
    "manual.timed_text_parse",
    "manual.video",
    "manual.video_control_playback",
    "manual.video_danmaku_fetch",
    "manual.video_open_local_source",
    "manual.video_open_network_source",
    "manual.video_parse_timed_text",
    "manual.video_release_source",
    "manual.video_set_overlay",
):
    _COMPATIBILITY_TARGETS[_reference] = (YICHEN_OPERATING_GUIDE_ID, "component_tools", "manual_ref")
for _reference in (
    "manual.llm_workbench",
    "manual.yichen.workbench.task_cancel",
    "manual.yichen.workbench.task_get",
    "manual.yichen.workbench.task_list",
    "manual.yichen.workbench.task_submit",
    "manual.yichen.workbench.task_terminal_report_ack",
    "manual.yichen.workbench.task_terminal_report_pull",
):
    _COMPATIBILITY_TARGETS[_reference] = (YICHEN_OPERATING_GUIDE_ID, "workbench_task", "manual_ref")
del _reference


def resolve_guidance_locator(locator: str) -> GuidanceLocator | None:
    if locator in STANDARD_GUIDE_IDS:
        default = WORKBENCH_USE_PURPOSE if locator == WORKBENCH_CONTROL_GUIDE_ID else "index"
        return GuidanceLocator(locator, locator, default, "root")
    target = _COMPATIBILITY_TARGETS.get(locator)
    if target is None:
        return None
    guide_id, purpose, kind = target
    return GuidanceLocator(locator, guide_id, purpose, kind)


def standard_guidance_locators() -> tuple[str, ...]:
    return STANDARD_GUIDE_IDS + tuple(sorted(_COMPATIBILITY_TARGETS))
