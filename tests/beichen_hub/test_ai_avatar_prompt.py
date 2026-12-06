from __future__ import annotations

import re
from pathlib import Path

import pytest

from core.beichen_hub.prompting import ai_avatar as ai_avatar_prompting
from core.beichen_hub.connectors.native import _visible_page_context
from core.beichen_hub import (
    CompositeContextProvider,
    InMemoryPromptSnapshotRepository,
    JsonPersonaStateStore,
    PromptManager,
    PromptingConfig,
)
from core.beichen_hub.contracts import new_invocation_id, new_run_id
from core.beichen_hub.prompting.ai_avatar import (
    AI_AVATAR_ACTIONS_BY_PROFILE,
    AI_AVATAR_CONTROL_PROMPT_REFERENCE,
    AI_AVATAR_CONTROL_PROMPT_TOKEN,
    AiAvatarActionOutputFilter,
    ai_avatar_control_profile_from_metadata,
    ai_avatar_mode_from_metadata,
    render_ai_avatar_control,
    resolve_ai_avatar_prompt_reference,
    resolve_ai_avatar_host_prompt,
)
from core.beichen_hub.prompting.modules.framework import FRAMEWORK_PROMPT
from core.beichen_hub.sidecar_application import (
    _emit_ai_avatar_output,
    _page_context,
)

from .runtime_factories import message_event


PROJECT_ROOT = Path(__file__).resolve().parents[2]


def test_avatar_control_matches_desktop_preview_contract() -> None:
    expected = (PROJECT_ROOT / "tests/fixtures/ai-avatar-control-off.txt").read_text(encoding="utf-8").strip()
    assert render_ai_avatar_control("off", "off") == expected


def test_fixed_framework_uses_only_the_stable_dynamic_reference() -> None:
    assert AI_AVATAR_CONTROL_PROMPT_TOKEN not in FRAMEWORK_PROMPT
    assert "live2d.hiyori_m01" not in FRAMEWORK_PROMPT
    assert "desktop_pet.wave" not in FRAMEWORK_PROMPT
    assert AI_AVATAR_CONTROL_PROMPT_REFERENCE not in FRAMEWORK_PROMPT


def test_resolver_selects_one_mode_allowlist_and_fails_closed() -> None:
    template = f"AI 形象控制：{AI_AVATAR_CONTROL_PROMPT_TOKEN}"
    resolved = resolve_ai_avatar_prompt_reference(
        template,
        {
            "page_context": {
                "ai_avatar_mode": "live2d",
                "ai_avatar_control_profile": "live2d.hiyori",
            }
        },
    )
    assert AI_AVATAR_CONTROL_PROMPT_TOKEN not in resolved
    assert "mode=live2d" in resolved
    assert "control_profile=live2d.hiyori" in resolved
    assert "allowed_actions=[]" in resolved
    assert "live2d.hiyori_m01" not in resolved
    assert "live2d.hiyori_m10" not in resolved
    assert "desktop_pet.wave" not in resolved
    assert "vrm3d.wave" not in resolved

    custom_live2d = resolve_ai_avatar_prompt_reference(
        f"AI 形象控制：{AI_AVATAR_CONTROL_PROMPT_TOKEN}",
        {
            "page_context": {
                "ai_avatar_mode": "live2d",
                "ai_avatar_control_profile": "live2d.none",
            }
        },
    )
    assert "control_profile=live2d.none" in custom_live2d
    assert "allowed_actions=[]" in custom_live2d
    assert "live2d.hiyori_m01" not in custom_live2d

    missing_profile = resolve_ai_avatar_prompt_reference(
        f"AI 形象控制：{AI_AVATAR_CONTROL_PROMPT_TOKEN}",
        {"page_context": {"ai_avatar_mode": "live2d"}},
    )
    assert "control_profile=none" in missing_profile
    assert "allowed_actions=[]" in missing_profile
    assert "live2d.hiyori_m01" not in missing_profile

    mismatched_profile = render_ai_avatar_control(
        "live2d",
        "desktop_pet.codex_v2",
    )
    assert "control_profile=none" in mismatched_profile
    assert "allowed_actions=[]" in mismatched_profile

    assert (
        ai_avatar_mode_from_metadata({"page_context": {"ai_avatar_mode": "../../gpu"}})
        == "off"
    )
    assert (
        ai_avatar_control_profile_from_metadata(
            {
                "page_context": {
                    "ai_avatar_mode": "desktop_pet",
                    "ai_avatar_control_profile": "desktop_pet.codex_v2",
                }
            }
        )
        == "desktop_pet.codex_v2"
    )
    assert (
        ai_avatar_control_profile_from_metadata(
            {
                "page_context": {
                    "ai_avatar_mode": "live2d",
                    "ai_avatar_control_profile": "vrm3d.standard",
                }
            }
        )
        is None
    )
    assert "关闭时不输出动作" in render_ai_avatar_control("../../gpu")


@pytest.mark.parametrize("snapshot", [None, {}, {"enabled": "true"}, {"enabled": True, "effective_mode": [], "runtime_phase": "active"}])
def test_unknown_host_avatar_state_cannot_claim_closed_or_offer_actions(snapshot) -> None:
    rendered = resolve_ai_avatar_host_prompt(AI_AVATAR_CONTROL_PROMPT_TOKEN, snapshot)
    assert "状态未确认" in rendered
    assert "allowed_actions" not in rendered


def test_host_avatar_prompt_distinguishes_configuration_from_renderer_readiness() -> None:
    snapshot = {"enabled": True, "effective_mode": "off", "runtime_phase": "transitioning", "control_profile": "off"}
    rendered = resolve_ai_avatar_host_prompt(AI_AVATAR_CONTROL_PROMPT_TOKEN, snapshot)
    assert "配置已开启，渲染未就绪" in rendered
    assert "yichen.ai_avatar.disable" in rendered
    assert "yichen.ai_avatar.enable" not in rendered
    assert "allowed_actions" not in rendered
    active = resolve_ai_avatar_host_prompt(AI_AVATAR_CONTROL_PROMPT_TOKEN, {
        **snapshot, "effective_mode": "live2d", "runtime_phase": "active", "control_profile": "live2d.hiyori",
    })
    assert "allowed_actions=[]" in active
    assert "live2d.hiyori_m01" not in active
    assert "人类已开启北辰核心管理员" in active


def test_activity_projection_carries_only_bounded_avatar_control_values() -> None:
    activity_context = {
        "projection": {
            "surface": {
                "title": "个人桌面",
                "surface_id": "desktop:personal",
            },
            "fields": [
                {
                    "key": "ai_avatar.mode",
                    "value": {"type": "string", "value": "desktop_pet"},
                },
                {
                    "key": "ai_avatar.control_profile",
                    "value": {
                        "type": "string",
                        "value": "desktop_pet.codex_v2",
                    },
                },
                {
                    "key": "capability_registry.person_id",
                    "value": {"type": "string", "value": "person-a"},
                },
                {
                    "key": "capability_registry.workspace_id",
                    "value": {"type": "string", "value": "workspace-a"},
                },
                {
                    "key": "capability_registry.generation",
                    "value": {"type": "integer", "value": 7},
                },
                {
                    "key": "capability_registry.catalog_hash",
                    "value": {"type": "string", "value": "a" * 64},
                },
                {
                    "key": "capability_registry.availability",
                    "value": {"type": "string", "value": "available"},
                },
                {
                    "key": "capability_registry.content",
                    "value": {"type": "string", "value": "registry-v7"},
                },
            ],
        }
    }
    projected = _page_context(activity_context)
    assert projected["ai_avatar_mode"] == "desktop_pet"
    assert projected["ai_avatar_control_profile"] == "desktop_pet.codex_v2"
    visible = _visible_page_context(projected)
    assert visible["ai_avatar_mode"] == "desktop_pet"
    assert visible["ai_avatar_control_profile"] == "desktop_pet.codex_v2"
    assert visible["capability_registry"] == {
        "person_id": "person-a",
        "workspace_id": "workspace-a",
        "generation": 7,
        "catalog_hash": "a" * 64,
        "availability": "available",
        "content": "registry-v7",
    }
    assert set(visible) <= {
        "page_name",
        "page_path",
        "activity_summary",
        "ai_avatar_mode",
        "ai_avatar_control_profile",
        "capability_registry",
    }




@pytest.mark.parametrize(
    ("mode", "profile", "expected_action", "excluded_action"),
    [
        ("live2d", "live2d.hiyori", "live2d.hiyori_m01", "desktop_pet.wave"),
        (
            "desktop_pet",
            "desktop_pet.codex_v2",
            "desktop_pet.wave",
            "live2d.hiyori_m01",
        ),
    ],
)
def test_prompt_does_not_inject_framework_owned_registry(
    tmp_path,
    mode: str,
    profile: str,
    expected_action: str,
    excluded_action: str,
) -> None:
    prompt_manager = PromptManager(
        config=PromptingConfig(),
        persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
        context_retriever=CompositeContextProvider(),
        snapshot_repository=InMemoryPromptSnapshotRepository(),
    )
    event = message_event("production-registry-prompt:1", text="delegate")
    event = event.model_copy(
        update={
            "source": event.source.model_copy(
                update={
                    "metadata": {
                        **event.source.metadata,
                        "page_context": {
                            "ai_avatar_mode": mode,
                            "ai_avatar_control_profile": profile,
                            "capability_registry": {
                                "person_id": "person-a",
                                "workspace_id": "workspace-a",
                                "generation": 1,
                                "catalog_hash": "a" * 64,
                                "availability": "available",
                                "content": "FRAMEWORK_OWNED_REGISTRY "
                                + AI_AVATAR_CONTROL_PROMPT_TOKEN,
                            },
                        },
                    }
                }
            )
        }
    )
    assembly = prompt_manager.assemble(
        root_event=event,
        trigger_event=event,
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
    )
    assert all(
        module.module_id.value != "capability_registry"
        for module in assembly.snapshot.modules
    )
    content = assembly.snapshot.system_prompt
    assert "FRAMEWORK_OWNED_REGISTRY" not in content
    assert AI_AVATAR_CONTROL_PROMPT_TOKEN not in content
    assert expected_action not in content
    assert excluded_action not in content


def test_rust_registry_renderer_carries_exact_gateway_and_dynamic_avatar_token() -> None:
    renderer = (
        PROJECT_ROOT
        / "apps/yichen-desktop/src-tauri/src/capability_registry.rs"
    ).read_text(encoding="utf-8")
    quick_commands = renderer.split("fn quick_commands", 1)[1].split(
        "pub(crate) fn apply_person_snapshot", 1
    )[0]

    assert "yichen.workbench.task_submit" in quick_commands
    assert "yichen.workbench.task_cancel" in quick_commands
    assert "yichen.workbench.run_" not in quick_commands
    assert AI_AVATAR_CONTROL_PROMPT_TOKEN in quick_commands




def _filter_output(
    output_filter: AiAvatarActionOutputFilter,
    *chunks: str,
) -> tuple[str, list[str]]:
    segments = [segment for chunk in chunks for segment in output_filter.feed(chunk)]
    segments.extend(output_filter.flush())
    return (
        "".join(segment.value for segment in segments if segment.kind == "text"),
        [segment.value for segment in segments if segment.kind == "action"],
    )


def test_stream_filter_recognizes_cross_chunk_command_and_keeps_order() -> None:
    output_filter = AiAvatarActionOutputFilter(
        "desktop_pet",
        "desktop_pet.codex_v2",
    )
    text, actions = _filter_output(
        output_filter,
        '先想一想。\n{"channel":"ai_',
        'avatar","action":"desktop_pet.wave"}\n然后回答。',
    )

    assert text == "先想一想。\n然后回答。"
    assert actions == ['{"channel":"ai_avatar","action":"desktop_pet.wave"}']


def test_stream_filter_hides_invalid_commands_and_emits_at_most_one() -> None:
    output_filter = AiAvatarActionOutputFilter(
        "desktop_pet",
        "desktop_pet.codex_v2",
    )
    text, actions = _filter_output(
        output_filter,
        '{"channel":"ai_avatar","action":"desktop_pet.unknown"}\n'
        '{"channel":"ai_avatar","action":42}\n'
        '{"channel":"ai_avatar","action":"desktop_pet.wave"}\n'
        '{"action":"desktop_pet.jump","channel":"ai_avatar"}\n'
        "完成",
    )

    assert text == "完成"
    assert actions == ['{"channel":"ai_avatar","action":"desktop_pet.wave"}']


def test_stream_filter_preserves_fenced_commands_and_ordinary_json() -> None:
    output_filter = AiAvatarActionOutputFilter(
        "desktop_pet",
        "desktop_pet.codex_v2",
    )
    source = (
        "```json\n"
        '{"channel":"ai_avatar","action":"desktop_pet.wave"}\n'
        "```\n"
        '{"channel":"ai_avatar","action":"desktop_pet.wave","note":"example"}\n'
        '{"channel":"other","action":"desktop_pet.wave"}\n'
        '{"channel":"ai_avatar","channel":"ai_avatar",'
        '"action":"desktop_pet.wave"}\n'
    )
    text, actions = _filter_output(output_filter, source[:17], source[17:])

    assert text == source
    assert actions == []


def test_stream_filter_fails_closed_for_custom_live2d_and_missing_profile() -> None:
    command = '{"channel":"ai_avatar","action":"live2d.hiyori_m01"}'
    for output_filter in (
        AiAvatarActionOutputFilter("live2d", "live2d.none"),
        AiAvatarActionOutputFilter("live2d", None),
        AiAvatarActionOutputFilter("live2d", "vrm3d.standard"),
    ):
        text, actions = _filter_output(output_filter, command)
        assert text == ""
        assert actions == []


def test_stream_filter_bounds_unterminated_candidate_line() -> None:
    output_filter = AiAvatarActionOutputFilter(
        "desktop_pet",
        "desktop_pet.codex_v2",
    )
    oversized = "{" + ("x" * (output_filter.max_pending_characters + 32))

    text, actions = _filter_output(output_filter, oversized)

    assert text == oversized
    assert actions == []


def test_stream_filter_keeps_oversized_fence_fail_closed_across_chunks() -> None:
    output_filter = AiAvatarActionOutputFilter(
        "desktop_pet",
        "desktop_pet.codex_v2",
    )
    opening = "```json" + ("x" * output_filter.max_pending_characters)
    inside = '{"channel":"ai_avatar","action":"desktop_pet.wave"}'
    outside = '{"channel":"ai_avatar","action":"desktop_pet.jump"}'

    first = output_filter.feed(opening)
    assert len(output_filter._pending) <= output_filter.max_pending_characters
    remaining = output_filter.feed(f"\n{inside}\n```\n{outside}\n")
    flushed = output_filter.flush()
    segments = [*first, *remaining, *flushed]

    assert (
        "".join(segment.value for segment in segments if segment.kind == "text")
        == f"{opening}\n{inside}\n```\n"
    )
    assert [segment.value for segment in segments if segment.kind == "action"] == [
        '{"channel":"ai_avatar","action":"desktop_pet.jump"}'
    ]


def test_stream_filter_never_underestimates_oversized_fence_marker() -> None:
    output_filter = AiAvatarActionOutputFilter(
        "desktop_pet",
        "desktop_pet.codex_v2",
    )
    opening = "`" * (output_filter.max_pending_characters + 1)
    short_closing = "`" * output_filter.max_pending_characters
    command = '{"channel":"ai_avatar","action":"desktop_pet.wave"}'
    source = f"{opening}\n{command}\n{short_closing}\n{command}\n"

    text, actions = _filter_output(
        output_filter,
        source[: output_filter.max_pending_characters],
        source[output_filter.max_pending_characters :],
    )

    assert text == source
    assert actions == []


def test_stream_filter_never_parses_an_oversized_single_chunk_candidate(
    monkeypatch,
) -> None:
    output_filter = AiAvatarActionOutputFilter(
        "desktop_pet",
        "desktop_pet.codex_v2",
    )
    oversized = "{" + ("x" * output_filter.max_pending_characters)
    command = '{"channel":"ai_avatar","action":"desktop_pet.wave"}'
    original_candidate = ai_avatar_prompting._ai_avatar_action_candidate
    parsed_lengths: list[int] = []

    def bounded_candidate(line: str) -> tuple[bool, str | None]:
        parsed_lengths.append(len(line))
        assert len(line) <= output_filter.max_pending_characters
        return original_candidate(line)

    monkeypatch.setattr(
        ai_avatar_prompting,
        "_ai_avatar_action_candidate",
        bounded_candidate,
    )
    text, actions = _filter_output(
        output_filter,
        f"{oversized}\n{command}\n",
    )

    assert text == f"{oversized}\n"
    assert actions == ['{"channel":"ai_avatar","action":"desktop_pet.wave"}']
    assert parsed_lengths == [len(command)]


def test_sidecar_avatar_boundary_excludes_actions_from_visible_text_buffer() -> None:
    class Responder:
        def __init__(self) -> None:
            self.events: list[tuple[str, dict[str, str]]] = []

        def event(self, event: str, payload: dict[str, str]) -> bool:
            self.events.append((event, payload))
            return True

    responder = Responder()
    assistant_text: list[str] = []
    output_filter = AiAvatarActionOutputFilter("desktop_pet", "desktop_pet.codex_v2")
    _emit_ai_avatar_output(
        responder,  # type: ignore[arg-type]
        output_filter.feed(
            '可见正文\n{"channel":"ai_avatar","action":"desktop_pet.wave"}\n'
        ),
        assistant_text,
        [],
    )
    _emit_ai_avatar_output(
        responder,  # type: ignore[arg-type]
        output_filter.flush(),
        assistant_text,
        [],
    )

    assert "".join(assistant_text) == "可见正文\n"
    assert responder.events == [
        ("delta", {"kind": "text", "text": "可见正文\n"}),
        (
            "status",
            {
                "kind": "ai_avatar_action",
                "text": ('{"channel":"ai_avatar","action":"desktop_pet.wave"}'),
            },
        ),
    ]
    assert "desktop_pet.wave" not in "".join(
        payload.get("text", "")
        for event, payload in responder.events
        if event == "delta"
    )


def test_profile_action_table_keeps_all_live2d_profiles_fail_closed() -> None:
    assert AI_AVATAR_ACTIONS_BY_PROFILE["live2d.none"] == ()
    assert AI_AVATAR_ACTIONS_BY_PROFILE["live2d.hiyori"] == ()
    assert _filter_output(
        AiAvatarActionOutputFilter("live2d", "live2d.hiyori"),
        '{"channel":"ai_avatar","action":"live2d.hiyori_m01"}\n',
    ) == ("", [])


def test_python_action_profiles_match_frontend_source_catalogs() -> None:
    prompt_contract = (
        PROJECT_ROOT / "apps/yichen-desktop-ui/src/modules/ai-avatar/prompt-contract.ts"
    ).read_text(encoding="utf-8")
    pet_catalog = (
        PROJECT_ROOT
        / "apps/yichen-desktop-ui/src/modules/ai-avatar/desktop-pet-pack.ts"
    ).read_text(encoding="utf-8")

    profile_type = re.search(
        r"export type AiAvatarControlProfile =(?P<body>.*?);",
        prompt_contract,
        flags=re.DOTALL,
    )
    vrm_actions = re.search(
        r"const VRM3D_STANDARD_ACTIONS = Object\.freeze\(\[(?P<body>.*?)\]"
        r" as const\);",
        prompt_contract,
        flags=re.DOTALL,
    )
    pet_cues = re.search(
        r"export const DESKTOP_PET_ACTION_CUES = \[(?P<body>.*?)\] as const;",
        pet_catalog,
        flags=re.DOTALL,
    )
    assert profile_type is not None
    assert vrm_actions is not None
    assert pet_cues is not None

    frontend_profiles = tuple(re.findall(r'\|\s*"([^"]+)"', profile_type.group("body")))
    frontend_vrm = tuple(re.findall(r'"(vrm3d\.[^"]+)"', vrm_actions.group("body")))
    frontend_pet = tuple(
        f"desktop_pet.{cue}" for cue in re.findall(r'"([^"]+)"', pet_cues.group("body"))
    )

    assert frontend_profiles == (
        "off",
        "live2d.hiyori",
        "live2d.none",
        "vrm3d.standard",
        "vrm3d.none",
        "desktop_pet.codex_v2",
        "desktop_pet.none",
    )
    assert set(frontend_profiles) == set(AI_AVATAR_ACTIONS_BY_PROFILE)
    assert '"live2d.hiyori": NO_ACTIONS' in prompt_contract
    assert '"live2d.none": NO_ACTIONS' in prompt_contract
    assert len(frontend_vrm) == 5
    assert len(frontend_pet) == 20
    assert AI_AVATAR_ACTIONS_BY_PROFILE["live2d.hiyori"] == ()
    assert AI_AVATAR_ACTIONS_BY_PROFILE["vrm3d.standard"] == frontend_vrm
    assert AI_AVATAR_ACTIONS_BY_PROFILE["desktop_pet.codex_v2"] == frontend_pet
    assert AI_AVATAR_ACTIONS_BY_PROFILE["off"] == ()
    assert AI_AVATAR_ACTIONS_BY_PROFILE["live2d.none"] == ()
    assert AI_AVATAR_ACTIONS_BY_PROFILE["vrm3d.none"] == ()
    assert AI_AVATAR_ACTIONS_BY_PROFILE["desktop_pet.none"] == ()
