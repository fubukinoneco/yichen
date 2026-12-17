from __future__ import annotations

import hashlib
from types import SimpleNamespace

import pytest

from core.beichen_hub import (
    AgentConfig,
    AgentRunner,
    HubRunStatus,
    JsonPersonaStateStore,
    PromptManager,
)
from core.beichen_hub.contracts import (
    ActorKind,
    AgentPendingTerminalResponse,
    AssistantMessageItem,
    AssistantMessagePresentation,
    AttachmentContentPart,
    AttachmentLocator,
    AttachmentLocatorKind,
    AttachmentMediaType,
    AttachmentReference,
    HubResponse,
    HubResponseKind,
    ModelNextAction,
    ModelOutput,
    OutputVisibility,
    PromptSnapshot,
    ResponseAttachmentItem,
    ResponseTextItem,
    StatusMessageItem,
    ToolCallItem,
    ToolExecutionResult,
    ToolExecutionStatus,
    new_execution_id,
    new_invocation_id,
    new_run_id,
    new_tool_call_id,
    utc_now,
)
from core.beichen_hub.errors import HUB_RESPONSE_EMISSION_CONFLICT, HubRuntimeError
from core.beichen_hub.information_control.adapters import (
    LegacyHubResponseAdapter,
    LegacyInboundEventAdapter,
)
from core.beichen_hub.information_control.contracts import (
    CompletenessStatus,
    RawEvidenceStatus,
    RuntimeCorrelation,
    build_final_inbound,
)
from core.beichen_hub.memes.commands import DEFAULT_PROFILE
from core.beichen_hub.response_projector import project_llm_artifacts, project_meme_output
from core.llm_core import MediaAsset, MediaSource, MediaSourceType

from .runtime_factories import message_event
from .test_agent_runner import build_runtime, final_output, wait_until
from .test_xingshi_snapshot_runtime import service_for
from .test_information_control_contracts import _governance, _identity


def _attachment(*, meme=True, media_type=AttachmentMediaType.IMAGE) -> ResponseAttachmentItem:
    return ResponseAttachmentItem(attachment=AttachmentReference(
        media_type=media_type,
        filename="small.webp",
        mime_type="image/webp",
        locators=[AttachmentLocator(
            kind=AttachmentLocatorKind.LOCAL_PATH,
            value="C:/private/memes/small.webp",
        )],
        metadata={"meme": {
            "id": "m_one", "category": "开心", "tags": ["赞同", "温和"],
            "variant": "small",
        }} if meme else {},
    ))


def _tool_result(*items) -> ToolExecutionResult:
    now = utc_now()
    return ToolExecutionResult(
        execution_id=new_execution_id(), run_id=new_run_id(),
        invocation_id=new_invocation_id(), tool_call_id=new_tool_call_id(),
        item_index=0, llm_name="beichen_memes_send", status=ToolExecutionStatus.SUCCEEDED,
        response_attachments=[item.attachment for item in items],
        catalog_generation=0, catalog_hash="0" * 64, started_at=now, finished_at=now,
    )


class _Library:
    def __init__(self, error: str | None = None) -> None:
        self.profile = dict(DEFAULT_PROFILE)
        self.error = error
        self.selections = []
        self.prompt_events = []

    def freeze_profile(self):
        if self.error == "prompt_failure":
            raise OSError("private catalog path")
        return self.profile

    def prompt_for(self, event, profile=None):
        self.prompt_events.append(event.event_id)
        if event.actor.kind == ActorKind.SERVICE:
            return ""
        return f"CURRENT_MEME_DIRECTORY {profile['prefix']} 分类：开心"

    def select(self, selector, *, selection_key, event, variant, producer_context=None):
        self.selections.append((selector, selection_key, event.event_id, variant))
        if self.error:
            error = RuntimeError("private catalog path must not escape")
            error.code = self.error
            raise error
        return _attachment()


def _output(*items, action=ModelNextAction.FINAL):
    return ModelOutput(
        invocation_id=new_invocation_id(), items=list(items), next_action=action,
    )


def _project(output, library=None, *, profile=DEFAULT_PROFILE, **kwargs):
    library = library or _Library()
    return project_meme_output(
        output, library, event=message_event("meme-projector"),
        selection_key=f"model:{output.invocation_id}", profile=profile, **kwargs,
    )


def test_meme_projection_keeps_text_image_text_and_stable_selection_key():
    library = _Library()
    output = _output(AssistantMessageItem(content="before\n/表情 分类开心\nafter"))
    kind, items = _project(output, library)
    assert kind == HubResponseKind.FINAL
    assert [item.kind for item in items] == ["text", "attachment", "text"]
    assert items[0].text == "before\n"
    assert items[2].text == "after"
    assert library.selections[0][0] == {"mode": "category", "values": ["开心"]}
    assert library.selections[0][1] == f"model:{output.invocation_id}:item:0:meme:1"
    assert library.selections[0][3] == "small"


def test_pure_meme_final_is_a_nonempty_attachment_response():
    _, items = _project(_output(AssistantMessageItem(content="/表情 标签赞同；温和")))
    assert [item.kind for item in items] == ["attachment"]


@pytest.mark.parametrize("text", [" \n ", "ordinary text\r\ncontinued"])
def test_ordinary_text_keeps_its_exact_existing_projection(text):
    _, items = _project(_output(AssistantMessageItem(content=text)))
    assert items == [ResponseTextItem(text=text)]


def test_meme_limit_is_shared_across_all_public_assistant_parts():
    library = _Library()
    output = _output(*[
        AssistantMessageItem(content=f"part-{index}\n/表情 分类开心")
        for index in range(2)
    ])
    _, items = _project(output, library)
    assert library.selections == []
    assert not any(isinstance(item, ResponseAttachmentItem) for item in items)
    assert sum("最多" in item.text for item in items) == 1
    assert all("/表情" not in item.text for item in items)
    assert all(any(f"part-{index}" in item.text for item in items) for index in range(2))


def test_two_commands_in_one_public_text_reject_all_before_selection():
    library = _Library()
    output = _output(
        AssistantMessageItem(content="before\n/表情 分类开心\n/表情 分类开心\nafter"),
    )
    _, items = _project(output, library)
    assert library.selections == []
    assert [item.kind for item in items] == ["text", "text", "text"]
    assert items[0].text == "before\n" and items[-1].text == "after"
    assert items[1].text == "每次正文输出最多1个表情包，本次未发送表情包。"


def test_one_command_ignores_internal_selectors_and_reports_invalid_directives():
    library = _Library()
    output = _output(
        AssistantMessageItem(content="/表情 无效\n/表情 分类开心"),
        AssistantMessageItem(content="/表情 分类开心\n/表情 分类开心", visibility=OutputVisibility.INTERNAL),
    )
    _, items = _project(output, library)
    assert [item.kind for item in items] == ["text", "attachment"]
    assert items[0].text == "表情包指令格式无效，未发送。"
    assert len(library.selections) == 1
    assert library.selections[0][1].endswith(":item:0:meme:2")


def test_oversized_selector_batch_still_reports_its_parse_error():
    library = _Library()
    _, items = _project(_output(AssistantMessageItem(
        content="/表情 分类开心\n/表情 无效\n/表情 分类开心",
    )), library)
    assert library.selections == []
    assert [item.text for item in items] == [
        "每次正文输出最多1个表情包，本次未发送表情包。",
        "表情包指令格式无效，未发送。",
    ]


def test_meme_limit_is_per_logical_output_not_per_library_or_run():
    library = _Library()
    for _ in range(2):
        _, items = _project(_output(AssistantMessageItem(content="/表情 分类开心")), library)
        assert [item.kind for item in items] == ["attachment"]
    assert len(library.selections) == 2


def test_progress_internal_candidates_and_public_status_never_send_memes():
    library = _Library()
    output = _output(
        AssistantMessageItem(content="progress\n/表情 分类开心\ncontinued"),
        AssistantMessageItem(
            content="candidate\n/表情 分类开心", visibility=OutputVisibility.INTERNAL,
            presentation=AssistantMessagePresentation.PROGRESS_CANDIDATE,
        ),
        StatusMessageItem(content="status\n/表情 分类开心", visibility=OutputVisibility.PUBLIC),
        ToolCallItem(tool_name="test_tool"), action=ModelNextAction.EXECUTE_TOOLS,
    )
    kind, items = _project(output, library, publish_progress_candidates=True)
    assert kind == HubResponseKind.PROGRESS
    assert library.selections == []
    assert [item.kind for item in items] == ["text", "text", "status", "status"]
    assert all("/表情" not in item.text for item in items)


@pytest.mark.parametrize("text", [
    "> /表情 分类开心", "- /表情 分类开心", "1. /表情 分类开心",
    "```text\n/表情 分类开心\n```", "    /表情 分类开心", "`/表情 分类开心`",
    "<div>\n/表情 分类开心\n</div>", "example: /表情 分类开心",
])
def test_non_top_level_plaintext_never_executes_or_disappears(text):
    library = _Library()
    _, items = _project(_output(AssistantMessageItem(content=text)), library)
    assert library.selections == []
    assert [item.text for item in items] == [text]


@pytest.mark.parametrize("code", ["no_match", "unknown_category", "unknown_tag", "not_found", "small_unavailable", "unknown_failure"])
def test_resolution_failure_stays_at_command_position_without_raw_error(code):
    library = _Library(error=code)
    _, items = _project(_output(AssistantMessageItem(content="before\n/表情 分类开心\nafter")), library)
    assert [item.kind for item in items] == ["text", "text", "text"]
    assert items[0].text == "before\n" and items[-1].text == "after"
    assert "未发送" in items[1].text
    assert "/表情" not in str(items)
    assert "private catalog" not in str(items)


def test_missing_prompt_profile_disables_selection_but_strips_command():
    library = _Library()
    _, items = _project(_output(AssistantMessageItem(content="/表情 分类开心")), library, profile=None)
    assert library.selections == []
    assert items == [ResponseTextItem(text="当前会话未启用表情包。")]


def test_prompt_uses_current_trigger_not_external_root_and_is_failure_isolated(tmp_path):
    library = _Library()
    manager = PromptManager(
        persona_store=JsonPersonaStateStore(tmp_path / "persona.json"), meme_library=library,
    )
    root = message_event("external-root")
    trigger = message_event("internal-trigger")
    trigger = trigger.model_copy(update={"actor": trigger.actor.model_copy(update={"kind": ActorKind.SERVICE})})
    frozen = manager.freeze(
        root_event=root, trigger_event=trigger, run_id=new_run_id(), invocation_id=new_invocation_id(),
    )
    assert library.prompt_events == [trigger.event_id]
    assert frozen.meme_profile is None
    assert "CURRENT_MEME_DIRECTORY" not in frozen.fixed_messages[0].content[0].text
    library.error = "prompt_failure"
    failed = manager.freeze(
        root_event=root, trigger_event=root, run_id=new_run_id(), invocation_id=new_invocation_id(),
    )
    assert failed.meme_profile is None
    assert "hello" == failed.fixed_messages[1].content[0].text


def test_prompt_profile_and_directory_are_frozen_and_persist_through_cold_read(tmp_path):
    evidence, graph = service_for(tmp_path / "graph")
    evidence.start()
    graph.start()
    try:
        library = _Library()
        manager = PromptManager(
            persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
            snapshot_repository=graph.prompt_snapshots, meme_library=library,
        )
        event = message_event("frozen-meme-profile")
        frozen = manager.freeze(
            root_event=event, trigger_event=event, run_id=new_run_id(), invocation_id=new_invocation_id(),
        )
        library.profile["prefix"] = "/changed"
        snapshot = manager.assemble_frozen(frozen).snapshot
        assert snapshot.meme_profile == DEFAULT_PROFILE
        assert "CURRENT_MEME_DIRECTORY /表情" in snapshot.system_prompt
        assert PromptSnapshot.model_validate(snapshot.model_dump()).meme_profile == DEFAULT_PROFILE
        snapshot_id = snapshot.snapshot_id
    finally:
        graph.stop()
        evidence.stop()
    restarted_evidence, restarted_graph = service_for(tmp_path / "graph")
    restarted_evidence.start()
    restarted_graph.start()
    try:
        assert restarted_graph.prompt_snapshots.get(snapshot_id).meme_profile == DEFAULT_PROFILE
    finally:
        restarted_graph.stop()
        restarted_evidence.stop()


def test_runner_uses_frozen_profile_and_current_trigger_for_projection():
    library = _Library()
    runner = object.__new__(AgentRunner)
    runner.config = AgentConfig()
    runner._meme_library = library
    root = message_event("old-root")
    trigger = message_event("current-trigger")
    assembly = SimpleNamespace(snapshot=SimpleNamespace(meme_profile=dict(DEFAULT_PROFILE)))
    context = SimpleNamespace(
        root_event=root, trigger_event=trigger, run_state=SimpleNamespace(run_id=new_run_id()),
    )
    library.profile["prefix"] = "/changed"
    _, items = runner._project_output_items(
        _output(AssistantMessageItem(content="/表情 分类开心")), context, assembly,
    )
    assert [item.kind for item in items] == ["attachment"]
    assert library.selections[0][2] == trigger.event_id


def test_tool_context_preserves_actual_trigger_without_changing_original_owner(tmp_path):
    root = message_event("original-tool-owner")
    trigger = message_event("current-tool-trigger")
    run_id, invocation_id = new_run_id(), new_invocation_id()
    manager = PromptManager(persona_store=JsonPersonaStateStore(tmp_path / "persona.json"))
    assembly = manager.assemble(
        root_event=root, trigger_event=trigger, run_id=run_id, invocation_id=invocation_id,
    )
    context = SimpleNamespace(
        root_event=root, trigger_event=trigger, logical_work_thread=None,
        run_state=SimpleNamespace(run_id=run_id), is_cancelled=lambda: False,
        begin_effect=lambda: None, generation=1, budget_owner_run_id=None,
        model_visible_information=None, managed_child_binding=None,
    )
    runner = object.__new__(AgentRunner)
    tool_context = runner._tool_context(context, assembly, invocation_id=invocation_id)
    assert tool_context.root_event is root
    assert tool_context.trigger_event is trigger
    assert tool_context.source == root.source
    assert tool_context.reply_target == root.reply_target


def test_runner_finishes_a_pure_meme_reply_without_a_text_placeholder(tmp_path):
    library = _Library()
    runtime, _, _, runner, _ = build_runtime(tmp_path, [final_output("/表情 分类开心")])
    runner._meme_library = library
    runner._prompt_manager._meme_library = library
    runtime.start()
    try:
        submitted = runtime.submit_event(message_event("pure-meme-runner"))
        wait_until(lambda: runtime.get_run(submitted.run_id).status in {HubRunStatus.COMPLETED, HubRunStatus.FAILED})
        assert runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED
        response = runtime.get_response(timeout=1)
        assert response.kind == HubResponseKind.FINAL
        assert [item.kind for item in response.items] == ["attachment"]
    finally:
        runtime.stop()


def test_runner_keeps_one_meme_with_prose_and_ordinary_model_images(tmp_path):
    library = _Library()
    artifacts = [MediaAsset(
        media_type="image", filename=f"ordinary-{index}.png",
        sources=[MediaSource(kind=MediaSourceType.URL, value=f"https://example.invalid/{index}.png")],
    ) for index in range(2)]
    runtime, _, _, runner, _ = build_runtime(
        tmp_path, [final_output("before\n/表情 分类开心\nafter")], artifact_batches=[artifacts],
    )
    runner._meme_library = library
    runner._prompt_manager._meme_library = library
    runtime.start()
    try:
        submitted = runtime.submit_event(message_event("meme-with-ordinary-images"))
        wait_until(lambda: runtime.get_run(submitted.run_id).status in {HubRunStatus.COMPLETED, HubRunStatus.FAILED})
        assert runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED
        response = runtime.get_response(timeout=1)
        assert [item.kind for item in response.items] == ["text", "attachment", "text", "attachment", "attachment"]
        assert sum(isinstance(item, ResponseAttachmentItem) and "meme" in item.attachment.metadata for item in response.items) == 1
        assert len(library.selections) == 1
    finally:
        runtime.stop()


def test_runner_limits_whole_new_final_assembly_before_freezing(tmp_path, monkeypatch):
    artifact = MediaAsset(
        media_type="image", filename="ordinary.png",
        sources=[MediaSource(kind=MediaSourceType.URL, value="https://example.invalid/ordinary.png")],
    )
    runtime, _, _, runner, _ = build_runtime(
        tmp_path, [final_output("ready")], artifact_batches=[[artifact]],
    )
    monkeypatch.setattr(runner, "_project_output_items", lambda *_: (
        HubResponseKind.FINAL, [ResponseTextItem(text="ready"), _attachment(), _attachment()],
    ))
    runtime.start()
    try:
        submitted = runtime.submit_event(message_event("whole-final-meme-limit"))
        wait_until(lambda: runtime.get_run(submitted.run_id).status in {HubRunStatus.COMPLETED, HubRunStatus.FAILED})
        assert runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED
        response = runtime.get_response(timeout=1)
        assert [item.kind for item in response.items] == ["text", "attachment", "text"]
        assert response.items[0].text == "ready"
        assert response.items[1].attachment.filename == "ordinary.png"
        assert "meme" not in response.items[1].attachment.metadata
        assert response.items[2].text == "每次正文输出最多1个表情包，本次未发送表情包。"
    finally:
        runtime.stop()


def test_tool_attachment_batch_rejects_all_memes_and_preserves_ordinary_media():
    first, second = _attachment(), _attachment()
    ordinary = [_attachment(meme=False, media_type=kind) for kind in (
        AttachmentMediaType.IMAGE, AttachmentMediaType.FILE, AttachmentMediaType.AUDIO,
    )]
    results = [_tool_result(first, ordinary[0]), _tool_result(second, *ordinary[1:])]
    published = []
    context = SimpleNamespace(publish=lambda kind, items, **kwargs: published.append((kind, items, kwargs)))
    invocation_id = new_invocation_id()
    for _ in range(2):
        AgentRunner._publish_tool_attachments(context, invocation_id, results)
    assert len(published) == 2
    kind, items, kwargs = published[0]
    assert kind == HubResponseKind.PROGRESS
    assert items == [*ordinary, ResponseTextItem(text="每次正文输出最多1个表情包，本次未发送表情包。")]
    original_ids = [first.attachment.attachment_id, ordinary[0].attachment.attachment_id,
                    second.attachment.attachment_id, *[item.attachment.attachment_id for item in ordinary[1:]]]
    signature = hashlib.sha256("\0".join(original_ids).encode("utf-8")).hexdigest()[:16]
    assert kwargs["emission_key"] == f"tool:{invocation_id}:attachments:{signature}"
    assert published[0] == published[1]


def test_single_meme_tool_batches_deduplicate_and_do_not_share_a_run_quota():
    meme = _attachment()
    published = []
    context = SimpleNamespace(publish=lambda kind, items, **kwargs: published.append(items))
    for _ in range(2):
        AgentRunner._publish_tool_attachments(
            context, new_invocation_id(), [_tool_result(meme), _tool_result(meme)],
        )
    assert published == [[meme], [meme]]


def test_tool_attachment_replay_keeps_the_original_pre_limit_frozen_body():
    original = [_attachment(), _attachment()]
    calls = []

    def publish(kind, items, **kwargs):
        calls.append((kind, items, kwargs))
        if items != original:
            raise HubRuntimeError(HUB_RESPONSE_EMISSION_CONFLICT, "frozen body differs")

    context = SimpleNamespace(publish=publish)
    AgentRunner._publish_tool_attachments(context, new_invocation_id(), [_tool_result(*original)])
    assert len(calls) == 2
    assert calls[0][1] == [ResponseTextItem(text="每次正文输出最多1个表情包，本次未发送表情包。")]
    assert calls[1][1] == original
    assert calls[0][2] == calls[1][2]


@pytest.mark.parametrize("error_code, meme_count, expected_calls", [
    ("HUB-OTHER-FAILURE", 2, 1),
    (HUB_RESPONSE_EMISSION_CONFLICT, 1, 1),
    (HUB_RESPONSE_EMISSION_CONFLICT, 2, 2),
])
def test_tool_attachment_limit_does_not_swallow_publish_failures(error_code, meme_count, expected_calls):
    calls = []

    def publish(kind, items, **kwargs):
        calls.append(items)
        raise HubRuntimeError(error_code, "publication failed")

    with pytest.raises(HubRuntimeError) as error:
        AgentRunner._publish_tool_attachments(
            SimpleNamespace(publish=publish), new_invocation_id(),
            [_tool_result(*[_attachment() for _ in range(meme_count)])],
        )
    assert error.value.code == error_code
    assert len(calls) == expected_calls


def test_runner_replays_frozen_terminal_items_without_applying_new_meme_limit():
    original = [_attachment(), _attachment()]
    pending = AgentPendingTerminalResponse(
        invocation_id=new_invocation_id(), items=original, emission_key="frozen-final",
    )
    published = []
    context = SimpleNamespace(
        root_event=message_event("frozen-final"), advance_phase=lambda *args, **kwargs: None,
        publish=lambda kind, items, **kwargs: published.append((items, kwargs)),
    )
    runner = object.__new__(AgentRunner)
    runner._complete_model_result_child = lambda *args: None
    runner._publish_terminal_response(context, pending)
    assert published == [(original, {"metadata": None, "emission_key": "frozen-final"})]
    assert pending.items == original


@pytest.mark.parametrize("kind", [HubResponseKind.FINAL, HubResponseKind.PROGRESS])
def test_only_outbound_meme_memory_becomes_static_text_and_leaves_delivery_intact(kind):
    event = message_event("memory-projection")
    item = _attachment()
    response = HubResponse(
        run_id=new_run_id(), inbound_event_id=event.event_id, sequence=1,
        kind=kind, reply_target=event.reply_target, items=[item],
    )
    part = LegacyHubResponseAdapter._content_part(response, 0, item)
    assert part.kind == "text"
    assert part.text == "发送了表情包（分类：开心；标签：赞同、温和；编号：m_one）"
    assert "private" not in part.model_dump_json()
    assert response.items == [item]
    assert response.items[0].attachment.locators[0].value == "C:/private/memes/small.webp"
    source = build_final_inbound(
        LegacyInboundEventAdapter().adapt(event), received_at=event.received_at,
        experience_order=1, standardized_at=utc_now(),
        identity=_identity(), governance=_governance(), source_revision="memory-test",
        runtime=RuntimeCorrelation(run_id=str(response.run_id)),
    )
    normalized = LegacyHubResponseAdapter().adapt(response, source_information=source)
    assert normalized.completeness.status == CompletenessStatus.COMPLETE
    assert normalized.completeness.reasons == ()
    assert normalized.raw_evidence.status == RawEvidenceStatus.LEGACY_EPHEMERAL
    assert normalized.content == (part,)
    with pytest.raises(TypeError, match="unsupported response item"):
        LegacyHubResponseAdapter().adapt(
            response.model_copy(update={"items": [object()]}), source_information=source,
        )
    with pytest.raises(ValueError):
        LegacyHubResponseAdapter().adapt(
            response.model_copy(update={"items": []}), source_information=source,
        )
    inbound = event.model_copy(update={"payload": event.payload.model_copy(update={
        "content": [AttachmentContentPart(attachment=item.attachment)],
    })})
    assert LegacyInboundEventAdapter().adapt(inbound).content[0].kind == "attachment"


def test_ordinary_outbound_attachments_keep_the_existing_memory_contract():
    event = message_event("ordinary-attachment")
    item = _attachment()
    item = item.model_copy(update={"attachment": item.attachment.model_copy(update={"metadata": {}})})
    response = HubResponse(
        run_id=new_run_id(), inbound_event_id=event.event_id, sequence=1,
        kind=HubResponseKind.FINAL, reply_target=event.reply_target, items=[item],
    )
    part = LegacyHubResponseAdapter._content_part(response, 0, item)
    assert part.kind == "attachment"
    assert part.media_type == "image"
    assert "private" not in part.model_dump_json()


def test_model_artifact_metadata_cannot_claim_a_host_selected_meme():
    item = project_llm_artifacts([MediaAsset(
        media_type="image", sources=[MediaSource(kind=MediaSourceType.URL, value="https://example.invalid/image.png")],
        metadata={"meme": _attachment().attachment.metadata["meme"], "ordinary": "kept"},
    )])[0]
    assert "meme" not in item.attachment.metadata
    assert item.attachment.metadata["ordinary"] == "kept"
