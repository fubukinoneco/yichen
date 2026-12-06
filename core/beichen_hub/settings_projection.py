from __future__ import annotations

from typing import TYPE_CHECKING, Any

from core.llm_core import ChatMessage, ContentPart

from .agent.messages import estimate_messages_tokens
from .connectors.native import NativeInteractionConnector, NATIVE_DESKTOP_SESSION_ID
from .contracts import ControlMode, PersonaState, ResolvedWorkMode, WorkModeSelectionSource, utc_now
from .prompting.modules.personality import render_personality
from .prompting.modules.tool_navigation import render_tool_navigation
from .prompting import work_mode_scope_key
from .xingshi_graph.notebook_v3 import render_active_notes

if TYPE_CHECKING:
    from .application import BeichenApplication


PROMPT_SECTIONS = frozenset({"personality", "tool_navigation", "notebook"})


def desktop_work_mode_scope() -> str:
    """Use the real connector identity without admitting a run or resolving a mode."""
    connector = NativeInteractionConnector()
    information = connector.text_information(
        text="settings",
        channel_id="",
        model_id="",
        session_id=NATIVE_DESKTOP_SESSION_ID,
        work_mode_id=None,
    )
    return work_mode_scope_key(connector.bridge.to_inbound_event(information))


def _desktop_work_mode_snapshot(application: BeichenApplication) -> tuple[str, PersonaState, int]:
    scope_key = desktop_work_mode_scope()
    persona = application.persona_store.snapshot()
    return scope_key, persona, persona.active_work_modes.get(scope_key, 1)


def read_desktop_work_mode_status(application: BeichenApplication) -> dict[str, Any]:
    _, persona, mode_id = _desktop_work_mode_snapshot(application)
    mode = next(mode for mode in persona.work_modes if mode.mode_id == mode_id)
    return {"mode_id": mode_id, "title": mode.title}


def read_desktop_work_mode(application: BeichenApplication) -> dict[str, Any]:
    scope_key, persona, mode_id = _desktop_work_mode_snapshot(application)
    return {
        "scope_key": scope_key,
        "target_work_mode_id": mode_id,
        "persona": persona.model_dump(mode="json", exclude={"appearance"}),
    }


def switch_desktop_work_mode(
    application: BeichenApplication, mode_id: int
) -> dict[str, Any]:
    if isinstance(mode_id, bool) or not isinstance(mode_id, int) or mode_id < 1:
        raise ValueError("beichen.settings_request_invalid")
    application.persona_store.switch_work_mode(
        desktop_work_mode_scope(), mode_id, source=WorkModeSelectionSource.USER_ACTION
    )
    return {**read_desktop_work_mode(application), "applied": True}


def read_prompt_projection(
    application: BeichenApplication,
    *,
    section: str,
    source: str = "configuration",
    work_mode_id: int = 1,
) -> dict[str, Any]:
    """Read one settings fragment, never assemble a run or disclose its messages.

    Historical fragments are exposed only through the authenticated desktop
    operation. The caller supplies its already identity-bound application.
    """
    if section not in PROMPT_SECTIONS or source not in {"configuration", "latest"}:
        raise ValueError("beichen.prompt_projection_invalid")
    result: dict[str, Any] = {
        "section": section,
        "source": source,
        "state": "available",
        "content": "",
        "snapshot_id": None,
        "created_at": utc_now().isoformat(),
        "work_mode_id": work_mode_id,
        "token_estimate": 0,
        "token_estimate_kind": "runtime_conservative_utf8_v1",
        "includes_tool_schemas": False,
    }
    if source == "latest":
        snapshot = application.runtime_evidence.prompt_snapshots.latest()
        if snapshot is None:
            result.update(state="unavailable", reason_code="prompt_snapshot_not_found")
            return result
        result.update(
            snapshot_id=str(snapshot.snapshot_id),
            created_at=snapshot.created_at.isoformat(),
            work_mode_id=snapshot.work_mode_id,
        )
        if section == "notebook":
            if snapshot.context is None:
                result.update(
                    state="unavailable", reason_code="prompt_context_not_captured"
                )
                return result
            content = "\n\n".join(
                selected.fragment.content
                for selected in snapshot.context.selected
                if selected.fragment.category == "notebook"
                and selected.fragment.provenance == "notebook:v3:frozen"
                and selected.fragment.content.startswith("[主动笔记]\n")
            )
        else:
            content = next(
                (
                    module.rendered_content
                    for module in snapshot.modules
                    if module.module_id.value == section
                ),
                "",
            )
    else:
        persona = application.persona_store.snapshot()
        mode = next(
            (item for item in persona.work_modes if item.mode_id == work_mode_id), None
        )
        if mode is None:
            raise ValueError("beichen.work_mode_not_found")
        if section == "personality":
            content = render_personality(
                persona.personality.replace(
                    "{{ASSISTANT_NAME}}",
                    (
                        persona.appearance.ai_name
                        if persona.appearance is not None
                        else application.hub_settings.load_legacy_appearance()["ai_name"]
                    ),
                ),
                mode.prompt,
            )
        elif section == "tool_navigation":
            current = ResolvedWorkMode(
                scope_key="settings:read_only_preview",
                definition=mode,
                source=WorkModeSelectionSource.DEFAULT,
            )
            content = render_tool_navigation(
                catalog=application.capability_registry.snapshot(
                    current, ControlMode.PROJECT
                ),
                sequence_catalog=application.sequence_protocols.snapshot(),
                modes=tuple(persona.work_modes),
                current=current,
            )
        else:
            content = render_active_notes(
                application.xingshi_graph.notebook_v3_repository.read_active_notes()
            )
    result["content"] = content
    result["token_estimate"] = (
        estimate_messages_tokens(
            [
                ChatMessage(
                    role="system", content=[ContentPart(type="text", text=content)]
                )
            ]
        )
        if content
        else 0
    )
    return result
