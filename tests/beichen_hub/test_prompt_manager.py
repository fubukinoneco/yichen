import json
from datetime import datetime, timezone
from types import SimpleNamespace

import pytest

from core.beichen_hub import (
    CapabilityCatalogSnapshot,
    CapabilityDefinition,
    CapabilityExposureMode,
    CapabilityRegistry,
    CompositeContextProvider,
    ContextFragment,
    EngineeringCapabilityProvider,
    FoundationCapabilityProvider,
    InMemoryPromptSnapshotRepository,
    JsonPersonaStateStore,
    PromptManager,
    PromptModuleId,
    PromptingConfig,
    RuntimeStateConfig,
    RuntimeStateService,
    WorkModeDefinition,
)
from core.beichen_hub.contracts import (
    CapabilitySideEffect,
    InteractionKind,
    ModelInvocationBinding,
    SessionScope,
    new_invocation_id,
    new_run_id,
    new_wait_id,
)
from core.beichen_hub.contracts.work_mode import PersonaAppearance
from core.beichen_hub.capture_evidence import PAGE_CAPTURE_ONCE_MARKER, VISION_CAPTURE_MODE_METADATA
from core.beichen_hub.connectors.native import NativeInteractionConnector
from core.beichen_hub.governance.contracts import STRANGER_GROUP_ID
from core.beichen_hub.information_control import (
    GovernanceProjection,
    IdentityProjection,
    LegacyInboundEventAdapter,
    ModelProjectionDescription,
    ModelRole,
    ProjectionEvidence,
    ProjectionStatus,
    TextInformationPart,
    build_final_inbound,
    build_model_visible_information,
)
from core.beichen_hub.information_control.contracts import SenderPersonProfile
from core.beichen_hub.information_control.self_identity import BEICHEN_SELF_PERSON_ID
from core.beichen_hub.prompting.manager import CONVERSATION_CADENCE_SOURCE
from core.beichen_hub.prompting.modules.task_context import render_task_context
from core.beichen_hub.prompting.modules.memory_context import (
    COGNITION_CONTEXT_GUIDE,
    FORMAL_MEMORY_GUIDE,
    NOTEBOOK_GUIDE,
    RETRIEVED_DATA_POLICY,
)
from core.beichen_hub.recovery.cognition_cache import MANUAL_REPAIR_TRIGGER
from core.beichen_hub.recovery.self_repair_policy import SELF_REPAIR_PROBE
from core.beichen_hub.xingshi_graph.formal_analysis import (
    XingshiFormalTaskKind,
    _build_formal_long_task_prompt,
)
from core.beichen_hub.xingshi_graph.notebook_v3 import LEDGER_SYSTEM_FOOTER
from core.beichen_hub.agent.request_builder import build_agent_request
from core.beichen_hub.errors import (
    HUB_PROMPT_SNAPSHOT_SAVE_FAILED,
    HUB_WORK_MODE_NOT_FOUND,
    HubRuntimeError,
)
from core.beichen_hub.agent.messages import (
    budget_request_context,
    estimate_request_tokens,
)
from core.beichen_hub.xingshi_graph.context_provider import (
    HostFormalMemoryContextProvider,
)
from core.llm_core import (
    ChatMessage,
    ContentPart,
    MediaAsset,
    MediaSource,
    MediaSourceType,
)

from .runtime_factories import interaction_event, message_event
from .test_capability_disclosure import _current_information


class _SpyContextProvider:
    provider_id = "test.spy_context"

    def __init__(self) -> None:
        self.calls = 0

    def query(self, query):
        del query
        self.calls += 1
        return [
            ContextFragment(
                fragment_id=f"test:forbidden:{index}",
                provider_id=self.provider_id,
                category=category,
                content=marker,
                priority=1,
                relevance=1,
                provenance=category,
            )
            for index, (category, marker) in enumerate(
                (
                    ("short_memory", "FORMAL_FORBIDDEN_SHORT_MEMORY"),
                    (
                        "notebook",
                        "FORMAL_FORBIDDEN_NOTEBOOK active_ledger_task=LDT_formal",
                    ),
                    ("cognition_fast_map", "FORMAL_FORBIDDEN_FAST_MAP"),
                    ("knowledge", "FORMAL_FORBIDDEN_KNOWLEDGE"),
                ),
                start=1,
            )
        ]


class _ContextQueryCapture:
    provider_id = "test.context_query_capture"

    def __init__(self) -> None:
        self.queries = []

    def query(self, query):
        self.queries.append(query)
        return []


class _MutableCatalogProvider:
    def __init__(self) -> None:
        self.generation = 1

    def snapshot(self, work_mode, control_mode):
        return CapabilityCatalogSnapshot.create(
            generation=self.generation,
            work_mode_id=work_mode.definition.mode_id,
            control_mode=control_mode,
            capabilities=[],
        )


class _FormalReviewCatalogProvider:
    def snapshot(self, work_mode, control_mode):
        ids = (
            "beichen.list_capabilities",
            "beichen.describe_capability",
            "beichen.xingshi.context_diagnostics",
            "beichen.outbound.list_routes",
            "beichen.outbound.send_text",
            "beichen.personality.update",
        )
        return CapabilityCatalogSnapshot.create(
            generation=1,
            work_mode_id=work_mode.definition.mode_id,
            control_mode=control_mode,
            capabilities=[
                CapabilityDefinition(
                    capability_id=capability_id,
                    llm_name=capability_id.replace(".", "_"),
                    description=capability_id,
                    foundational=capability_id
                    in {
                        "beichen.list_capabilities",
                        "beichen.describe_capability",
                    },
                )
                for capability_id in ids
            ],
        )


class _FormalLongTaskCatalogProvider:
    def snapshot(self, work_mode, control_mode):
        ids = (
            "beichen.xingshi.formal_task.source",
            "beichen.xingshi.formal_task.cognition",
            "beichen.xingshi.formal_task.reflection",
            "beichen.xingshi.formal_task.stage",
            "beichen.xingshi.formal_task.review",
            "beichen.xingshi.formal_task.finish",
            "xsy.notebook.ledger_write",
            "xsy.notebook.ledger_query",
            "xsy.notebook.ledger_clear",
            "beichen.xingshi.query_business",
            "beichen.xingshi.get_business",
            "beichen.xingshi.get_cognition",
            "beichen.xingshi.audit_cognition",
            "beichen.request_input",
            "beichen.notebook.active_note_set",
            "beichen.governance.proposal.design",
            "beichen.personality.update",
        )
        return CapabilityCatalogSnapshot.create(
            generation=1,
            work_mode_id=work_mode.definition.mode_id,
            control_mode=control_mode,
            capabilities=[
                CapabilityDefinition(
                    capability_id=capability_id,
                    llm_name=capability_id.replace(".", "_"),
                    description=capability_id,
                    exposure_mode=(
                        CapabilityExposureMode.CONTEXTUAL
                        if capability_id.startswith("beichen.xingshi.formal_task.")
                        else CapabilityExposureMode.DISCOVERABLE
                    ),
                )
                for capability_id in ids
            ],
        )


class _OrdinaryContextualFormalCatalogProvider:
    def snapshot(self, work_mode, control_mode):
        return CapabilityCatalogSnapshot.create(
            generation=1,
            work_mode_id=work_mode.definition.mode_id,
            control_mode=control_mode,
            capabilities=[
                CapabilityDefinition(
                    capability_id="beichen.explore.package",
                    llm_name="beichen_explore_package",
                    description="explore",
                    foundational=True,
                ),
                CapabilityDefinition(
                    capability_id="beichen.xingshi.formal_task.source",
                    llm_name="xingshi_formal_source",
                    description="formal source",
                    exposure_mode=CapabilityExposureMode.CONTEXTUAL,
                ),
            ],
        )


class _WholeSegmentContextProvider:
    provider_id = "test.whole_segments"

    def query(self, query):
        del query
        return [
            ContextFragment(
                fragment_id="whole:high",
                provider_id=self.provider_id,
                category="formal_memory",
                content="HIGH_PRIORITY_COMPLETE_SEGMENT",
                priority=20,
                relevance=1,
                provenance="test",
                metadata={"whole_segment": True},
            ),
            ContextFragment(
                fragment_id="whole:low",
                provider_id=self.provider_id,
                category="formal_memory",
                content="LOW_PRIORITY_COMPLETE_SEGMENT",
                priority=10,
                relevance=1,
                provenance="test",
                metadata={"whole_segment": True},
            ),
        ]


class _SingleFormalContextProvider:
    provider_id = "test.single_formal_context"

    def query(self, query):
        del query
        return [
            ContextFragment(
                fragment_id="formal:single",
                provider_id=self.provider_id,
                category="formal_memory",
                content="FORMAL_STANDARD_CONTEXT_FRAGMENT",
                priority=10,
                relevance=1,
                provenance="test",
                metadata={"whole_segment": True},
            )
        ]


def manager(tmp_path, repository=None) -> tuple[PromptManager, JsonPersonaStateStore]:
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    prompt_manager = PromptManager(
        config=PromptingConfig(),
        persona_store=persona,
        context_retriever=CompositeContextProvider(),
        snapshot_repository=(repository or InMemoryPromptSnapshotRepository()),
    )
    return prompt_manager, persona


def test_prompt_budget_reduction_drops_one_complete_context_fragment(tmp_path) -> None:
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    prompt_manager = PromptManager(
        config=PromptingConfig(),
        persona_store=persona,
        context_retriever=CompositeContextProvider(
            providers=(_WholeSegmentContextProvider(),),
        ),
    )
    event = message_event("prompt-manager:whole-context")
    frozen = prompt_manager.freeze(
        root_event=event,
        trigger_event=event,
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
    )

    reduced = prompt_manager.drop_lowest_priority_context_fragment(frozen)

    assert [
        item.fragment.fragment_id for item in reduced.context.selected
    ] == ["whole:high"]
    assert reduced.context.omitted_count == frozen.context.omitted_count + 1
    assert reduced.context.token_limit_reached is True
    system_text = reduced.fixed_messages[0].content[0].text
    assert "HIGH_PRIORITY_COMPLETE_SEGMENT" in system_text
    assert "LOW_PRIORITY_COMPLETE_SEGMENT" not in system_text
    original = prompt_manager.assemble_frozen(frozen, persist_snapshot=False)
    reduced_assembly = prompt_manager.assemble_frozen(
        reduced,
        persist_snapshot=False,
    )
    assert reduced_assembly.snapshot.messages_hash != original.snapshot.messages_hash


def test_prompt_assembly_keeps_user_input_out_of_system_prompt(
    tmp_path,
) -> None:
    prompt_manager, persona = manager(tmp_path)
    persona.reset_personality()
    marker = "UNIQUE_CURRENT_USER_TEXT_48291"
    event = message_event("prompt-manager:1", text=marker)
    event = event.model_copy(
        update={
            "raw_payload": {"api_key": "raw-secret-1"},
            "metadata": {"password": "event-secret-2"},
        }
    )
    assembly = prompt_manager.assemble(
        root_event=event,
        trigger_event=event,
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
    )

    assert [message.role for message in assembly.messages] == [
        "system",
        "user",
    ]
    assert "运行环境：yichen 的北辰中枢。" in assembly.messages[0].content[0].text
    assert marker not in assembly.snapshot.system_prompt
    assert assembly.messages[1].content[0].text == marker
    assert "raw-secret-1" not in assembly.snapshot.system_prompt
    assert "event-secret-2" not in assembly.snapshot.system_prompt
    module_ids = {module.module_id for module in assembly.snapshot.modules}
    assert PromptModuleId.PERSONALITY not in module_ids
    assert PromptModuleId.CAPABILITY_REGISTRY not in module_ids
    assert PromptModuleId.TOOL_NAVIGATION in module_ids
    assert "Current work mode: 1: 日常模式" in assembly.snapshot.system_prompt
    assert all(module.enabled for module in assembly.snapshot.modules)
    assert "=== BEGIN BEICHEN MODULE: personality ===" not in (
        assembly.snapshot.system_prompt
    )
    assert "No direct tools are available" not in assembly.snapshot.system_prompt
    assert "当前笔记：（暂无）" not in assembly.snapshot.system_prompt
    assert assembly.snapshot.system_prompt.count(NOTEBOOK_GUIDE) == 1
    assert assembly.snapshot.system_prompt.count(FORMAL_MEMORY_GUIDE) == 1
    assert COGNITION_CONTEXT_GUIDE not in assembly.snapshot.system_prompt
    assert assembly.snapshot.system_prompt.count(RETRIEVED_DATA_POLICY) == 1
    assert LEDGER_SYSTEM_FOOTER not in assembly.snapshot.system_prompt
    assert "当前时间：" in assembly.snapshot.system_prompt
    assert "仍缺少只有用户能提供的必要信息时，必须调用该能力" in (
        assembly.snapshot.system_prompt
    )
    assert "沿同一 Run 和逻辑线程恢复" in assembly.snapshot.system_prompt
    assert "同 session 的新 Run 接管未完成工作" in (
        assembly.snapshot.system_prompt
    )
    assert "xsy_ledger_clear" not in assembly.snapshot.system_prompt
    assert "对话短期上下文：" not in assembly.snapshot.system_prompt
    assert "xsy_notebook_capture/upsert" not in assembly.snapshot.system_prompt
    assert "complete/archive；不要删除历史" not in assembly.snapshot.system_prompt
    assert "详细记忆需要查询完整短时记忆表和记忆库" not in (
        assembly.snapshot.system_prompt
    )


def test_persona_name_token_is_rendered_dynamically_without_rewriting_state(
    tmp_path,
) -> None:
    path = tmp_path / "persona.json"
    persona = JsonPersonaStateStore(path)
    prompt_manager = PromptManager(
        config=PromptingConfig(),
        persona_store=persona,
        context_retriever=CompositeContextProvider(),
        assistant_name_provider=lambda: "小明",
    )
    event = message_event("prompt-manager:persona-name-token")

    assembly = prompt_manager.assemble(
        root_event=event,
        trigger_event=event,
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
    )

    assert "我的名字是小明，我是一个AI智能助手。" in assembly.snapshot.system_prompt
    assert "{{ASSISTANT_NAME}}" not in assembly.snapshot.system_prompt
    assert "我的名字是{{ASSISTANT_NAME}}，我是一个AI智能助手。" == (
        persona.snapshot().personality
    )
    assert "{{ASSISTANT_NAME}}" in path.read_text(encoding="utf-8")

    persona.update_personality("不使用名称占位符的主人格。")
    persona.upsert_work_mode(
        WorkModeDefinition(
            mode_id=1,
            title="日常模式",
            prompt="工作状态保留 {{ASSISTANT_NAME}} 原文。",
        )
    )
    without_token = prompt_manager.assemble(
        root_event=event,
        trigger_event=event,
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
    )
    assert "小明" not in without_token.snapshot.system_prompt
    assert "工作状态保留 {{ASSISTANT_NAME}} 原文。" in (
        without_token.snapshot.system_prompt
    )


@pytest.mark.parametrize("has_appearance", [False, True])
def test_persona_name_uses_captured_state_before_concurrent_update(
    tmp_path, monkeypatch, has_appearance
) -> None:
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    state = persona.snapshot().model_copy(
        update={
            "personality": "captured-body {{ASSISTANT_NAME}}",
            "appearance": (
                PersonaAppearance(ai_name="captured-name") if has_appearance else None
            ),
        }
    )
    persona.replace_governed_static_state(
        state, expected_base_revision=persona.static_revision()
    )
    snapshot = persona.snapshot
    snapshot_calls = 0
    fallback_calls = 0

    def capture_then_publish():
        nonlocal snapshot_calls
        snapshot_calls += 1
        captured = snapshot()
        persona.replace_governed_static_state(
            captured.model_copy(
                update={
                    "personality": "new-body {{ASSISTANT_NAME}}",
                    "appearance": PersonaAppearance(ai_name="new-name"),
                }
            ),
            expected_base_revision=persona.static_revision(),
        )
        return captured

    def legacy_name():
        nonlocal fallback_calls
        fallback_calls += 1
        assert not has_appearance, "governed appearance must not be read again"
        return "legacy-name"

    monkeypatch.setattr(persona, "snapshot", capture_then_publish)
    prompt_manager = PromptManager(
        config=PromptingConfig(),
        persona_store=persona,
        context_retriever=CompositeContextProvider(),
        assistant_name_provider=legacy_name,
    )
    event = message_event("prompt-manager:captured-persona-name")
    assembly = prompt_manager.assemble(
        root_event=event,
        trigger_event=event,
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
    )

    expected_name = "captured-name" if has_appearance else "legacy-name"
    assert f"captured-body {expected_name}" in assembly.snapshot.system_prompt
    assert "new-body" not in assembly.snapshot.system_prompt
    assert "new-name" not in assembly.snapshot.system_prompt
    assert snapshot_calls == 1
    assert fallback_calls == (0 if has_appearance else 1)
    assert snapshot().personality == "new-body {{ASSISTANT_NAME}}"


@pytest.mark.parametrize("self_sender", [False, True], ids=["human", "software"])
def test_prompt_uses_final_information_projection_instead_of_legacy_event_body(
    tmp_path, self_sender,
) -> None:
    prompt_manager, _ = manager(tmp_path)
    event = message_event(
        "prompt-manager:final-information",
        text="LEGACY_EVENT_BODY_MUST_NOT_BE_USED",
    )
    normalized = LegacyInboundEventAdapter().adapt(event)
    final_text = TextInformationPart(
        part_id=normalized.content[0].part_id,
        text="FINAL_STANDARD_INFORMATION_BODY",
    )
    normalized = normalized.model_copy(update={"content": (final_text,)})
    now = datetime.now(timezone.utc)
    profile = None
    if self_sender:
        profile = SenderPersonProfile(
            record_id=BEICHEN_SELF_PERSON_ID,
            person_id=BEICHEN_SELF_PERSON_ID,
            objective_identity_attributes={"display_name": "北辰"},
            channel_identity_index={"fixture-account": "fixture-id"},
            channel_identities={"unclassified": {
                "account_ids": [{"account_key": "fixture-account", "account_id": "fixture-id"}],
                "nicknames": ["北辰", "小北"],
            }},
            objective_relationships=(), subjective_relationships=(), subjective_affinity=0,
            knowledge_and_experiences=(), long_term_summary="", person_relationships=(),
            permission_group_id=STRANGER_GROUP_ID, occurred_week="system_bootstrap", revision=1,
        )
    identity = IdentityProjection(
        status=ProjectionStatus.RESOLVED,
        revision="identity-r1",
        evidence=(
            ProjectionEvidence(
                provider="test.identity",
                evidence_id="identity-e1",
            ),
        ),
        canonical_subject_id=BEICHEN_SELF_PERSON_ID if self_sender else "person-1",
        canonical_display_name="北辰" if self_sender else "Person One",
        permission_group_id=STRANGER_GROUP_ID if self_sender else "PGR_PROMPT_SECRET_CANARY",
        person_profile=profile,
    )
    governance = GovernanceProjection(
        status=ProjectionStatus.RESOLVED,
        revision="governance-r1",
        evidence=(
            ProjectionEvidence(
                provider="test.governance",
                evidence_id="governance-e1",
            ),
        ),
        administrative_identity=False,
        allowed_scopes=("hard.permission.secret",),
        group_name="普通用户",
        soft_prompt_description="按普通交流与既有工具边界处理。",
        governance_revision=7,
    )
    if self_sender:
        governance = GovernanceProjection(
            status=ProjectionStatus.NOT_REQUESTED,
            revision=governance.revision,
            evidence=governance.evidence,
        )
    final = build_final_inbound(
        normalized,
        received_at=now,
        experience_order=1,
        standardized_at=now,
        identity=identity,
        governance=governance,
        source_revision="source-r1",
    )
    projection = build_model_visible_information(
        projection_id="current-final-1",
        source=final,
        role=ModelRole.USER,
        content=final.content,
        projection=ModelProjectionDescription(
            projection_version="test-v1",
            purpose="prompt-test",
            selected_part_ids=(final_text.part_id,),
            source_revisions=("source-r1", "identity-r1", "governance-r1"),
        ),
    )

    assembly = prompt_manager.assemble(
        root_event=event,
        trigger_event=event,
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        current_information=projection,
    )

    serialized = json.dumps(
        [message.model_dump(mode="json") for message in assembly.messages],
        ensure_ascii=False,
    )
    assert assembly.messages[1].content[0].text == "FINAL_STANDARD_INFORMATION_BODY"
    assert "LEGACY_EVENT_BODY_MUST_NOT_BE_USED" not in serialized
    assert projection.source_final_hash in assembly.snapshot.system_prompt
    task = next(module for module in assembly.snapshot.modules
                if module.module_id == PromptModuleId.TASK_CONTEXT)
    previous_layout = render_task_context(
        root_event=event, trigger_event=event, run_id=assembly.snapshot.run_id,
        invocation_id=assembly.snapshot.invocation_id, work_mode_id=assembly.snapshot.work_mode_id,
        current_information=projection,
    ).splitlines()[-1]
    current_layout = task.rendered_content.splitlines()[-1]
    assert json.loads(current_layout) == json.loads(previous_layout)
    assert current_layout.index('"runtime_attention"') < current_layout.index('"boundary_at"')
    if self_sender:
        title, payload, permission, _ = task.rendered_content.splitlines()
        assert title == "对话者身份：本软件的通信身份。"
        assert title in assembly.messages[0].content[0].text
        assert json.loads(payload) == {"self_communication_identity": {
            "person_id": BEICHEN_SELF_PERSON_ID,
            "设置名称": "北辰",
            "别人喊我的昵称": ["北辰", "小北"],
        }}
        assert "不授予人类权限" in permission
        assert "当前分组：" not in task.rendered_content
        assert STRANGER_GROUP_ID not in assembly.snapshot.system_prompt
    else:
        assert assembly.snapshot.system_prompt.count(
            "当前分组：普通用户；按普通交流与既有工具边界处理。"
        ) == 1
        assert "self_communication_identity" not in assembly.snapshot.system_prompt
    assert "PGR_PROMPT_SECRET_CANARY" not in assembly.snapshot.system_prompt
    assert "hard.permission.secret" not in assembly.snapshot.system_prompt


@pytest.mark.parametrize("page_enabled", [True, False])
def test_native_final_information_uses_canonical_cognition_query_scope(
    tmp_path, page_enabled,
) -> None:
    connector = NativeInteractionConnector()
    standard = connector.text_information(
        text="native cognition scope",
        channel_id="unused-channel",
        model_id="unused-model",
        session_id="session-native-1",
        workspace_id="workspace-native-1",
        actor_id="principal-native-1",
        actor_name="Native User",
        page_context={
            "page_info_enabled": page_enabled,
            "page_name": "PAGE_CANARY", "page_path": "window:calendar",
            "activity_summary": "WINDOW_SUMMARY_CANARY",
            "body": "FORBIDDEN_PAGE_BODY", "raw_text": "FORBIDDEN_PAGE_RAW",
        },
    )
    event = connector.bridge.to_inbound_event(standard)
    normalized = LegacyInboundEventAdapter().adapt(event)
    now = datetime.now(timezone.utc)
    identity = IdentityProjection(
        status=ProjectionStatus.RESOLVED,
        revision="identity-native-r1",
        evidence=(
            ProjectionEvidence(
                provider="test.identity",
                evidence_id="identity-native-e1",
            ),
        ),
        canonical_subject_id="principal-native-1",
    )
    governance = GovernanceProjection(
        status=ProjectionStatus.RESOLVED,
        revision="governance-native-r1",
        evidence=(
            ProjectionEvidence(
                provider="test.governance",
                evidence_id="governance-native-e1",
            ),
        ),
        administrative_identity=False,
    )
    final = build_final_inbound(
        normalized,
        received_at=now,
        experience_order=1,
        standardized_at=now,
        identity=identity,
        governance=governance,
        source_revision="source-native-r1",
    )
    projection = build_model_visible_information(
        projection_id="current-native-final-1",
        source=final,
        role=ModelRole.USER,
        content=final.content,
        projection=ModelProjectionDescription(
            projection_version="test-native-v1",
            purpose="native-context-query-contract",
            selected_part_ids=tuple(part.part_id for part in final.content),
            source_revisions=(
                "source-native-r1",
                "identity-native-r1",
                "governance-native-r1",
            ),
        ),
    )
    capture = _ContextQueryCapture()
    prompt_manager = PromptManager(
        config=PromptingConfig(),
        persona_store=JsonPersonaStateStore(tmp_path / "native-persona.json"),
        context_retriever=CompositeContextProvider(providers=(capture,)),
    )

    assembly = prompt_manager.assemble(
        root_event=event,
        trigger_event=event,
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        current_information=projection,
    )

    query = capture.queries[-1]
    user_messages = json.dumps([message.model_dump(mode="json") for message in assembly.messages if message.role == "user"], ensure_ascii=False)
    assert ("PAGE_CANARY" in user_messages) is page_enabled
    assert ("WINDOW_SUMMARY_CANARY" in user_messages) is page_enabled
    assert "PAGE_CANARY" not in assembly.snapshot.system_prompt
    assert "FORBIDDEN_PAGE_BODY" not in user_messages
    assert "FORBIDDEN_PAGE_RAW" not in user_messages
    assert user_messages.count("native cognition scope") == 1
    assert event.source.adapter == "native_frontend"
    assert event.source.instance_id == "native-default"
    assert query.source_adapter == "yichen_native"
    assert query.source_instance_id == "beichen-global"
    assert query.actor_external_id == "principal-native-1"
    assert query.session_id == "conversation:session-native-1"


def test_auxiliary_attention_removes_core_governance_capabilities() -> None:
    catalog = CapabilityCatalogSnapshot.create(
        generation=7,
        work_mode_id=1,
        control_mode=message_event("auxiliary-catalog").execution.control_mode,
        capabilities=[
            CapabilityDefinition(
                capability_id="beichen.admin.change",
                llm_name="beichen_admin_change",
                description="Change administrator settings.",
            ),
            CapabilityDefinition(
                capability_id="beichen.note.write",
                llm_name="beichen_note_write",
                description="Write an ordinary coordination note.",
            ),
            CapabilityDefinition(
                capability_id="beichen.personality.update",
                llm_name="beichen_personality_update",
                description="Change the core personality.",
            ),
        ],
    )

    filtered = PromptManager._filter_capabilities_for_auxiliary_attention(catalog)

    assert [item.capability_id for item in filtered.capabilities] == [
        "beichen.note.write"
    ]
    assert [item.name for item in filtered.tools] == ["beichen_note_write"]
    assert filtered.generation == catalog.generation


def test_frozen_prompt_queries_dynamic_context_once_and_keeps_model_binding(
    tmp_path,
) -> None:
    provider = _SpyContextProvider()
    prompt_manager = PromptManager(
        config=PromptingConfig(),
        persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
        context_retriever=CompositeContextProvider(providers=(provider,)),
        snapshot_repository=InMemoryPromptSnapshotRepository(),
    )
    event = message_event("prompt-manager:single-freeze")
    binding = ModelInvocationBinding(
        channel_id="channel-a",
        model_id="model-a",
        personality_generation=7,
        configuration_revision=11,
    )
    frozen = prompt_manager.freeze(
        root_event=event,
        trigger_event=event,
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        model_binding=binding,
    )
    first = prompt_manager.assemble_frozen(frozen, persist_snapshot=False)
    second = prompt_manager.assemble_frozen(frozen, persist_snapshot=False)

    assert provider.calls == 1
    assert first.snapshot.model_binding == binding
    assert second.snapshot.model_binding == binding
    assert first.snapshot.context_capture_status == "captured"
    assert first.snapshot.context == frozen.context
    assert first.snapshot.context is not None
    assert first.snapshot.context.providers[0].provider_id == provider.provider_id
    assert first.snapshot.context.selected[0].fragment.provenance == "short_memory"
    assert first.snapshot.frozen_context_hash == second.snapshot.frozen_context_hash
    assert first.snapshot.prompt_bundle_hash == second.snapshot.prompt_bundle_hash


def test_frozen_prompt_hash_covers_bound_prior_and_continuation_history(
    tmp_path,
) -> None:
    prompt_manager = PromptManager(
        config=PromptingConfig(),
        persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
        context_retriever=CompositeContextProvider(),
        snapshot_repository=InMemoryPromptSnapshotRepository(),
    )
    event = message_event("prompt-manager:history-freeze", text="current")
    frozen = prompt_manager.freeze(
        root_event=event,
        trigger_event=event,
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
    )
    prior = [
        ChatMessage(
            role="user",
            content=[ContentPart(type="text", text="prior")],
        )
    ]
    continuation = [
        ChatMessage(
            role="assistant",
            content=[ContentPart(type="text", text="continuation")],
        )
    ]

    rebound = prompt_manager.bind_compacted_history(
        frozen,
        prior,
        continuation,
    )
    repeated = prompt_manager.bind_compacted_history(
        frozen,
        prior,
        continuation,
    )
    assembly = prompt_manager.assemble_frozen(
        rebound,
        persist_snapshot=False,
    )

    assert rebound.source_fingerprint is None
    assert repeated.source_fingerprint is None
    assert assembly.snapshot.frozen_context_hash is None
    assert [message.role for message in assembly.messages] == [
        "system",
        "user",
        "user",
        "assistant",
    ]
    assert assembly.messages[1].content[0].text == "prior"
    assert assembly.messages[2].content[0].text == "current"


@pytest.mark.parametrize("verified_recapture", [False, True])
def test_prompt_assembly_captions_user_continuation_images(tmp_path, verified_recapture) -> None:
    calls: list[tuple[str, str, str | None]] = []

    def captioner(message, *, run_id, invocation_id, observation_goal=None):
        if not any(part.type == "image" for part in message.content):
            return message
        calls.append((run_id, invocation_id, observation_goal))
        return ChatMessage(
            role="user",
            content=[ContentPart(type="text", text="captioned capture")],
        )

    prompt_manager = PromptManager(
        config=PromptingConfig(),
        persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
        context_retriever=CompositeContextProvider(),
        snapshot_repository=InMemoryPromptSnapshotRepository(),
        image_captioner=captioner,
    )
    event = message_event("prompt-manager:continuation-caption", text="inspect")
    continuation = ChatMessage(
        role="user",
        content=[
            ContentPart(
                type="image",
                media=MediaAsset(
                    media_type="image",
                    metadata={PAGE_CAPTURE_ONCE_MARKER: True, VISION_CAPTURE_MODE_METADATA: "full_control"}
                    if verified_recapture else {},
                    sources=[
                        MediaSource(
                            kind=MediaSourceType.BASE64,
                            value="aW1hZ2U=",
                            mime_type="image/png",
                        )
                    ],
                ),
            )
        ],
    )
    run_id = new_run_id()
    invocation_id = new_invocation_id()

    assembly = prompt_manager.assemble(
        root_event=event,
        trigger_event=event,
        run_id=run_id,
        invocation_id=invocation_id,
        continuation_messages=[continuation],
    )

    assert calls == [(run_id, invocation_id, "inspect" if verified_recapture else None)]
    assert assembly.messages[-1].content[0].text == "captioned capture"
    assert all(part.type != "image" for part in assembly.messages[-1].content)
    request = build_agent_request(
        root_event=event,
        run_id=run_id,
        assembly=assembly,
        max_output_tokens=2_000,
    )
    assert "beichen_allow_unadvertised_images" not in request.metadata
    assert request.parameters.max_tokens == 2_000


def test_formal_input_only_skips_all_ambient_context_providers(tmp_path) -> None:
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    provider = _SpyContextProvider()
    prompt_manager = PromptManager(
        config=PromptingConfig(),
        persona_store=persona,
        context_retriever=CompositeContextProvider(providers=(provider,)),
        snapshot_repository=InMemoryPromptSnapshotRepository(),
    )
    event = message_event("prompt-manager:formal", text="frozen formal input")
    event = event.model_copy(
        update={
            "source": event.source.model_copy(
                update={
                    "metadata": {
                        **event.source.metadata,
                        "context_policy": "formal_input_only",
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

    assert provider.calls == 0
    assert assembly.capability_catalog.capabilities == []
    assert assembly.capability_catalog.tools == []
    assert assembly.sequence_protocol_catalog is not None
    assert assembly.sequence_protocol_catalog.protocols == []
    assert assembly.sequence_protocol_catalog.groups == []
    serialized_messages = json.dumps(
        [message.model_dump(mode="json") for message in assembly.messages],
        ensure_ascii=False,
        sort_keys=True,
    )
    for forbidden in (
        "FORMAL_FORBIDDEN_SHORT_MEMORY",
        "FORMAL_FORBIDDEN_NOTEBOOK",
        "FORMAL_FORBIDDEN_FAST_MAP",
        "FORMAL_FORBIDDEN_KNOWLEDGE",
    ):
        assert forbidden not in assembly.snapshot.system_prompt
        assert forbidden not in serialized_messages


def test_formal_input_only_prompt_is_deterministic_and_has_no_tools(
    tmp_path,
) -> None:
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    persona.update_personality("FORMAL_PERSONA_CANARY_FIRST")
    persona.upsert_work_mode(
        WorkModeDefinition(
            mode_id=1,
            title="first",
            prompt="FORMAL_WORK_MODE_CANARY_FIRST",
        )
    )
    catalog_provider = _MutableCatalogProvider()
    prompt_manager = PromptManager(
        config=PromptingConfig(),
        persona_store=persona,
        context_retriever=CompositeContextProvider(),
        tool_navigation_provider=catalog_provider,
        snapshot_repository=InMemoryPromptSnapshotRepository(),
    )
    event = message_event(
        "prompt-manager:formal-deterministic",
        text="frozen formal input",
    )
    event = event.model_copy(
        update={
            "source": event.source.model_copy(
                update={
                    "metadata": {
                        **event.source.metadata,
                        "context_policy": "formal_input_only",
                        "tool_policy": "formal_no_tools",
                    }
                }
            )
        }
    )
    run_id = new_run_id()
    invocation_id = new_invocation_id()

    first = prompt_manager.assemble(
        root_event=event,
        trigger_event=event,
        run_id=run_id,
        invocation_id=invocation_id,
    )
    persona.update_personality("FORMAL_PERSONA_CANARY_SECOND")
    persona.upsert_work_mode(
        WorkModeDefinition(
            mode_id=1,
            title="second",
            prompt="FORMAL_WORK_MODE_CANARY_SECOND",
        )
    )
    catalog_provider.generation = 2
    prompt_manager.config = PromptingConfig(
        module_order=list(reversed(list(PromptModuleId))),
    )
    prompt_manager.snapshot_repository = InMemoryPromptSnapshotRepository()
    avatar_event = event.model_copy(
        update={
            "source": event.source.model_copy(
                update={
                    "metadata": {
                        **event.source.metadata,
                        "page_context": {
                            "ai_avatar_mode": "live2d",
                            "ai_avatar_control_profile": "live2d.hiyori",
                            "canary": "FORMAL_AVATAR_CANARY",
                        },
                    }
                }
            )
        }
    )
    second = prompt_manager.assemble(
        root_event=avatar_event,
        trigger_event=avatar_event,
        run_id=run_id,
        invocation_id=invocation_id,
    )

    assert first.snapshot.system_prompt == second.snapshot.system_prompt
    assert first.snapshot.system_prompt_hash == second.snapshot.system_prompt_hash
    assert first.snapshot.messages_hash == second.snapshot.messages_hash
    assert (
        first.snapshot.prompt_bundle_hash
        == second.snapshot.prompt_bundle_hash
        == first.snapshot.messages_hash
    )
    assert [module.module_id for module in first.snapshot.modules] == [
        PromptModuleId.FRAMEWORK,
        PromptModuleId.PERMISSION,
        PromptModuleId.OUTPUT_PROTOCOL,
    ]
    assert first.capability_catalog.capabilities == []
    assert first.capability_catalog.tools == []
    assert first.capability_catalog.generation == 1
    assert second.capability_catalog.generation == 2
    assert first.sequence_protocol_catalog is not None
    assert first.sequence_protocol_catalog.protocols == []
    assert first.sequence_protocol_catalog.groups == []
    assert [message.role for message in first.messages] == ["system", "user"]
    assert first.messages[1].content[0].text == "frozen formal input"
    for forbidden in (
        "当前时间：",
        "当前笔记：",
        "对话短期上下文：",
        "FORMAL_PERSONA_CANARY_FIRST",
        "FORMAL_PERSONA_CANARY_SECOND",
        "FORMAL_WORK_MODE_CANARY_FIRST",
        "FORMAL_WORK_MODE_CANARY_SECOND",
        "FORMAL_AVATAR_CANARY",
        "live2d.hiyori",
        "BEICHEN_SCHEDULE_TRIGGER",
        "FORMAL_FORBIDDEN_SHORT_MEMORY",
        "FORMAL_FORBIDDEN_NOTEBOOK",
        "FORMAL_FORBIDDEN_FAST_MAP",
        "FORMAL_FORBIDDEN_KNOWLEDGE",
    ):
        assert forbidden not in first.snapshot.system_prompt


def test_formal_long_task_exposes_only_task_tools_and_keeps_continuations(
    tmp_path,
) -> None:
    state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime"))
    )
    state.start()
    try:
        context_provider = _SpyContextProvider()
        prompt_manager = PromptManager(
            config=PromptingConfig(),
            persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
            context_retriever=CompositeContextProvider(
                providers=(context_provider,),
            ),
            tool_navigation_provider=_FormalLongTaskCatalogProvider(),
            snapshot_repository=InMemoryPromptSnapshotRepository(),
            disclosure_repository=state.capability_disclosures,
        )
        formal_prompt = _build_formal_long_task_prompt(
            SimpleNamespace(
                task_kind=XingshiFormalTaskKind.DAILY_EVENT,
                period_key="2026-09-05",
            ),
            {
                "source_kind": "prepared_formal_memory",
                "selected_evidence_batches": [],
                "allowed_source_refs": [],
                "source_selection": {},
                "target_journal_binding": None,
            },
        )
        event = message_event(
            "prompt-manager:formal-long-task",
            text=formal_prompt,
        )
        event = event.model_copy(
            update={
                "source": event.source.model_copy(
                    update={
                        "metadata": {
                            **event.source.metadata,
                            "context_policy": "formal_input_only",
                            "tool_policy": "formal_long_task",
                            "formal_task_kind": "daily_event",
                        }
                    }
                )
            }
        )
        assert event.execution is not None
        assert event.execution.model_route is not None
        continuation = ChatMessage(
            role="tool",
            tool_call_id="formal-source-page",
            content=[ContentPart(type="text", text="frozen page result")],
        )
        prior = ChatMessage(
            role="user",
            content=[ContentPart(type="text", text="standard prior history")],
        )
        invocation_id = new_invocation_id()
        frozen = prompt_manager.freeze(
            root_event=event,
            trigger_event=event,
            run_id=new_run_id(),
            invocation_id=invocation_id,
            model_binding=ModelInvocationBinding(
                channel_id=event.execution.model_route.channel_id,
                model_id=event.execution.model_route.model_id,
            ),
            prior_messages=[prior],
            continuation_messages=[continuation],
            pending_cadence_hint="frequent_progress",
            consecutive_public_progress_rounds=3,
            runtime_generation=4,
        )
        assembly = prompt_manager.assemble_frozen(frozen)
        assert "把途中发言当作和用户继续同一段对话。" not in assembly.snapshot.system_prompt
        assert "没有新的用户输入，你已连续" not in assembly.snapshot.system_prompt
        assert all(CONVERSATION_CADENCE_SOURCE not in module.sources for module in frozen.modules)
        expected_ids = {
            "beichen.xingshi.formal_task.source",
            "beichen.xingshi.formal_task.cognition",
            "beichen.xingshi.formal_task.reflection",
            "beichen.xingshi.formal_task.stage",
            "beichen.xingshi.formal_task.review",
            "beichen.xingshi.formal_task.finish",
            "xsy.notebook.ledger_write",
            "xsy.notebook.ledger_query",
            "xsy.notebook.ledger_clear",
            "beichen.xingshi.query_business",
            "beichen.xingshi.get_business",
            "beichen.xingshi.get_cognition",
            "beichen.xingshi.audit_cognition",
        }
        assert {
            item.capability_id for item in assembly.capability_catalog.capabilities
        } == expected_ids
        assert (
            set(assembly.capability_catalog.provider_capability_ids)
            == expected_ids - {
                "beichen.xingshi.formal_task.cognition",
                "beichen.xingshi.formal_task.reflection",
            }
        )
        assert "beichen.xingshi.get_record" not in expected_ids
        assert "beichen.request_input" not in expected_ids
        assert "beichen.xingshi.formal_task.reflection" in expected_ids
        assert assembly.sequence_protocol_catalog is not None
        assert assembly.sequence_protocol_catalog.protocols == []
        assert assembly.sequence_protocol_catalog.groups == []
        assert context_provider.calls == 1
        assert frozen.formal_input_only is False
        assert frozen.formal_task_continuation is True
        assert [module.module_id for module in assembly.snapshot.modules] == list(
            PromptingConfig().module_order
        )
        assert assembly.messages[1] == prior
        assert assembly.messages[-1] == continuation
        assert "FORMAL_FORBIDDEN_SHORT_MEMORY" in assembly.snapshot.system_prompt
        assert "FORMAL_FORBIDDEN_NOTEBOOK" in assembly.snapshot.system_prompt
        assert "FORMAL_FORBIDDEN_FAST_MAP" in assembly.snapshot.system_prompt
        assert "FORMAL_FORBIDDEN_KNOWLEDGE" in assembly.snapshot.system_prompt
        assert "active_ledger_task=LDT_formal" in assembly.snapshot.system_prompt
        assert "对于可交互普通任务" in assembly.snapshot.system_prompt
        assert "当前是可交互普通任务" not in assembly.snapshot.system_prompt
        assert "无人值守任务不得进入用户交互等待" in (
            assembly.snapshot.system_prompt
        )
        formal_body = frozen.fixed_messages[1].content[0].text or ""
        assert "这是一次星识正式整理任务" in formal_body
        assert "手动和自动安排不改变任务目标" in formal_body
        assert "beichen.notebook.active_note_set" not in expected_ids
        assert "beichen.governance.proposal.design" not in expected_ids
        original_non_memory_hashes = {
            module.module_id: module.content_hash
            for module in frozen.modules
            if module.module_id != PromptModuleId.MEMORY_CONTEXT
        }
        reduced = frozen
        while reduced.context.selected:
            reduced = prompt_manager.drop_lowest_priority_context_fragment(reduced)
        assert reduced.fixed_messages[1] == frozen.fixed_messages[1]
        assert reduced.capability_catalog.tools == frozen.capability_catalog.tools
        assert {
            module.module_id: module.content_hash
            for module in reduced.modules
            if module.module_id != PromptModuleId.MEMORY_CONTEXT
        } == original_non_memory_hashes
        for item in assembly.capability_catalog.capabilities:
            grant = state.capability_disclosures.lookup_invocation_grant(
                invocation_id=invocation_id,
                llm_name=item.llm_name,
            )
            assert grant is not None
    finally:
        state.stop()


def test_formal_long_task_uses_standard_context_budget_and_allows_zero_context(
    tmp_path,
) -> None:
    event = message_event(
        "prompt-manager:formal-long-task-context-budget",
        text="fixed formal task body",
    )
    event = event.model_copy(
        update={
            "source": event.source.model_copy(
                update={
                    "metadata": {
                        **event.source.metadata,
                        "context_policy": "formal_input_only",
                        "tool_policy": "formal_long_task",
                    }
                }
            )
        }
    )
    prompt_manager = PromptManager(
        config=PromptingConfig(),
        persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
        context_retriever=CompositeContextProvider(
            providers=(_SingleFormalContextProvider(),),
        ),
        snapshot_repository=InMemoryPromptSnapshotRepository(),
    )
    frozen = prompt_manager.freeze(
        root_event=event,
        trigger_event=event,
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
    )
    assert len(frozen.context.selected) == 1
    assert "FORMAL_STANDARD_CONTEXT_FRAGMENT" in (
        frozen.fixed_messages[0].content[0].text or ""
    )
    original_user_message = frozen.fixed_messages[1]
    original_tools = frozen.capability_catalog.tools
    original_non_memory_hashes = {
        module.module_id: module.content_hash
        for module in frozen.modules
        if module.module_id != PromptModuleId.MEMORY_CONTEXT
    }

    reduced = prompt_manager.drop_lowest_priority_context_fragment(frozen)

    assert reduced.context.selected == []
    assert reduced.context.token_limit_reached is True
    assert "FORMAL_STANDARD_CONTEXT_FRAGMENT" not in (
        reduced.fixed_messages[0].content[0].text or ""
    )
    assert reduced.fixed_messages[1] == original_user_message
    assert reduced.capability_catalog.tools == original_tools
    assert {
        module.module_id: module.content_hash
        for module in reduced.modules
        if module.module_id != PromptModuleId.MEMORY_CONTEXT
    } == original_non_memory_hashes
    assert prompt_manager.drop_lowest_priority_context_fragment(reduced) is reduced
    assert reduced.formal_input_only is False
    assert reduced.formal_task_continuation is True

    empty_manager = PromptManager(
        config=PromptingConfig(),
        persona_store=JsonPersonaStateStore(tmp_path / "empty-persona.json"),
        context_retriever=CompositeContextProvider(),
        snapshot_repository=InMemoryPromptSnapshotRepository(),
    )
    empty = empty_manager.freeze(
        root_event=event,
        trigger_event=event,
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
    )
    assert empty.context.selected == []
    assert [module.module_id for module in empty.modules] == (
        PromptingConfig().module_order
    )
    assert empty.formal_input_only is False
    assert empty.formal_task_continuation is True


def test_ordinary_d3_does_not_promote_contextual_formal_task_receipts(
    tmp_path,
) -> None:
    state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime"))
    )
    state.start()
    try:
        prompt_manager = PromptManager(
            config=PromptingConfig(),
            persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
            context_retriever=CompositeContextProvider(),
            tool_navigation_provider=_OrdinaryContextualFormalCatalogProvider(),
            snapshot_repository=InMemoryPromptSnapshotRepository(),
            disclosure_repository=state.capability_disclosures,
        )
        event = message_event(
            "prompt-manager:ordinary-contextual-formal",
            text="ordinary conversation",
        )
        assert event.execution is not None
        assert event.execution.model_route is not None
        run_id = new_run_id()
        first_invocation_id = new_invocation_id()
        first = prompt_manager.freeze(
            root_event=event,
            trigger_event=event,
            run_id=run_id,
            invocation_id=first_invocation_id,
            model_binding=ModelInvocationBinding(
                channel_id=event.execution.model_route.channel_id,
                model_id=event.execution.model_route.model_id,
            ),
            runtime_generation=4,
        )
        source = next(
            item
            for item in first.capability_catalog.capabilities
            if item.capability_id == "beichen.xingshi.formal_task.source"
        )
        assert source.exposure_mode == CapabilityExposureMode.CONTEXTUAL
        assert source.capability_id not in first.capability_catalog.provider_capability_ids
        receipt = state.capability_disclosures.issue_definition_receipt(
            definition=source,
            catalog_generation=first.capability_catalog.generation,
            catalog_hash=first.capability_catalog.catalog_hash,
            work_mode=first.work_mode,
            control_mode=first.control_mode,
            run_id=run_id,
            invocation_id=first_invocation_id,
            logical_work_thread=first.logical_work_thread,
        )
        second_invocation_id = new_invocation_id()
        second = prompt_manager.freeze(
            root_event=event,
            trigger_event=event,
            run_id=run_id,
            invocation_id=second_invocation_id,
            model_binding=ModelInvocationBinding(
                channel_id=event.execution.model_route.channel_id,
                model_id=event.execution.model_route.model_id,
            ),
            runtime_generation=4,
        )
        assert receipt.target_id == source.capability_id
        assert source.capability_id not in second.capability_catalog.provider_capability_ids
        assert all(
            tool.name != source.llm_name
            for tool in second.capability_catalog.tools
        )
        assert (
            state.capability_disclosures.lookup_invocation_grant(
                invocation_id=second_invocation_id,
                llm_name=source.llm_name,
            )
            is None
        )
    finally:
        state.stop()


def test_formal_tool_policies_fail_closed_without_review_grants(tmp_path) -> None:
    state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime"))
    )
    state.start()
    try:
        prompt_manager = PromptManager(
            config=PromptingConfig(),
            persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
            context_retriever=CompositeContextProvider(),
            tool_navigation_provider=_FormalReviewCatalogProvider(),
            snapshot_repository=InMemoryPromptSnapshotRepository(),
            disclosure_repository=state.capability_disclosures,
        )
        event = message_event(
            "prompt-manager:formal-no-tools",
            text="frozen ordinary formal input",
        )
        event = event.model_copy(
            update={
                "source": event.source.model_copy(
                    update={
                        "metadata": {
                            **event.source.metadata,
                            "context_policy": "formal_input_only",
                            "tool_policy": "formal_no_tools",
                        }
                    }
                )
            }
        )
        assert event.execution is not None
        assert event.execution.model_route is not None
        invocation_id = new_invocation_id()
        frozen = prompt_manager.freeze(
            root_event=event,
            trigger_event=event,
            run_id=new_run_id(),
            invocation_id=invocation_id,
            model_binding=ModelInvocationBinding(
                channel_id=event.execution.model_route.channel_id,
                model_id=event.execution.model_route.model_id,
            ),
            runtime_generation=3,
        )
        assert frozen.capability_catalog.capabilities == []
        assert state.capability_disclosures.inspection_summary()["d3"] == {}

        missing_policy = event.model_copy(
            update={
                "source": event.source.model_copy(
                    update={
                        "metadata": {
                            key: value
                            for key, value in event.source.metadata.items()
                            if key != "tool_policy"
                        }
                    }
                )
            }
        )
        missing_policy_frozen = prompt_manager.freeze(
            root_event=missing_policy,
            trigger_event=missing_policy,
            run_id=new_run_id(),
            invocation_id=new_invocation_id(),
            model_binding=ModelInvocationBinding(
                channel_id=event.execution.model_route.channel_id,
                model_id=event.execution.model_route.model_id,
            ),
            runtime_generation=3,
        )
        assert missing_policy_frozen.capability_catalog.capabilities == []
        assert state.capability_disclosures.inspection_summary()["d3"] == {}

        review_without_binding = event.model_copy(
            update={
                "source": event.source.model_copy(
                    update={
                        "metadata": {
                            **event.source.metadata,
                            "context_policy": "formal_input_only",
                            "tool_policy": "formal_review_pause_tools",
                        }
                    }
                )
            }
        )
        unavailable = prompt_manager.freeze(
            root_event=review_without_binding,
            trigger_event=review_without_binding,
            run_id=new_run_id(),
            invocation_id=new_invocation_id(),
        )
        assert unavailable.capability_catalog.capabilities == []
        assert state.capability_disclosures.inspection_summary()["d3"] == {}
    finally:
        state.stop()


def test_task_context_never_exposes_provider_route_or_credential(
    tmp_path,
) -> None:
    prompt_manager, _ = manager(tmp_path)
    event = message_event("prompt-manager:2")
    assert event.execution is not None
    assert event.execution.model_route is not None
    route = event.execution.model_route.model_copy(
        update={
            "route_name": "provider-route-secret-48291",
            "credential_ref": "credential-slot-a",
        }
    )
    execution = event.execution.model_copy(update={"model_route": route})
    event = event.model_copy(update={"execution": execution})
    assembly = prompt_manager.assemble(
        root_event=event,
        trigger_event=event,
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
    )
    task = next(
        module
        for module in assembly.snapshot.modules
        if module.module_id == PromptModuleId.TASK_CONTEXT
    )
    task_facts = json.loads(task.rendered_content)
    assert task_facts["source"] == {
        "adapter": "test",
        "instance_id": "instance-1",
        "module_id": None,
    }
    assert task.rendered_content.count('"source":') == 1
    assert "provider-route-secret-48291" not in task.rendered_content
    assert "credential-slot-a" not in task.rendered_content
    assert '"model_route":' not in task.rendered_content
    assert "reply_target" not in task.rendered_content
    assert "metadata" not in task.rendered_content
    assert "raw_payload" not in task.rendered_content


def test_formal_memory_projection_reaches_the_actual_prompt_messages(
    tmp_path,
) -> None:
    source_path = "FORMAL_DB_PATH_CANARY_" + "x" * 4_096
    record = {
        "zone_schema_version": 1,
        "canonical_memory_id": "20260827-080000000+0800-0000000001",
        "path": {
            "ingress_domain": "external_channel",
            "stable_endpoint": source_path,
            "activity_scope": "direct.test",
        },
        "memory_type": "inbound.human_message",
        "source_identity": {
            "actor": {"kind": "human", "channel_account_id": "u1"},
            "source": {"source_path": source_path},
            "identity_snapshot": {"status": "resolved"},
        },
        "body_parts": [{"kind": "text", "text": "ACTUAL_FORMAL_MEMORY_BODY"}],
        "relations": [],
        "memory_status": {"state": "complete", "objective_report": None},
        "experienced_at": "2026-08-27T08:00:00.000Z",
        "modified_at": "2026-08-27T08:00:00.000+08:00",
    }
    response = {
        "dataset": "formal_memory_context",
        "records": [record],
        "limit": 50,
        "offset": 0,
        "next_offset": None,
        "output_bytes": 256,
        "truncated": False,
    }

    class Bridge:
        def request(self, run_id, operation, payload):
            assert run_id
            assert operation == "xingshi.business.query"
            assert payload["query_text"] is None
            return response

    provider = HostFormalMemoryContextProvider(Bridge())
    prompt_manager = PromptManager(
        config=PromptingConfig(),
        persona_store=JsonPersonaStateStore(tmp_path / "formal-persona.json"),
        context_retriever=CompositeContextProvider(
            providers=(provider,),
            max_characters=1_200,
        ),
        snapshot_repository=InMemoryPromptSnapshotRepository(),
    )
    event = message_event("prompt-manager:formal-memory-projection")
    run_id = new_run_id()
    assembly = prompt_manager.assemble(
        root_event=event,
        trigger_event=event,
        run_id=run_id,
        invocation_id=new_invocation_id(),
    )
    request = build_agent_request(
        root_event=event,
        run_id=run_id,
        assembly=assembly,
        max_output_tokens=256,
    )
    prompt = assembly.snapshot.system_prompt
    actual_messages = json.dumps(
        [message.model_dump(mode="json") for message in request.input.messages],
        ensure_ascii=False,
        sort_keys=True,
    )
    actual_tokens = estimate_request_tokens(request.input.messages, request.tools)
    budget = budget_request_context(
        fixed_messages=request.input.messages,
        transcript=(),
        tools=request.tools,
        max_context_tokens=100_000,
        reserved_output_tokens=1_000,
        max_transcript_bytes=65_536,
        target_ratio=0.75,
    )
    task = next(
        module
        for module in assembly.snapshot.modules
        if module.module_id == PromptModuleId.TASK_CONTEXT
    )

    assert "ACTUAL_FORMAL_MEMORY_BODY" in prompt
    assert "2026-08-27T08:00:00.000Z" in prompt
    assert '"trust_class":"untrusted_retrieved_data"' in prompt
    assert "FORMAL_DB_PATH_CANARY" not in prompt
    assert "FORMAL_DB_PATH_CANARY" not in actual_messages
    assert request.input.messages == assembly.messages
    assert request.input.messages[0].content[0].text == prompt
    assert budget.fixed_tokens == actual_tokens
    assert budget.fits
    assert json.loads(task.rendered_content)["source"] == {
        "adapter": "test",
        "instance_id": "instance-1",
        "module_id": None,
    }
    assert task.rendered_content.count('"source":') == 1


def test_only_work_mode_is_still_identified_in_actual_prompt(tmp_path) -> None:
    prompt_manager, persona = manager(tmp_path)
    assert len(persona.snapshot().work_modes) == 1
    event = message_event("prompt-manager:single-mode")
    assembly = prompt_manager.assemble(
        root_event=event,
        trigger_event=event,
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
    )
    assert "Current work mode: 1: 日常模式" in assembly.snapshot.system_prompt
    assert "Other work modes:" not in assembly.snapshot.system_prompt


def test_selected_work_mode_combines_prompt_but_not_title_in_personality(
    tmp_path,
) -> None:
    prompt_manager, persona = manager(tmp_path)
    persona.update_personality("保持连续的主人格。")
    persona.upsert_work_mode(
        WorkModeDefinition(
            mode_id=2,
            title="教学模式",
            prompt="使用分步教学表达。",
        )
    )
    event = message_event("prompt-manager:3")
    assert event.execution is not None
    execution = event.execution.model_copy(update={"work_mode_id": 2})
    event = event.model_copy(update={"execution": execution})
    assembly = prompt_manager.assemble(
        root_event=event,
        trigger_event=event,
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
    )
    personality = next(
        module
        for module in assembly.snapshot.modules
        if module.module_id == PromptModuleId.PERSONALITY
    )
    tools = next(
        module
        for module in assembly.snapshot.modules
        if module.module_id == PromptModuleId.TOOL_NAVIGATION
    )
    assert "保持连续的主人格" in personality.rendered_content
    assert "使用分步教学表达" in personality.rendered_content
    assert "教学模式" not in personality.rendered_content
    assert "2: 教学模式" in tools.rendered_content
    assert "Current work mode: 2: 教学模式" in tools.rendered_content
    assert assembly.snapshot.work_mode_id == 2


def test_unknown_explicit_work_mode_aborts_before_snapshot(tmp_path) -> None:
    repository = InMemoryPromptSnapshotRepository()
    prompt_manager, _ = manager(tmp_path, repository)
    event = message_event("prompt-manager:4")
    assert event.execution is not None
    event = event.model_copy(
        update={"execution": event.execution.model_copy(update={"work_mode_id": 99})}
    )
    with pytest.raises(HubRuntimeError) as captured:
        prompt_manager.assemble(
            root_event=event,
            trigger_event=event,
            run_id=new_run_id(),
            invocation_id=new_invocation_id(),
        )
    assert captured.value.code == HUB_WORK_MODE_NOT_FOUND
    assert repository.latest() is None


class FailingSnapshotRepository:
    def save(self, snapshot) -> None:
        del snapshot
        raise OSError("disk unavailable")


def test_snapshot_must_save_before_assembly_can_be_used(tmp_path) -> None:
    prompt_manager, _ = manager(tmp_path, FailingSnapshotRepository())
    event = message_event("prompt-manager:5")
    with pytest.raises(HubRuntimeError) as captured:
        prompt_manager.assemble(
            root_event=event,
            trigger_event=event,
            run_id=new_run_id(),
            invocation_id=new_invocation_id(),
        )
    assert captured.value.code == HUB_PROMPT_SNAPSHOT_SAVE_FAILED


def test_tool_navigation_ignores_legacy_fixed_call_thresholds(
    tmp_path,
) -> None:
    prompt_manager, _ = manager(tmp_path)
    event = message_event("prompt-manager:limits")
    normal = prompt_manager.assemble(
        root_event=event,
        trigger_event=event,
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        model_invocation_count=1,
        max_model_invocations=15,
        tool_call_count=15,
    )
    assert "批次规划提醒" not in normal.snapshot.system_prompt
    assert "当前已经使用" not in normal.snapshot.system_prompt

    near_limit = prompt_manager.assemble(
        root_event=event,
        trigger_event=event,
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        model_invocation_count=12,
        max_model_invocations=15,
        tool_call_count=16,
    )
    assert "本批次还剩 3 轮模型调用" not in near_limit.snapshot.system_prompt
    assert "当前已经使用 16 轮工具" not in near_limit.snapshot.system_prompt

    unlimited = prompt_manager.assemble(
        root_event=event,
        trigger_event=event,
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        model_invocation_count=100,
        max_model_invocations=-1,
        tool_call_count=16,
    )
    assert "批次规划提醒" not in unlimited.snapshot.system_prompt
    assert "当前已经使用 16 轮工具" not in unlimited.snapshot.system_prompt


def test_engineering_navigation_states_real_limits_without_forcing_a_reply(tmp_path) -> None:
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    provider = EngineeringCapabilityProvider(project_root=tmp_path, workspace_root=tmp_path)
    registry = CapabilityRegistry(providers=(FoundationCapabilityProvider(persona), provider), persona_store=persona)
    registry.start()
    try:
        prompt_manager = PromptManager(config=PromptingConfig(), persona_store=persona,
                                      tool_navigation_provider=registry)
        event = message_event("prompt-manager:engineering-recovery")
        assembly = prompt_manager.assemble(root_event=event, trigger_event=event,
                                           run_id=new_run_id(), invocation_id=new_invocation_id())
        nav = next(module.rendered_content for module in assembly.snapshot.modules
                   if module.module_id == PromptModuleId.TOOL_NAVIGATION)
        assert "目录提示不是执行授权" in nav
        assert "已精读不等于本轮已提供实际 schema" in nav
        assert "未提供不代表已申请审批或被拒" in nav
        assert "外部租约不切换默认根" in nav and "不是操作系统沙箱" in nav
        assert "不支持 TAR/.tar.gz" in nav and "不保证成员 CRC 或内容" in nav
        assert "JSON/JSONL 等文本仍受编码" in nav and "单行与分页字节限制" in nav
        assert "不要反复重搜相同范围" in nav
        assert "静态阅读导出的会话不等于执行或重放" in nav
        assert "仅实际使用该范围并确认成功才续 10 分钟空闲期" in nav
        assert "批次规划提醒" not in nav
    finally:
        registry.stop()


@pytest.mark.parametrize("profile", ["ordinary", "formal", "tool_free", "auxiliary"])
def test_host_lifecycle_budget_status_enters_only_eligible_prompts(tmp_path, profile) -> None:
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    registry = CapabilityRegistry(providers=(FoundationCapabilityProvider(persona),), persona_store=persona)
    registry.start()
    try:
        prompt_manager = PromptManager(config=PromptingConfig(), persona_store=persona,
                                      tool_navigation_provider=registry)
        event = message_event("prompt-manager:host-budget-status")
        if profile in {"formal", "tool_free"}:
            metadata = ({"context_policy": "formal_input_only"} if profile == "formal"
                        else {"tool_policy": "formal_no_tools"})
            event = event.model_copy(update={"source": event.source.model_copy(update={"metadata": metadata})})
        run_id = new_run_id()
        frozen = prompt_manager.freeze(root_event=event, trigger_event=event,
            run_id=run_id, invocation_id=new_invocation_id(), auxiliary_attention=profile == "auxiliary",
            lifecycle_budget_status="trusted host budget fixture")
        assert any("trusted host budget fixture" in module.rendered_content for module in frozen.modules) is (profile == "ordinary")
        assert any("runtime:lifecycle_budget" in module.sources for module in frozen.modules) is (profile == "ordinary")
        if profile == "ordinary":
            next_prompt = prompt_manager.freeze(root_event=event, trigger_event=event,
                run_id=run_id, invocation_id=new_invocation_id(), lifecycle_budget_status="changed host budget fixture")
            assert frozen.capability_catalog.tools == next_prompt.capability_catalog.tools
            assert frozen.context.selected == next_prompt.context.selected
            first, second = [prompt.fixed_messages[0].content[0].text for prompt in (frozen, next_prompt)]
            assert first.split("trusted host budget fixture")[0] == second.split("changed host budget fixture")[0]
            assert first.count("当前时间：") == second.count("当前时间：") == 1
            runtime = next(module for module in frozen.modules if "runtime:lifecycle_budget" in module.sources)
            assert runtime.module_id == PromptModuleId.OUTPUT_PROTOCOL
            assert "当前时间：" in runtime.rendered_content
    finally:
        registry.stop()


@pytest.mark.parametrize(
    "profile",
    [
        "ordinary", "no_hint", "interaction", "unrelated_interaction", "no_reply",
        "silent_task", "no_target", "workbench_callback", "internal", "managed_child",
        "formal", "auxiliary", "self_repair", "tool_free",
    ],
)
def test_conversation_cadence_is_scoped_to_public_human_tool_invocations(
    tmp_path, profile,
) -> None:
    run_id = new_run_id()
    event = message_event("prompt-manager:conversation-cadence")
    current_information = None
    if profile in {"no_reply", "silent_task", "formal"}:
        metadata = (
            {"context_policy": "formal_input_only"}
            if profile == "formal" else {"reply_policy": profile}
        )
        event = event.model_copy(update={
            "source": event.source.model_copy(update={"metadata": metadata}),
        })
    elif profile == "no_target":
        event = event.model_copy(update={"reply_target": None})
    elif profile == "internal":
        event = event.model_copy(update={
            "session": event.session.model_copy(update={"scope": SessionScope.INTERNAL}),
        })
    elif profile == "workbench_callback":
        event = event.model_copy(update={
            "source": event.source.model_copy(update={"module_id": "test.workbench_callback"}),
        })
        current_information = _current_information(event, governance_status=ProjectionStatus.NOT_REQUESTED)

    trigger = event
    if profile in {"interaction", "unrelated_interaction"}:
        trigger = interaction_event(
            "prompt-manager:conversation-cadence-input",
            run_id=run_id if profile == "interaction" else new_run_id(),
            interaction_id=new_wait_id(),
            interaction_kind=InteractionKind.INPUT,
        )
        # OneBot may match a waiting interaction without a standalone reply trigger.
        trigger = trigger.model_copy(update={
            "reply_target": None,
            "source": trigger.source.model_copy(update={"metadata": {"reply_policy": "no_reply"}}),
        })

    definition = CapabilityDefinition(
        capability_id=SELF_REPAIR_PROBE if profile == "self_repair" else "test.cadence_read",
        llm_name="xingshi_basic_store_probe" if profile == "self_repair" else "test_cadence_read",
        description="Read fixture",
        side_effect=CapabilitySideEffect.READ,
    )
    provider = SimpleNamespace(snapshot=lambda work_mode, control_mode: CapabilityCatalogSnapshot.create(
        generation=1,
        work_mode_id=work_mode.definition.mode_id,
        control_mode=control_mode,
        capabilities=[definition],
        provider_capability_ids=[] if profile == "tool_free" else [definition.capability_id],
    ))
    prompt_manager = PromptManager(
        config=PromptingConfig(),
        persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
        tool_navigation_provider=provider,
        recovery_state_provider=(
            lambda: {"active": True, "trigger": MANUAL_REPAIR_TRIGGER, "activation_id": "repair-1"}
        ) if profile == "self_repair" else None,
    )
    snapshot = prompt_manager.assemble(
        root_event=event,
        trigger_event=trigger,
        run_id=run_id,
        invocation_id=new_invocation_id(),
        current_information=current_information,
        auxiliary_attention=profile == "auxiliary",
        managed_child=profile == "managed_child",
        pending_cadence_hint=None if profile == "no_hint" else "long_silence",
        model_invocation_count=25,
        silent_tool_rounds=21,
        persist_snapshot=False,
    ).snapshot

    assert bool(snapshot.capability_catalog.tools) is (profile not in {"formal", "tool_free"})
    assert ("把途中发言当作和用户继续同一段对话。" in snapshot.system_prompt) is (
        profile in {"ordinary", "interaction", "no_hint"}
    )
    hinted = profile in {"ordinary", "interaction"}
    assert ("本 Run 此前已发起 25 次模型调用；最近连续 21 个工具轮" in snapshot.system_prompt) is hinted
    assert [
        module.module_id for module in snapshot.modules
        if CONVERSATION_CADENCE_SOURCE in module.sources
    ] == ([PromptModuleId.OUTPUT_PROTOCOL] if hinted else [])
