from __future__ import annotations

import threading
import time
from dataclasses import replace

import pytest

from core.beichen_hub.agent.request_builder import build_agent_request
from core.beichen_hub.capabilities.public_web import PublicWebProvider
from core.beichen_hub.connectors.napcat import NapCatQQConnector
from core.beichen_hub.connectors.native import (
    NativeInteractionConnector, bind_native_expression_reply, native_expression_reply_supported,
)
from core.beichen_hub.contracts import (
    AssistantMessageItem, CapabilityCatalogSnapshot, HubRunStatus, InteractionKind, ModelNextAction, ModelOutput,
    OutputVisibility, PromptModuleId, StatusMessageItem, SubmissionResult,
    new_invocation_id, new_run_id, new_wait_id,
)
from core.beichen_hub.conversation_expression import join_native_expression_body, native_expression_as_plain_text
from core.beichen_hub.memes.commands import extract
from core.beichen_hub.prompting import JsonPersonaStateStore, PromptManager
from core.beichen_hub.public_web import PUBLIC_WEB_CAPABILITY, PUBLIC_WEB_TOOL
from core.beichen_hub.sequence_protocol.guidance import YICHEN_OPERATING_GUIDE_ID
from core.beichen_hub.sequence_protocol.guidance_reader import (
    LOCAL_EXPRESSION_GUIDE_PURPOSE, StandardGuidanceReader,
)
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime, SidecarRoots
from core.beichen_hub.sidecar_protocol import SidecarRequest
from core.llm_core import ChatOutput, LLMRoute, MediaAsset, MediaSource, MediaSourceType, TextOutputItem, UsageInfo
from core.llm_core.llm_manager import LLMManager
from core.llm_core.remote_call.base import ProviderResult
from core.shared.conversation_expression import EXPRESSION_GUIDE, EXPRESSION_HINT

from .test_sequence_owned_async import graph  # noqa: F401
from .test_sidecar_application import (
    CaptureResponder, _pin_test_primary_chat, _start_with_trusted_activity_host,
    conversation_request, resource_fixture,
)


_SCOPE = {
    "owner_id": "person-01", "principal_id": "a" * 64, "workspace_id": "workspace-01",
    "desktop_session_id": "session-01", "desktop_worker_generation": 1,
}
_CHART = '```yc1\n{"type":"bar","values":{"A":3,"B":5}}\n```'
_HINT_SOURCE = "runtime:channel:native_conversation_expression"


def _native_event(*, run_id=None, observer=False, operator_request=None):
    connector = NativeInteractionConnector()
    captured = []

    def capture(event):
        captured.append(event)
        return SubmissionResult(event_id=event.event_id, run_id=run_id or new_run_id(),
                                accepted=True, current_status=HubRunStatus.QUEUED)

    args = dict(text="Hello", session_id=_SCOPE["desktop_session_id"], actor_id=_SCOPE["owner_id"],
                workspace_id=_SCOPE["workspace_id"], event_submitter=capture,
                channel_id="test-channel", model_id="test-model",
                trusted_host_scope={**_SCOPE, **({"vision_observer": True} if observer else {})})
    if operator_request:
        args["trusted_host_scope"]["host_command_operator"] = True
        args["external_event_id"] = operator_request
    if run_id is None:
        connector.submit_text(None, **args)
    else:
        connector.submit_interaction(None, **args, run_id=run_id, interaction_id=new_wait_id(),
                                     interaction_kind=InteractionKind.INPUT)
    return captured[0]


def _qq_event():
    connector = NapCatQQConnector()
    return connector.bridge.to_inbound_event(connector.information_from_onebot_event({
        "time": 1_700_000_000, "self_id": 123456, "post_type": "message", "message_type": "private",
        "sub_type": "friend", "message_id": 567, "user_id": 234567,
        "message": [{"type": "text", "data": {"text": "Hello"}}],
    }))


def test_expression_hint_follows_confirmed_root_and_actual_reply_route(tmp_path):
    manager = PromptManager(persona_store=JsonPersonaStateStore(tmp_path / "persona.json"))
    run_id = new_run_id()
    default_native = _native_event()
    root = bind_native_expression_reply(default_native)
    interaction = bind_native_expression_reply(_native_event(run_id=run_id))
    qq = _qq_event()
    observer = bind_native_expression_reply(_native_event(observer=True))
    redirected = interaction.model_copy(update={"reply_target": qq.reply_target})
    assert root.reply_target != default_native.reply_target
    assert native_expression_reply_supported(root, target=interaction.reply_target)

    for original, trigger, enabled in (
        (root, root, True),
        (root, interaction, True),
        (root, redirected, False),
        (qq, interaction, False),
        (qq, qq, False),
        (default_native, default_native, False),
        (observer, observer, False),
    ):
        assembly = manager.assemble(root_event=original, trigger_event=trigger, run_id=run_id,
                                    invocation_id=new_invocation_id())
        request = build_agent_request(root_event=original, run_id=run_id, assembly=assembly,
                                      model_route=LLMRoute(channel_id="test-channel", model_id="test-model"))
        system = request.input.messages[0].content[0].text
        module = next(module for module in assembly.snapshot.modules if module.module_id == PromptModuleId.OUTPUT_PROTOCOL)
        assert (_HINT_SOURCE in module.sources) is enabled
        assert system.count(EXPRESSION_HINT) == int(enabled)
        assert ('"type":"media","ref":' in system) is enabled
        # A tool-free route can still express itself, without an invented guide tool.
        assert "beichen_sequence_read_guide" not in system
        assert PUBLIC_WEB_TOOL not in system


def test_public_web_hint_and_catalog_follow_native_operator_through_approval(tmp_path):
    class NativeWebCatalog:
        def snapshot(self, work_mode, control_mode):
            return CapabilityCatalogSnapshot.create(
                generation=2, work_mode_id=work_mode.definition.mode_id, control_mode=control_mode,
                capabilities=[entry.definition for entry in PublicWebProvider(None).load()],
            )

    manager = PromptManager(persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
                            tool_navigation_provider=NativeWebCatalog())
    run = new_run_id()
    root = bind_native_expression_reply(_native_event(operator_request="conversation-initial"))
    reply = bind_native_expression_reply(_native_event(run_id=run, operator_request="conversation-resumed"))
    unprivileged = bind_native_expression_reply(_native_event())
    observer = bind_native_expression_reply(_native_event(observer=True))
    qq = _qq_event()
    catalog_hashes = set()
    for original, trigger, flags, enabled in (
        (root, root, {}, True), (root, reply, {}, True),
        (unprivileged, unprivileged, {}, False), (qq, qq, {}, False), (root, qq, {}, False),
        (observer, observer, {}, False), (root, root, {"auxiliary_attention": True}, False),
        (root, root, {"managed_child": True}, False),
    ):
        assembly = manager.assemble(root_event=original, trigger_event=trigger, run_id=run,
                                    invocation_id=new_invocation_id(), **flags)
        catalog = assembly.capability_catalog
        assert (PUBLIC_WEB_CAPABILITY in catalog.provider_capability_ids) is enabled
        output = next(m for m in assembly.snapshot.modules if m.module_id == PromptModuleId.OUTPUT_PROTOCOL)
        assert (PUBLIC_WEB_TOOL in output.rendered_content) is enabled
        if enabled:
            catalog_hashes.add(catalog.catalog_hash)
    assert len(catalog_hashes) == 1


def test_foundation_guide_projection_cannot_be_discovered_or_read_by_other_channels(graph):
    root = bind_native_expression_reply(_native_event())
    qq = _qq_event()
    args = {"guide_id": YICHEN_OPERATING_GUIDE_ID, "purpose": LOCAL_EXPRESSION_GUIDE_PURPOSE}
    native = graph.call("beichen_sequence_read_guide", args, graph.context(root)).output
    public = graph.call("beichen_sequence_read_guide", args, graph.context(qq)).output
    relayed = graph.call("beichen_sequence_read_guide", args, replace(graph.context(root), trigger_event=qq)).output
    assert native["read_only"] and native["complete"] and native["resolution"] == "known_purpose"
    assert EXPRESSION_GUIDE in native["content"]
    assert public == StandardGuidanceReader().read(**args)
    assert relayed == public
    assert public["resolution"] == "unknown_purpose_index" and "yc1" not in public["content"]
    assert set(native) == set(public) and native["definition_hash"] != public["definition_hash"]


@pytest.mark.parametrize("example", [
    '````markdown\n' + _CHART + '\n````',
    '    ' + _CHART.replace('\n', '\n    '),
    '> ' + _CHART.replace('\n', '\n> '),
    '- item\n  ' + _CHART.replace('\n', '\n  '),
    '```yc1something\n{}\n```',
    '``` yc1\n{}\n```',
    '` ```yc1 `{not a fence}',
])
def test_plain_expression_projection_keeps_nonactivating_examples_literal(example):
    assert native_expression_as_plain_text(example) == example


def test_plain_expression_projection_keeps_nearby_text_and_never_speaks_incomplete_source():
    body = 'Before\u2028same line\r\n' + _CHART.replace('\n', '\r\n') + '\r\nAfter'
    plain = native_expression_as_plain_text(body)
    assert plain.startswith('Before\u2028same line\r\n') and plain.endswith('\nAfter')
    assert '{' not in plain and '```' not in plain
    assert '{' not in native_expression_as_plain_text('Before\n```yc1\n{"partial":true}')


def test_native_expression_body_never_joins_across_status_or_internal_text():
    for boundary in (
        StatusMessageItem(content="progress", visibility=OutputVisibility.PUBLIC),
        AssistantMessageItem(content="internal", visibility=OutputVisibility.INTERNAL),
    ):
        output = ModelOutput(
            invocation_id=new_invocation_id(), next_action=ModelNextAction.FINAL,
            items=[AssistantMessageItem(content="```y"), boundary, AssistantMessageItem(content=_CHART[4:])],
        )
        assert join_native_expression_body(output) is output


def test_native_submit_hint_is_single_round_and_source_is_never_a_cue_or_voice(tmp_path, monkeypatch):
    chunks = (
        "Before\n\n" + _CHART + "\n\n``",
        '`yc1\n{"channel":"ai_avatar","action":"desktop_pet.jump"}\n',
        '/表情 分类:示例\n',
        '```\n\n{"channel":"ai_avatar","action":"desktop_pet.wave"}\nAfter',
    )
    body = "".join(chunks)
    visible = body.replace('{"channel":"ai_avatar","action":"desktop_pet.wave"}\n', '')
    assert extract(body) == [{"kind": "text", "text": body}]
    prompts = []
    synthesized = []
    adapter_factory = LLMManager._create_adapter

    def create_adapter(manager, channel):
        adapter = adapter_factory(manager, channel)
        if channel.adapter == "test_placeholder":
            def reply(request, progress=None, resume_state=None):
                prompts.append(request.input.messages[0].content[0].text)
                return ProviderResult(
                    data=ChatOutput(items=[TextOutputItem(text=text) for text in chunks], finish_reason="stop",
                                    provider_response_id="native-expression").to_event_data(),
                    usage=UsageInfo(input_tokens=1, output_tokens=5, total_tokens=6),
                )

            adapter.execute = reply
        return adapter

    monkeypatch.setattr(LLMManager, "_create_adapter", create_adapter)
    roots = SidecarRoots.resolve(str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources")))
    _pin_test_primary_chat(roots)
    sidecar = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(sidecar)
    try:
        app = sidecar.application
        assert app is not None
        app.framework_channel.settings.update({
            "expected_revision": 0, "group_require_trigger": True, "group_regex_triggers": [],
            "tts_reply_policy": "always_voice",
        })
        audio = roots.data_root / "artifacts" / "expression-reply.wav"
        audio.parent.mkdir(parents=True, exist_ok=True)
        audio.write_bytes(b"RIFF\x24\x00\x00\x00WAVE")

        def synthesize(text, **_kwargs):
            synthesized.append(text)
            return MediaAsset(media_type="audio", filename=audio.name, sources=[MediaSource(
                kind=MediaSourceType.LOCAL_PATH, value=str(audio), mime_type="audio/wav",
            )])

        monkeypatch.setattr(app.speech, "synthesize", synthesize)
        live_events = []
        monkeypatch.setattr(app.runtime.live_conversation, "_observer", live_events.append)
        base = conversation_request("native-expression")
        activity = base.payload["activity_context"]
        activity["projection"]["fields"] = [
            {"key": "ai_avatar.mode", "value": {"type": "string", "value": "desktop_pet"}},
            {"key": "ai_avatar.control_profile", "value": {"type": "string", "value": "desktop_pet.codex_v2"}},
        ]
        request = SidecarRequest(base.request_id, "conversation.submit", base.trace, {
            **base.payload, "beichen_trusted_host_scope": _SCOPE, "speech_output": True,
            "speech_voice_id": "speaker-01",
        }, base.max_output_bytes)
        submitted = CaptureResponder()
        sidecar.handle(request, submitted, threading.Event())
        assert submitted.failure is None and submitted.result["accepted"]
        frames = list(submitted.events)
        poll = SidecarRequest("expression-poll", "conversation.poll", base.trace,
                              {"request_id": request.request_id}, base.max_output_bytes)
        deadline = time.monotonic() + 5
        while True:
            responder = CaptureResponder()
            sidecar.handle(poll, responder, threading.Event())
            frames.extend(responder.events)
            assert responder.failure is None and responder.result is not None
            if responder.result["status"] == "completed":
                break
            assert responder.result["status"] == "pending" and time.monotonic() < deadline
            time.sleep(.02)
        assert len(prompts) == 1 and prompts[0].count(EXPRESSION_HINT) == 1
        assert LOCAL_EXPRESSION_GUIDE_PURPOSE in prompts[0]
        body_frames = [item["text"] for event, item in frames if event == "delta" and item.get("kind") == "text"]
        actions = [item["text"] for event, item in frames if event == "status" and item.get("kind") == "ai_avatar_action"]
        assert "".join(body_frames) == visible
        assert actions == ['{"channel":"ai_avatar","action":"desktop_pet.wave"}']
        [spoken] = synthesized
        [bubble] = [item["text"] for item in live_events if item["role"] == "assistant"]
        assert spoken == bubble and spoken.startswith("Before") and spoken.endswith("After")
        assert not any(marker in spoken for marker in ("```", "{", "desktop_pet.jump", "/表情"))
        history = sidecar.conversation_history.list_messages(
            workspace_id=_SCOPE["workspace_id"], actor_id=_SCOPE["owner_id"],
            session_id=_SCOPE["desktop_session_id"],
        )
        assert history["messages"][-1]["text"] == visible
    finally:
        sidecar.stop()
