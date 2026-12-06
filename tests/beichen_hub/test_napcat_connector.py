import json
import threading
import time

import pytest

from core.beichen_hub import (
    AssetRef,
    AttachmentLocator,
    AttachmentLocatorKind,
    AttachmentMediaType,
    AttachmentReference,
    BeichenHubRuntime,
    CommandRoutingProcessor,
    EventType,
    HubRuntimeConfig,
    HubRuntimeError,
    HubRunStatus,
    InformationType,
    OutputType,
    PayloadPart,
    PayloadPartType,
    ReplyPolicy,
    RunDirective,
    RunDirectiveKind,
    RuntimeStateConfig,
    RuntimeStateService,
    StandardOutputAction,
    StandardTarget,
    StandardTargetKind,
    XingshiConfig,
    XingshiGraphService,
)
from core.beichen_hub.experience_journal import (
    ExperienceJournalConfig,
    ExperienceJournalService,
)
from core.beichen_hub.information_control import InformationControlService
from core.beichen_hub.information_control.state import InformationRecordStatus
from core.beichen_hub.runtime_evidence import RuntimeEvidenceService
from core.beichen_hub.connectors import (
    ConnectorRuntimeBridge,
    NapCatContentSafetyConfig,
    NapCatOutboundTarget,
    NapCatRateLimitConfig,
    NapCatQQConnector,
    NapCatQQSettings,
    NapCatReplyConfig,
    NapCatSegmentationConfig,
    NapCatSettingsCorruptError,
    NapCatSettingsRevisionConflictError,
    NapCatSettingsStore,
    NapCatSpeechConfig,
    NapCatWhitelistConfig,
    NapCatWorkModeOverride,
)
from core.beichen_hub.contracts import new_invocation_id, new_run_id
from core.beichen_hub.prompting.modules.task_context import render_task_context


def _start_information_services(tmp_path):
    runtime_state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime"))
    )
    journal = ExperienceJournalService(
        config=ExperienceJournalConfig(data_directory=str(tmp_path / "journal"))
    )
    runtime_state.start()
    journal.start()
    information = InformationControlService(
        runtime_state.information_control,
        journal,
    )
    information.start()
    return runtime_state, journal, information


def test_napcat_uses_astrbot_reverse_websocket_defaults() -> None:
    connector = NapCatQQConnector()

    manifest = connector.manifest()

    assert connector.reverse_ws.host == "0.0.0.0"
    assert connector.reverse_ws.port == 6199
    assert connector.reverse_ws.path == "/ws"
    assert manifest.frontend_fields["reverse_websocket"]["astrbot_compatible"]
    assert manifest.frontend_fields["reverse_websocket"]["url_hint"] == (
        "ws://<host>:6199/ws"
    )
    assert "identity" not in manifest.frontend_fields
    assert PayloadPartType.VIDEO in manifest.supported_modalities


def test_napcat_outbound_targets_remain_explicit_after_legacy_identity_removal(
    tmp_path,
) -> None:
    store = NapCatSettingsStore(
        tmp_path / "napcat_qq_settings.json",
        route_provider=lambda: [],
    )
    saved = store.update(
        {
            "outbound_targets": [
                {
                    "target_kind": "private",
                    "target_id": " 30001 ",
                    "label": " 猫咪本人 ",
                    "enabled": True,
                    "revision": 3,
                },
                {
                    "target_kind": "group",
                    "target_id": "20001",
                    "label": "测试群",
                    "enabled": False,
                    "revision": 2,
                }
            ],
        }
    )

    assert "identity" not in saved["settings"]
    assert saved["settings"]["outbound_targets"] == [
        NapCatOutboundTarget(
            target_kind="private",
            target_id="30001",
            label="猫咪本人",
            revision=3,
        ).model_dump(mode="json"),
        NapCatOutboundTarget(
            target_kind="group",
            target_id="20001",
            label="测试群",
            enabled=False,
            revision=2,
        ).model_dump(mode="json")
    ]
    assert "10001" not in {
        item["target_id"] for item in saved["settings"]["outbound_targets"]
    }
    assert store.load().outbound_targets == [
        NapCatOutboundTarget(
            target_kind="private",
            target_id="30001",
            label="猫咪本人",
            revision=3,
        ),
        NapCatOutboundTarget(
            target_kind="group",
            target_id="20001",
            label="测试群",
            enabled=False,
            revision=2,
        ),
    ]


@pytest.mark.parametrize(
    "outbound_targets",
    [
        [
            {
                "target_kind": "private",
                "target_id": "not-a-qq",
                "label": "非法号码",
            }
        ],
        [
            {
                "target_kind": "group",
                "target_id": "20001",
                "label": "   ",
            }
        ],
        [
            {
                "target_kind": "private",
                "target_id": "30001",
                "label": "本人",
            },
            {
                "target_kind": "private",
                "target_id": "30001",
                "label": "重复本人",
            },
        ],
    ],
)
def test_napcat_outbound_targets_reject_invalid_or_duplicate_rows(
    tmp_path,
    outbound_targets,
) -> None:
    store = NapCatSettingsStore(
        tmp_path / "napcat_qq_settings.json",
        route_provider=lambda: [],
    )

    with pytest.raises(ValueError):
        store.update({"outbound_targets": outbound_targets})

    assert store.load().outbound_targets == []


def test_napcat_speech_uses_fixed_operation_profiles_and_reads_legacy_routes() -> None:
    speech = NapCatSpeechConfig()
    explicit_null = NapCatSpeechConfig.model_validate(
        {
            "stt_channel_id": None,
            "stt_model_id": None,
            "tts_channel_id": None,
            "tts_model_id": None,
        }
    )
    legacy = NapCatSpeechConfig.model_validate(
        {
            "stt_provider_id": "local_speech",
            "stt_channel_id": "local_speech",
            "stt_model_id": "mock_stt",
            "tts_provider_id": "mock",
            "tts_channel_id": "mock_speech",
            "tts_model_id": "mock_tts",
        }
    )

    assert speech.stt_channel_id is None
    assert speech.stt_model_id is None
    assert speech.tts_channel_id is None
    assert speech.tts_model_id is None
    assert explicit_null.stt_channel_id is None
    assert explicit_null.tts_channel_id is None
    assert legacy.stt_channel_id == "local_stt"
    assert legacy.stt_model_id == "sensevoice_zh_int8"
    assert legacy.tts_channel_id == "local_tts"
    assert legacy.tts_model_id == "vits_aishell3_zh_int8"
    assert speech.stt_operation_profile_id == "stt"
    assert speech.tts_operation_profile_id == "tts"
    assert "stt_channel_id" not in legacy.model_dump(mode="json")
    assert "tts_model_id" not in legacy.model_dump(mode="json")

    connector_settings = NapCatQQSettings(
        channel_id="legacy-channel",
        model_id="legacy-model",
    )
    serialized = connector_settings.model_dump(mode="json")
    assert "channel_id" not in serialized
    assert "model_id" not in serialized


def test_napcat_settings_discards_persisted_legacy_permission_fields(tmp_path) -> None:
    path = tmp_path / "napcat_qq_settings.json"
    path.write_text(
        json.dumps(
            {
                "bot_qq": "30003",
                "identity": {"secondary_admin_ids": ["20001", "20002"]},
                "whitelist": {
                    "enabled": True,
                    "allowed_ids": ["10001"],
                    "admin_group_bypass": True,
                    "admin_private_bypass": True,
                },
                "reply": {"refused_qq_ids": ["20002"]},
            }
        ),
        encoding="utf-8",
    )
    store = NapCatSettingsStore(path, route_provider=lambda: [])

    loaded = store.load()
    assert loaded.whitelist == NapCatWhitelistConfig(
        enabled=True,
        allowed_ids=["10001"],
    )
    assert loaded.reply.refused_qq_ids == ["20002"]
    assert "identity" not in loaded.model_dump(mode="json")

    saved = store.update({"bot_qq": "30004"})
    persisted = json.loads(path.read_text(encoding="utf-8"))
    assert saved["settings"]["bot_qq"] == "30004"
    assert "identity" not in persisted
    assert "admin_group_bypass" not in persisted["whitelist"]
    assert "admin_private_bypass" not in persisted["whitelist"]


@pytest.mark.parametrize(
    "payload, legacy_field",
    [
        ({"identity": {"core_admin_ids": ["10001"]}}, "identity"),
        ({"admin_ids": ["10001"]}, "admin_ids"),
        (
            {"whitelist": {"admin_group_bypass": True}},
            "whitelist.admin_group_bypass",
        ),
        (
            {"whitelist": {"admin_private_bypass": True}},
            "whitelist.admin_private_bypass",
        ),
    ],
)
def test_napcat_settings_rejects_new_legacy_permission_payloads(
    tmp_path,
    payload,
    legacy_field,
) -> None:
    store = NapCatSettingsStore(
        tmp_path / "napcat_qq_settings.json",
        route_provider=lambda: [],
    )

    with pytest.raises(ValueError, match=legacy_field):
        store.update(payload)


@pytest.mark.parametrize(
    ("contents", "reason"),
    [
        ("{", "invalid_json"),
        ("[]", "invalid_document"),
        (json.dumps({"admin_ids": ["20002"]}), "invalid_schema"),
        (json.dumps({"work_mode_id": 0}), "invalid_schema"),
    ],
)
def test_napcat_existing_corrupt_settings_are_not_replaced(
    tmp_path,
    contents,
    reason,
) -> None:
    path = tmp_path / "napcat_qq_settings.json"
    path.write_text(contents, encoding="utf-8")
    store = NapCatSettingsStore(path, route_provider=lambda: [])

    with pytest.raises(NapCatSettingsCorruptError) as error:
        store.load()
    assert error.value.code == "beichen.napcat_settings.corrupt"
    assert error.value.reason == reason
    assert path.read_text(encoding="utf-8") == contents

    with pytest.raises(NapCatSettingsCorruptError):
        store.update({"bot_qq": "30003"})
    assert path.read_text(encoding="utf-8") == contents


def test_napcat_existing_unreadable_settings_raise_a_typed_error(tmp_path) -> None:
    path = tmp_path / "napcat_qq_settings.json"
    path.mkdir()
    store = NapCatSettingsStore(path, route_provider=lambda: [])

    with pytest.raises(NapCatSettingsCorruptError) as error:
        store.load()
    assert error.value.reason == "unreadable"
    with pytest.raises(NapCatSettingsCorruptError):
        store.update({"bot_qq": "30003"})
    assert path.is_dir()


def test_napcat_settings_candidates_commit_and_restore_without_overwrite(tmp_path) -> None:
    path = tmp_path / "napcat_qq_settings.json"
    store = NapCatSettingsStore(path, route_provider=lambda: [])
    baseline = store.snapshot()
    candidate = store.prepare_update(
        {
            "bot_qq": "30003",
            "reply": {"refused_qq_ids": ["20002"]},
        }
    )

    assert baseline.exists is False
    assert not path.exists()
    assert candidate.base_revision == baseline.revision
    committed = store.commit(candidate)
    assert path.exists()
    assert committed["revision"] == candidate.revision
    assert committed["settings"]["reply"]["refused_qq_ids"] == ["20002"]

    with pytest.raises(NapCatSettingsRevisionConflictError):
        store.commit(candidate)

    restored = store.restore(baseline, expected_revision=candidate.revision)
    assert restored["revision"] == baseline.revision
    assert not path.exists()


def test_napcat_speech_profiles_save_without_connector_model_routes(tmp_path) -> None:
    path = tmp_path / "napcat_qq_settings.json"
    store = NapCatSettingsStore(
        path,
        route_provider=lambda: [
            {
                "provider_id": "local",
                "channel_id": "local_stt",
                "model_id": "sensevoice_zh_int8",
                "display_name": "SenseVoice 中文识别",
                "enabled": True,
                "operations": ["speech_to_text"],
            },
            {
                "provider_id": "local",
                "channel_id": "local_tts",
                "model_id": "vits_aishell3_zh_int8",
                "display_name": "AISHELL-3 中文合成",
                "enabled": True,
                "operations": ["text_to_speech"],
            },
        ],
    )

    payload = store.get()
    assert payload["speech_models"]["stt"][0]["model_id"] == ("sensevoice_zh_int8")
    assert any(
        item["model_id"] == "vits_aishell3_zh_int8"
        for item in payload["speech_models"]["tts"]
    )

    saved = store.update(
        {
            "speech": {
                "stt_enabled": True,
                "stt_provider_id": "local",
                "stt_channel_id": "local_stt",
                "stt_model_id": "sensevoice_zh_int8",
                "stt_language": "zh-CN",
                "record_allowed_roots": [str(tmp_path)],
                "tts_enabled": True,
                "tts_provider_id": "local",
                "tts_channel_id": "local_tts",
                "tts_model_id": "vits_aishell3_zh_int8",
                "tts_voice_id": "speaker-21",
                "tts_audio_format": "wav",
                "tts_dual_output": False,
            }
        }
    )

    speech = saved["settings"]["speech"]
    assert speech["stt_provider_id"] == "local"
    assert speech["record_allowed_roots"] == [str(tmp_path)]
    assert speech["tts_provider_id"] == "local"
    assert speech["stt_operation_profile_id"] == "stt"
    assert speech["tts_operation_profile_id"] == "tts"
    assert "stt_channel_id" not in speech
    assert "stt_model_id" not in speech
    assert "tts_channel_id" not in speech
    assert "tts_model_id" not in speech
    assert speech["tts_voice_id"] == "speaker-21"
    assert speech["tts_audio_format"] == "wav"


def test_napcat_speech_save_reload_supports_stt_and_tts_together(tmp_path) -> None:
    path = tmp_path / "napcat_qq_settings.json"
    store = NapCatSettingsStore(path, route_provider=lambda: [])

    saved = store.update(
        {
            "speech": {
                "stt_enabled": True,
                "record_allowed_roots": [str(tmp_path)],
                "tts_enabled": True,
                "tts_dual_output": False,
            }
        }
    )

    assert saved["settings"]["speech"]["stt_enabled"] is True
    assert saved["settings"]["speech"]["tts_enabled"] is True
    reloaded = store.load().speech
    assert reloaded.stt_enabled is True
    assert reloaded.record_allowed_roots == [str(tmp_path)]
    assert reloaded.tts_enabled is True
    assert reloaded.tts_dual_output is False


def test_napcat_tts_can_be_saved_without_an_stt_cache_root(tmp_path) -> None:
    store = NapCatSettingsStore(
        tmp_path / "napcat_qq_settings.json",
        route_provider=lambda: [],
    )

    store.update(
        {
            "speech": {
                "stt_enabled": False,
                "record_allowed_roots": [],
                "tts_enabled": True,
            }
        }
    )

    reloaded = store.load().speech
    assert reloaded.stt_enabled is False
    assert reloaded.record_allowed_roots == []
    assert reloaded.tts_enabled is True


def test_napcat_stt_without_local_fallback_root_persists(tmp_path) -> None:
    path = tmp_path / "napcat_qq_settings.json"
    store = NapCatSettingsStore(path, route_provider=lambda: [])
    store.update(
        {
            "speech": {
                "stt_enabled": False,
                "record_allowed_roots": [],
                "tts_enabled": True,
            }
        }
    )
    saved = store.update(
        {
            "speech": {
                "stt_enabled": True,
                "record_allowed_roots": [],
            }
        }
    )

    assert saved["settings"]["speech"]["stt_enabled"] is True
    reloaded = store.load().speech
    assert reloaded.stt_enabled is True
    assert reloaded.record_allowed_roots == []
    assert reloaded.tts_enabled is True


def test_napcat_stt_can_use_exported_audio_without_local_fallback_root(tmp_path) -> None:
    store = NapCatSettingsStore(
        tmp_path / "napcat_qq_settings.json",
        route_provider=lambda: [
            {
                "provider_id": "local",
                "channel_id": "local_stt",
                "model_id": "sensevoice_zh_int8",
                "enabled": True,
                "operations": ["speech_to_text"],
            }
        ],
    )

    saved = store.update(
        {
            "speech": {
                "stt_enabled": True,
                "stt_channel_id": "local_stt",
                "stt_model_id": "sensevoice_zh_int8",
            }
        }
    )

    assert saved["settings"]["speech"]["stt_enabled"] is True
    assert saved["settings"]["speech"]["record_allowed_roots"] == []


def test_napcat_maps_onebot_group_message_to_standard_information() -> None:
    connector = NapCatQQConnector()
    event = {
        "post_type": "message",
        "message_type": "group",
        "message_id": 42,
        "group_id": 10001,
        "user_id": 20002,
        "self_id": 30003,
        "sender": {"user_id": 20002, "card": "Tester"},
        "message": [
            {"type": "at", "data": {"qq": "30003"}},
            {"type": "text", "data": {"text": "  draw this "}},
            {
                "type": "image",
                "data": {
                    "file": "image.jpg",
                    "url": "https://example.invalid/image.jpg",
                },
            },
        ],
    }

    information = connector.information_from_onebot_event(
        event,
        channel_id="local_placeholder",
        model_id="local_all",
    )

    assert information.connector_id == "napcat.qq.main"
    assert information.target.kind == StandardTargetKind.GROUP_SESSION
    assert information.routing_policy.session_id == "qq:group:10001"
    assert information.source.external_event_id == "42"
    assert [part.part_type for part in information.payload_parts] == [
        PayloadPartType.MENTION,
        PayloadPartType.TEXT,
        PayloadPartType.IMAGE,
    ]
    assert information.information_type == InformationType.MESSAGE
    assert information.reply_policy == ReplyPolicy.SHOULD_REPLY
    assert information.direct_user_interaction is True
    assert information.routing_policy.model_route is None
    inbound = ConnectorRuntimeBridge().to_inbound_event(information)
    assert inbound.direct_user_interaction is True
    assert inbound.execution is not None
    assert inbound.execution.model_route is None


def test_legacy_napcat_task_context_excludes_raw_platform_payload() -> None:
    connector = NapCatQQConnector()
    inbound = ConnectorRuntimeBridge().to_inbound_event(
        connector.information_from_onebot_event(
            {
                "post_type": "message",
                "message_type": "group",
                "message_id": 421,
                "group_id": 10001,
                "group_name": "测试群",
                "user_id": 20002,
                "self_id": 30003,
                "sender": {
                    "user_id": 20002,
                    "nickname": "Tester",
                    "card": "Group Tester",
                    "role": "admin",
                },
                "message": [
                    {"type": "at", "data": {"qq": "30003"}},
                    {"type": "text", "data": {"text": "identity"}},
                ],
            },
            channel_id="local_placeholder",
            model_id="local_all",
        )
    )

    context = json.loads(
        render_task_context(
            root_event=inbound,
            trigger_event=inbound,
            run_id=new_run_id(),
            invocation_id=new_invocation_id(),
            work_mode_id=1,
        )
    )

    assert context["actor"]["external_id"] == "20002"
    assert context["actor"]["display_name"] == "Group Tester"
    assert context["session"]["session_id"] == "qq:group:10001"
    assert "external_platform" not in context
    assert context["limitations"] == [
        "legacy_event_without_final_standard_information",
        "source_evidence_excluded",
        "provider_selection_excluded",
    ]


def test_napcat_group_message_without_trigger_stays_a_silent_human_message() -> None:
    connector = NapCatQQConnector()
    event = {
        "post_type": "message",
        "message_type": "group",
        "message_id": 43,
        "group_id": 10001,
        "user_id": 20002,
        "self_id": 30003,
        "sender": {"user_id": 20002, "card": "Tester"},
        "message": [{"type": "text", "data": {"text": "hello group"}}],
    }

    information = connector.information_from_onebot_event(event)
    inbound = ConnectorRuntimeBridge().to_inbound_event(information)

    assert information.information_type == InformationType.MESSAGE
    assert information.reply_policy == ReplyPolicy.NO_REPLY
    assert information.direct_user_interaction is False
    assert information.routing_policy.model_route is None
    assert inbound.event_type == EventType.MESSAGE
    assert inbound.execution is None
    assert inbound.reply_target is None
    assert inbound.direct_user_interaction is False


def test_napcat_refused_qq_id_turns_a_trigger_into_one_silent_decision() -> None:
    connector = NapCatQQConnector(
        settings=NapCatQQSettings(
            channel_id="local_placeholder",
            model_id="local_all",
            bot_qq="30003",
            reply=NapCatReplyConfig(refused_qq_ids=" 20002;20002 "),
        )
    )
    information = connector.information_from_onebot_event(
        {
            "post_type": "message",
            "message_type": "group",
            "message_id": 431,
            "group_id": 10001,
            "user_id": 20002,
            "self_id": 30003,
            "sender": {"user_id": 20002, "card": "Tester"},
            "message": [
                {"type": "at", "data": {"qq": "30003"}},
                {"type": "text", "data": {"text": "请回复"}},
            ],
        }
    )
    inbound = ConnectorRuntimeBridge().to_inbound_event(information)

    assert connector.settings.reply.refused_qq_ids == ["20002"]
    assert information.reply_policy == ReplyPolicy.NO_REPLY
    assert information.reply_decision is not None
    assert information.reply_decision.should_reply is False
    assert information.reply_decision.reason.value == "refused_qq_id"
    assert information.reply_decision.annotation == "已拒收"
    assert information.metadata["napcat_reply"] == (
        information.reply_decision.model_dump(mode="json")
    )
    assert inbound.event_type == EventType.MESSAGE
    assert inbound.reply_target is None
    assert inbound.metadata["inbound_handling_candidate"] == (
        information.reply_decision.model_dump(mode="json")
    )


def test_napcat_refusal_survives_legacy_settings_sanitization(tmp_path) -> None:
    path = tmp_path / "napcat_qq_settings.json"
    path.write_text(
        json.dumps(
            {
                "bot_qq": "30003",
                "identity": {"core_admin_ids": ["20002"]},
                "whitelist": {
                    "admin_group_bypass": True,
                    "admin_private_bypass": True,
                },
                "reply": {"refused_qq_ids": ["20002"]},
            }
        ),
        encoding="utf-8",
    )
    connector = NapCatQQConnector(
        settings=NapCatSettingsStore(path, route_provider=lambda: []).load()
    )

    information = connector.information_from_onebot_event(
        {
            "post_type": "message",
            "message_type": "group",
            "message_id": 433,
            "group_id": 10001,
            "user_id": 20002,
            "self_id": 30003,
            "sender": {"user_id": 20002, "card": "Tester", "role": "admin"},
            "message": [
                {"type": "at", "data": {"qq": "30003"}},
                {"type": "text", "data": {"text": "请回复"}},
            ],
        }
    )

    assert information.reply_policy == ReplyPolicy.NO_REPLY
    assert information.reply_decision is not None
    assert information.reply_decision.annotation == "已拒收"
    assert information.reply_decision.forced_trigger_suppressed is True


def test_napcat_refused_qq_id_can_only_enter_prompt_via_group_random_policy() -> None:
    connector = NapCatQQConnector(
        settings=NapCatQQSettings(
            channel_id="local_placeholder",
            model_id="local_all",
            bot_qq="30003",
            reply=NapCatReplyConfig(
                refused_qq_ids=["20002"],
                group_random_reply_rate=1.0,
                group_regex_triggers=["必须回复"],
                wake_words=["北辰"],
            ),
        )
    )

    information = connector.information_from_onebot_event(
        {
            "post_type": "message",
            "message_type": "group",
            "message_id": 432,
            "group_id": 10001,
            "user_id": 20002,
            "self_id": 30003,
            "sender": {"user_id": 20002, "card": "Tester"},
            "message": [
                {"type": "at", "data": {"qq": "30003"}},
                {"type": "text", "data": {"text": "北辰，必须回复"}},
            ],
        }
    )
    inbound = ConnectorRuntimeBridge().to_inbound_event(information)

    assert information.reply_policy == ReplyPolicy.SHOULD_REPLY
    assert information.reply_decision is not None
    assert information.reply_decision.should_reply is True
    assert information.reply_decision.reason.value == "group_random"
    assert information.direct_user_interaction is False
    assert information.reply_decision.annotation == "已拒收"
    assert information.reply_decision.forced_trigger_suppressed is True
    assert inbound.event_type == EventType.MESSAGE
    assert inbound.execution is not None
    assert inbound.direct_user_interaction is False


def test_napcat_group_record_only_event_is_journaled_without_model(tmp_path) -> None:
    connector = NapCatQQConnector()
    event = ConnectorRuntimeBridge().to_inbound_event(
        connector.information_from_onebot_event(
            {
                "post_type": "message",
                "message_type": "group",
                "message_id": 45,
                "group_id": 10001,
                "user_id": 20002,
                "self_id": 30003,
                "sender": {"user_id": 20002, "card": "Tester"},
                "message": [{"type": "text", "data": {"text": "remember only"}}],
            }
        )
    )

    class RaisingDelegate:
        def process(self, context):
            raise AssertionError("no-reply QQ event reached LLM delegate")

    runtime_state, journal, information = _start_information_services(tmp_path)
    runtime = BeichenHubRuntime(
        processor=CommandRoutingProcessor(
            delegate=RaisingDelegate(),
            prompt_manager=object(),
            prompt_inspection=object(),
        ),
        config=HubRuntimeConfig(coordinator_interval_seconds=0.005),
        repository=runtime_state.run_repository,
        information_control=information,
        logical_work_threads=runtime_state.logical_work_threads,
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(event)
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            if runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED:
                break
            time.sleep(0.02)
        assert runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED

        record = runtime_state.information_control.query(event_id=event.event_id)
        assert record is not None
        assert record.status == InformationRecordStatus.JOURNALED
        items = journal.page(limit=20).items
        assert len(items) == 1
        snapshot = items[0].envelope.content.inline_snapshot
        assert snapshot["category"] == "human_message"
        assert "remember only" in json.dumps(snapshot, ensure_ascii=False)
        assert snapshot["path"]["activity_scope"] == "group:10001"
        with pytest.raises(HubRuntimeError):
            runtime_state.logical_work_threads.thread_for_run(submitted.run_id)
    finally:
        runtime.stop()
        journal.stop()
        runtime_state.stop()


def test_napcat_private_message_always_requires_reply() -> None:
    connector = NapCatQQConnector()
    event = {
        "post_type": "message",
        "message_type": "private",
        "message_id": 44,
        "user_id": 20002,
        "self_id": 30003,
        "sender": {"user_id": 20002, "nickname": "Tester"},
        "message": [{"type": "text", "data": {"text": "hello bot"}}],
    }

    information = connector.information_from_onebot_event(
        event,
        channel_id="local_placeholder",
        model_id="local_all",
    )

    assert information.information_type == InformationType.MESSAGE
    assert information.reply_policy == ReplyPolicy.SHOULD_REPLY
    assert information.target.kind == StandardTargetKind.DIRECT_SESSION
    assert information.routing_policy.session_id == "qq:private:20002"


def test_napcat_outbound_targets_do_not_change_inbound_passive_reply_route() -> None:
    event = _private_event(message_id=440, user_id=20002, text="hello bot")
    base_settings = NapCatQQSettings(
        channel_id="local_placeholder",
        model_id="local_all",
    )
    outbound_settings = NapCatQQSettings(
        channel_id="local_placeholder",
        model_id="local_all",
        outbound_targets=[
            NapCatOutboundTarget(
                target_kind="private",
                target_id="20002",
                label="被动回复测试联系人",
            ),
            NapCatOutboundTarget(
                target_kind="group",
                target_id="10001",
                label="被动回复测试群",
                enabled=False,
            ),
        ],
    )

    baseline_information = NapCatQQConnector(
        settings=base_settings
    ).information_from_onebot_event(event)
    configured_information = NapCatQQConnector(
        settings=outbound_settings
    ).information_from_onebot_event(event)
    bridge = ConnectorRuntimeBridge()
    baseline = bridge.to_inbound_event(baseline_information)
    configured = bridge.to_inbound_event(configured_information)

    assert "authorization" not in configured_information.metadata
    assert "authorization" not in configured_information.actor.metadata
    assert "authorization" not in baseline_information.metadata
    assert "authorization" not in baseline_information.actor.metadata
    assert configured.reply_target == baseline.reply_target
    assert configured.execution == baseline.execution


def test_napcat_runtime_settings_model_rejects_legacy_permission_fields() -> None:
    with pytest.raises(ValueError):
        NapCatQQSettings.model_validate(
            {"identity": {"core_admin_ids": ["10001"]}}
        )
    with pytest.raises(ValueError):
        NapCatQQSettings.model_validate(
            {"whitelist": {"admin_group_bypass": True}}
        )


def test_napcat_whitelist_does_not_bypass_group_admin_role() -> None:
    connector = NapCatQQConnector(
        settings=NapCatQQSettings(
            bot_qq="30003",
            whitelist=NapCatWhitelistConfig(enabled=True),
        )
    )

    information = connector.information_from_onebot_event(
        {
            "post_type": "message",
            "message_type": "group",
            "message_id": 434,
            "group_id": 10001,
            "user_id": 20002,
            "self_id": 30003,
            "sender": {"user_id": 20002, "role": "admin"},
            "message": [{"type": "at", "data": {"qq": "30003"}}],
        }
    )

    assert information.reply_policy == ReplyPolicy.NO_REPLY
    assert information.reply_decision is not None
    assert information.reply_decision.reason.value == "whitelist"


def test_napcat_wake_words_and_work_mode_override_trigger_reply() -> None:
    connector = NapCatQQConnector(
        settings=NapCatQQSettings(
            channel_id="local_placeholder",
            model_id="local_all",
            bot_qq="30003",
            reply=NapCatReplyConfig(
                wake_words=["北辰"],
                group_regex_triggers=[],
            ),
            work_mode_overrides=[
                NapCatWorkModeOverride(target_id="10001", work_mode_id=3)
            ],
        )
    )

    information = connector.information_from_onebot_event(
        {
            "post_type": "message",
            "message_type": "group",
            "message_id": 46,
            "group_id": 10001,
            "user_id": 20002,
            "self_id": 30003,
            "sender": {"user_id": 20002, "card": "Tester"},
            "message": [{"type": "text", "data": {"text": "北辰看看"}}],
        }
    )

    assert information.reply_policy == ReplyPolicy.SHOULD_REPLY
    assert information.direct_user_interaction is True
    assert information.routing_policy.work_mode_id == 3


def test_napcat_configured_group_regex_is_a_direct_user_interaction() -> None:
    connector = NapCatQQConnector(
        settings=NapCatQQSettings(
            bot_qq="30003",
            reply=NapCatReplyConfig(
                wake_words=[],
                group_regex_triggers=[r"^请记录"],
            ),
        )
    )

    information = connector.information_from_onebot_event(
        {
            "post_type": "message",
            "message_type": "group",
            "message_id": 460,
            "group_id": 10001,
            "user_id": 20002,
            "self_id": 30003,
            "sender": {"user_id": 20002, "card": "Tester"},
            "message": [{"type": "text", "data": {"text": "请记录这件事"}}],
        }
    )
    inbound = ConnectorRuntimeBridge().to_inbound_event(information)

    assert information.reply_decision is not None
    assert information.reply_decision.reason.value == "group_regex"
    assert information.direct_user_interaction is True
    assert inbound.direct_user_interaction is True


def test_napcat_ignores_at_all_and_content_safety_for_reply() -> None:
    connector = NapCatQQConnector(
        settings=NapCatQQSettings(
            channel_id="local_placeholder",
            model_id="local_all",
            bot_qq="30003",
        )
    )

    at_all = connector.information_from_onebot_event(
        {
            "post_type": "message",
            "message_type": "group",
            "message_id": 47,
            "group_id": 10001,
            "user_id": 20002,
            "self_id": 30003,
            "sender": {"user_id": 20002, "card": "Tester"},
            "message": [
                {"type": "at", "data": {"qq": "all"}},
                {"type": "at", "data": {"qq": "30003"}},
            ],
        }
    )

    assert at_all.reply_policy == ReplyPolicy.NO_REPLY

    guarded = NapCatQQConnector(
        settings=NapCatQQSettings(
            channel_id="local_placeholder",
            model_id="local_all",
            content_safety=NapCatContentSafetyConfig(
                enabled=True,
                keyword_patterns=["forbidden\\d+"],
            ),
        )
    ).information_from_onebot_event(
        _private_event(message_id=48, user_id=20002, text="forbidden123")
    )

    assert guarded.reply_policy == ReplyPolicy.NO_REPLY
    assert guarded.memory_policy.value == "write"


def test_napcat_rate_limit_only_suppresses_reply_route() -> None:
    connector = NapCatQQConnector(
        settings=NapCatQQSettings(
            channel_id="local_placeholder",
            model_id="local_all",
            rate_limit=NapCatRateLimitConfig(
                enabled=True,
                window_seconds=60,
                max_events=1,
                cooldown_seconds=60,
            ),
        )
    )

    first = connector.information_from_onebot_event(
        _private_event(message_id=201, user_id=20002, text="first")
    )
    second = connector.information_from_onebot_event(
        _private_event(message_id=202, user_id=20002, text="second")
    )

    assert first.reply_policy == ReplyPolicy.SHOULD_REPLY
    assert first.direct_user_interaction is True
    assert first.routing_policy.model_route is None
    assert second.reply_policy == ReplyPolicy.NO_REPLY
    assert second.direct_user_interaction is True
    assert second.memory_policy.value == "write"
    second_inbound = ConnectorRuntimeBridge().to_inbound_event(second)
    assert second_inbound.execution is None
    assert second_inbound.direct_user_interaction is True


def test_napcat_self_message_never_counts_as_direct_activity() -> None:
    connector = NapCatQQConnector(
        settings=NapCatQQSettings(
            bot_qq="30003",
            reply=NapCatReplyConfig(ignore_self_messages=False),
        )
    )

    information = connector.information_from_onebot_event(
        _private_event(message_id=205, user_id=30003, text="self echo")
    )

    assert information.direct_user_interaction is False
    assert ConnectorRuntimeBridge().to_inbound_event(
        information
    ).direct_user_interaction is False


@pytest.mark.parametrize("legacy_value", [True, False])
def test_retired_self_message_option_preserves_context_and_never_triggers(legacy_value):
    reply = NapCatReplyConfig.model_validate({"ignore_self_messages": legacy_value, "wake_words": ["wake"], "group_regex_triggers": ["wake"], "group_random_reply_rate": 1.0, "text_prefix": "kept"})
    assert "ignore_self_messages" not in reply.model_dump()
    assert reply.text_prefix == "kept"
    assert "ignore_self_messages" not in NapCatReplyConfig.model_json_schema()["properties"]
    connector = NapCatQQConnector(settings=NapCatQQSettings(bot_qq="30003", reply=reply))
    for message_type in ("private", "group"):
        own_event = _private_event(message_id=206, user_id=30003, text="wake @机器人")
        other_event = _private_event(message_id=207, user_id=20002, text="wake @机器人")
        if message_type == "group":
            own_event.update(message_type="group", group_id=90009)
            other_event.update(message_type="group", group_id=90009)
        own = connector.information_from_onebot_event(own_event)
        other = connector.information_from_onebot_event(other_event)
        assert own.reply_policy == ReplyPolicy.NO_REPLY
        assert own.memory_policy.value == "write"
        assert own.direct_user_interaction is False
        assert other.reply_policy == ReplyPolicy.SHOULD_REPLY


def test_napcat_rate_limited_group_mention_remains_direct() -> None:
    connector = NapCatQQConnector(
        settings=NapCatQQSettings(
            bot_qq="30003",
            rate_limit=NapCatRateLimitConfig(
                enabled=True,
                window_seconds=60,
                max_events=1,
                cooldown_seconds=60,
            ),
        )
    )

    def mentioned(message_id: int) -> dict:
        return {
            "post_type": "message",
            "message_type": "group",
            "message_id": message_id,
            "group_id": 10001,
            "user_id": 20002,
            "self_id": 30003,
            "sender": {"user_id": 20002, "card": "Tester"},
            "message": [
                {"type": "at", "data": {"qq": "30003"}},
                {"type": "text", "data": {"text": "请回复"}},
            ],
        }

    connector.information_from_onebot_event(mentioned(203))
    limited = connector.information_from_onebot_event(mentioned(204))
    inbound = ConnectorRuntimeBridge().to_inbound_event(limited)

    assert limited.reply_decision is not None
    assert limited.reply_decision.reason.value == "rate_limited"
    assert limited.direct_user_interaction is True
    assert inbound.execution is None
    assert inbound.direct_user_interaction is True


def test_napcat_random_group_reply_is_not_a_direct_user_interaction() -> None:
    connector = NapCatQQConnector(
        settings=NapCatQQSettings(
            bot_qq="30003",
            reply=NapCatReplyConfig(
                group_random_reply_rate=1.0,
                group_regex_triggers=[],
                wake_words=[],
            ),
        )
    )

    information = connector.information_from_onebot_event(
        {
            "post_type": "message",
            "message_type": "group",
            "message_id": 205,
            "group_id": 10001,
            "user_id": 20002,
            "self_id": 30003,
            "sender": {"user_id": 20002, "card": "Tester"},
            "message": [{"type": "text", "data": {"text": "群聊背景消息"}}],
        }
    )
    inbound = ConnectorRuntimeBridge().to_inbound_event(information)

    assert information.reply_decision is not None
    assert information.reply_decision.reason.value == "group_random"
    assert information.direct_user_interaction is False
    assert inbound.execution is not None
    assert inbound.direct_user_interaction is False


def test_napcat_maps_output_action_to_onebot_send_group_msg() -> None:
    connector = NapCatQQConnector()
    action = StandardOutputAction(
        case_id="run_00000000000000000000000000000000",
        connector_id="napcat.qq.main",
        target=StandardTarget(
            kind=StandardTargetKind.GROUP_SESSION,
            target_id="10001",
            address={"group_id": "10001"},
        ),
        output_type=OutputType.SEND_MESSAGE,
        payload_parts=[
            PayloadPart(
                part_type=PayloadPartType.TEXT,
                content="hello qq",
            )
        ],
    )

    payload = connector.onebot_action_from_output(action)

    assert payload == {
        "action": "send_group_msg",
        "params": {
            "group_id": 10001,
            "message": [{"type": "text", "data": {"text": "hello qq"}}],
        },
    }


def test_napcat_maps_media_parts_to_onebot_segments_and_uploads() -> None:
    connector = NapCatQQConnector()
    action = StandardOutputAction(
        case_id="run_00000000000000000000000000000000",
        connector_id="napcat.qq.main",
        target=StandardTarget(
            kind=StandardTargetKind.GROUP_SESSION,
            target_id="10001",
            address={"group_id": "10001"},
        ),
        output_type=OutputType.SEND_MULTIMODAL,
        payload_parts=[
            PayloadPart(
                part_type=PayloadPartType.IMAGE,
                asset_ref=AssetRef(
                    asset_id="img-1",
                    media_type="image",
                    uri="I:/images/generated.png",
                    filename="generated.png",
                ),
            ),
            PayloadPart(
                part_type=PayloadPartType.AUDIO,
                attachment=AttachmentReference(
                    media_type=AttachmentMediaType.AUDIO,
                    filename="voice.wav",
                    locators=[
                        AttachmentLocator(
                            kind=AttachmentLocatorKind.URL,
                            value="https://example.invalid/voice.wav",
                        )
                    ],
                ),
            ),
            PayloadPart(
                part_type=PayloadPartType.FILE,
                asset_ref=AssetRef(
                    asset_id="report",
                    media_type="file",
                    uri="I:/files/report.txt",
                    filename="report.txt",
                ),
            ),
            PayloadPart(
                part_type=PayloadPartType.VIDEO,
                asset_ref=AssetRef(
                    asset_id="video-1",
                    media_type="video",
                    uri="I:/videos/demo.mp4",
                    filename="demo.mp4",
                ),
            ),
            PayloadPart(
                part_type=PayloadPartType.EMOJI,
                content="123",
                metadata={"segment_type": "face"},
            ),
        ],
    )

    actions = connector.onebot_actions_from_output(action)

    assert actions[0] == {
        "action": "send_group_msg",
        "params": {
            "group_id": 10001,
            "message": [
                {
                    "type": "image",
                    "data": {"file": "I:/images/generated.png"},
                },
                {
                    "type": "record",
                    "data": {"file": "https://example.invalid/voice.wav"},
                },
                {
                    "type": "video",
                    "data": {"file": "I:/videos/demo.mp4"},
                },
                {"type": "face", "data": {"id": "123"}},
            ],
        },
    }
    assert actions[1] == {
        "action": "upload_group_file",
        "params": {
            "group_id": 10001,
            "file": "I:/files/report.txt",
            "name": "report.txt",
        },
    }


def test_napcat_output_action_can_at_quote_and_prefix() -> None:
    connector = NapCatQQConnector(
        settings=NapCatQQSettings(
            reply=NapCatReplyConfig(
                at_sender_on_reply=True,
                quote_sender_on_reply=True,
                text_prefix="[北辰] ",
            )
        )
    )
    action = StandardOutputAction(
        case_id="run_00000000000000000000000000000000",
        connector_id="napcat.qq.main",
        target=StandardTarget(
            kind=StandardTargetKind.GROUP_SESSION,
            target_id="10001",
            address={
                "group_id": "10001",
                "actor_id": "20002",
                "reply_to_external_message_id": "42",
            },
        ),
        output_type=OutputType.SEND_MESSAGE,
        payload_parts=[PayloadPart(part_type=PayloadPartType.TEXT, content="hello")],
        metadata={"inbound_event_id": "evt_00000000000000000000000000000000"},
    )

    payload = connector.onebot_action_from_output(action)

    assert payload["params"]["message"][:3] == [
        {"type": "reply", "data": {"id": "42"}},
        {"type": "at", "data": {"qq": "20002"}},
        {"type": "text", "data": {"text": "[北辰] "}},
    ]


def test_napcat_segmented_reply_splits_actions() -> None:
    connector = NapCatQQConnector(
        settings=NapCatQQSettings(
            segmentation=NapCatSegmentationConfig(
                enabled=True,
                text_threshold=5,
            )
        )
    )
    action = StandardOutputAction(
        case_id="run_00000000000000000000000000000000",
        connector_id="napcat.qq.main",
        target=StandardTarget(
            kind=StandardTargetKind.DIRECT_SESSION,
            target_id="20002",
            address={"user_id": "20002"},
        ),
        output_type=OutputType.SEND_MESSAGE,
        payload_parts=[
            PayloadPart(part_type=PayloadPartType.TEXT, content="hello"),
            PayloadPart(part_type=PayloadPartType.TEXT, content="world"),
        ],
    )

    actions = connector.onebot_actions_from_output(action)

    assert len(actions) == 2
    assert all(item["action"] == "send_private_msg" for item in actions)


def test_napcat_generated_tts_voice_is_sent_after_all_text_segments() -> None:
    connector = NapCatQQConnector(
        settings=NapCatQQSettings(
            segmentation=NapCatSegmentationConfig(
                enabled=True,
                text_threshold=5,
            )
        )
    )
    action = StandardOutputAction(
        case_id="run_00000000000000000000000000000000",
        connector_id="napcat.qq.main",
        target=StandardTarget(
            kind=StandardTargetKind.DIRECT_SESSION,
            target_id="20002",
            address={"user_id": "20002"},
        ),
        output_type=OutputType.SEND_MESSAGE,
        payload_parts=[
            PayloadPart(part_type=PayloadPartType.TEXT, content="hello"),
            PayloadPart(part_type=PayloadPartType.TEXT, content="world"),
            PayloadPart(
                part_type=PayloadPartType.VOICE,
                asset_ref=AssetRef(
                    asset_id="tts-test",
                    media_type="audio",
                    uri="I:/tts/reply.wav",
                    filename="reply.wav",
                ),
                metadata={"beichen_generated_tts": True},
            ),
        ],
    )

    actions = connector.onebot_actions_from_output(action)

    assert len(actions) == 3
    assert all(
        item["action"] == "send_private_msg"
        and item["params"]["message"] == [
            {
                "type": "text",
                "data": {"text": expected},
            }
        ]
        for item, expected in zip(actions[:2], ["hello", "world"], strict=True)
    )
    assert actions[-1] == {
        "action": "send_private_msg",
        "params": {
            "user_id": 20002,
            "message": [
                {
                    "type": "record",
                    "data": {"file": "I:/tts/reply.wav"},
                }
            ],
        },
    }


def test_napcat_segmented_reply_groups_adjacent_short_paragraphs() -> None:
    connector = NapCatQQConnector(
        settings=NapCatQQSettings(
            segmentation=NapCatSegmentationConfig(enabled=True, text_threshold=80)
        )
    )

    chunks = connector._split_message(
        [{"type": "text", "data": {"text": "第一段。\n\n第二段，不应为了凑满阈值而合并。"}}]
    )

    assert [[segment["data"]["text"] for segment in chunk] for chunk in chunks] == [
        ["第一段。\n\n第二段，不应为了凑满阈值而合并。"],
    ]


def test_napcat_segmented_reply_merges_heading_with_body_and_drops_markers() -> None:
    connector = NapCatQQConnector(
        settings=NapCatQQSettings(
            segmentation=NapCatSegmentationConfig(enabled=True, text_threshold=80)
        )
    )

    chunks = connector._split_message(
        [
            {
                "type": "text",
                "data": {
                    "text": "开场说明。\n\n## 最后一盏灯\n\n山脚下有一座小村。"
                },
            }
        ]
    )
    texts = [
        segment["data"]["text"]
        for chunk in chunks
        for segment in chunk
        if segment.get("type") == "text"
    ]

    assert texts == ["开场说明。\n\n## 最后一盏灯\n\n山脚下有一座小村。"]
    assert all(text.strip() not in {"##", "---", "**"} for text in texts)


def test_napcat_segmented_reply_drops_blank_and_format_only_text() -> None:
    connector = NapCatQQConnector(
        settings=NapCatQQSettings(
            segmentation=NapCatSegmentationConfig(enabled=True, text_threshold=80)
        )
    )

    chunks = connector._split_message(
        [
            {"type": "text", "data": {"text": "\n##\n---\n***\n"}},
            {"type": "image", "data": {"file": "image.png"}},
        ]
    )

    assert chunks == [[{"type": "image", "data": {"file": "image.png"}}]]


def test_napcat_segmented_reply_drops_standalone_list_markers() -> None:
    connector = NapCatQQConnector(
        settings=NapCatQQSettings(
            segmentation=NapCatSegmentationConfig(enabled=True, text_threshold=80)
        )
    )

    chunks = connector._split_message(
        [{"type": "text", "data": {"text": "1.\n2)\n- [ ]\n正文。"}}]
    )

    assert chunks == [
        [{"type": "text", "data": {"text": "正文。"}}]
    ]


def test_napcat_segmented_reply_does_not_chop_normal_paragraph_at_small_target() -> None:
    connector = NapCatQQConnector(
        settings=NapCatQQSettings(
            segmentation=NapCatSegmentationConfig(enabled=True, text_threshold=6)
        )
    )

    chunks = connector._split_message(
        [{"type": "text", "data": {"text": "甲乙。丙丁。戊己。"}}]
    )

    assert [chunk[0]["data"]["text"] for chunk in chunks] == ["甲乙。丙丁。戊己。"]


def test_napcat_segmented_reply_recognizes_english_sentence_endings() -> None:
    connector = NapCatQQConnector(
        settings=NapCatQQSettings(
            segmentation=NapCatSegmentationConfig(enabled=True, text_threshold=10)
        )
    )

    assert connector._sentences("Value 3.14 is fixed. Next sentence!") == [
        "Value 3.14 is fixed. ",
        "Next sentence!",
    ]


def test_napcat_segmented_reply_hard_splits_only_a_long_sentence() -> None:
    connector = NapCatQQConnector(
        settings=NapCatQQSettings(
            segmentation=NapCatSegmentationConfig(enabled=True, text_threshold=5)
        )
    )

    long_sentence = "a" * 241
    chunks = connector._split_message(
        [{"type": "text", "data": {"text": long_sentence}}]
    )

    assert [chunk[0]["data"]["text"] for chunk in chunks] == ["a" * 240, "a"]


def test_napcat_segmented_reply_keeps_non_text_order_and_prefix_on_first_chunk() -> None:
    connector = NapCatQQConnector(
        settings=NapCatQQSettings(
            reply=NapCatReplyConfig(
                at_sender_on_reply=True,
                quote_sender_on_reply=True,
                text_prefix="[北辰] ",
            ),
            segmentation=NapCatSegmentationConfig(enabled=True, text_threshold=8),
        )
    )
    action = StandardOutputAction(
        case_id="run_00000000000000000000000000000000",
        connector_id="napcat.qq.main",
        target=StandardTarget(
            kind=StandardTargetKind.GROUP_SESSION,
            target_id="10001",
            address={
                "group_id": "10001",
                "actor_id": "20002",
                "reply_to_external_message_id": "42",
            },
        ),
        output_type=OutputType.SEND_MESSAGE,
        payload_parts=[
            PayloadPart(
                part_type=PayloadPartType.TEXT,
                content="第一句很长。第二句。",
            ),
            PayloadPart(
                part_type=PayloadPartType.EMOJI,
                content="123",
                metadata={"segment_type": "face"},
            ),
            PayloadPart(part_type=PayloadPartType.TEXT, content="末尾。"),
        ],
        metadata={"inbound_event_id": "evt_00000000000000000000000000000000"},
    )

    actions = connector.onebot_actions_from_output(action)
    messages = [item["params"]["message"] for item in actions]

    assert messages[0] == [
        {"type": "reply", "data": {"id": "42"}},
        {"type": "at", "data": {"qq": "20002"}},
        {"type": "text", "data": {"text": "[北辰] "}},
        {"type": "text", "data": {"text": "第一句很长。第二句。"}},
        {"type": "face", "data": {"id": "123"}},
    ]
    assert messages[1] == [{"type": "text", "data": {"text": "末尾。"}}]


def test_napcat_segmented_reply_disabled_keeps_original_message() -> None:
    connector = NapCatQQConnector()
    message = [
        {"type": "at", "data": {"qq": "20002"}},
        {"type": "text", "data": {"text": "第一段。\n\n第二段。"}},
        {"type": "image", "data": {"file": "image.png"}},
    ]

    assert connector._split_message(message) == [message]


def test_qq_reply_events_are_journaled_only_when_currently_processed(tmp_path) -> None:
    connector = NapCatQQConnector()
    bridge = ConnectorRuntimeBridge()
    first = bridge.to_inbound_event(
        connector.information_from_onebot_event(
            _private_event(message_id=101, user_id=20001, text="first"),
            channel_id="local_placeholder",
            model_id="local_all",
        )
    )
    second = bridge.to_inbound_event(
        connector.information_from_onebot_event(
            _private_event(message_id=102, user_id=20002, text="second"),
            channel_id="local_placeholder",
            model_id="local_all",
        )
    )

    class BlockingProcessor:
        def __init__(self) -> None:
            self.started_first = threading.Event()
            self.release_first = threading.Event()
            self.processed: list[str] = []

        def process(self, context):
            self.processed.append(context.trigger_event.event_id)
            if context.trigger_event.event_id == first.event_id:
                self.started_first.set()
                self.release_first.wait(timeout=5)
            return RunDirective(kind=RunDirectiveKind.COMPLETE)

    runtime_state, journal, information = _start_information_services(tmp_path)
    processor = BlockingProcessor()
    runtime = BeichenHubRuntime(
        processor=processor,
        config=HubRuntimeConfig(
            worker_threads=1,
            coordinator_interval_seconds=0.005,
        ),
        repository=runtime_state.run_repository,
        information_control=information,
    )
    runtime.start()
    try:
        runtime.submit_event(first)
        assert processor.started_first.wait(timeout=5)
        runtime.submit_event(second)
        time.sleep(0.1)

        first_record = runtime_state.information_control.query(event_id=first.event_id)
        second_record = runtime_state.information_control.query(event_id=second.event_id)
        assert first_record is not None
        assert second_record is not None
        assert first_record.status == InformationRecordStatus.JOURNALED
        assert second_record.status == InformationRecordStatus.ADMITTED
        assert len(journal.page(limit=20).items) == 1

        processor.release_first.set()
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            second_record = runtime_state.information_control.query(
                event_id=second.event_id
            )
            if (
                second_record is not None
                and second_record.status == InformationRecordStatus.JOURNALED
            ):
                break
            time.sleep(0.02)

        assert processor.processed == [first.event_id, second.event_id]
        assert second_record is not None
        assert second_record.status == InformationRecordStatus.JOURNALED
        assert len(journal.page(limit=20).items) == 2
    finally:
        processor.release_first.set()
        runtime.stop()
        journal.stop()
        runtime_state.stop()


def test_onebot_system_event_is_audit_only_not_memory(tmp_path) -> None:
    connector = NapCatQQConnector()
    bridge = ConnectorRuntimeBridge()
    event = bridge.to_inbound_event(
        connector.information_from_onebot_event(
            {
                "post_type": "meta_event",
                "meta_event_type": "heartbeat",
                "self_id": 30003,
                "time": 123,
            }
        )
    )
    assert event.actor.kind.value == "service"
    assert event.session.session_id == "qq:system:system"

    graph_config = XingshiConfig(data_directory=str(tmp_path / "xingshi"))
    evidence = RuntimeEvidenceService(config=graph_config)
    graph = XingshiGraphService(config=graph_config, evidence_service=evidence)
    evidence.start()
    runtime_state, journal, information = _start_information_services(tmp_path)
    runtime = BeichenHubRuntime(
        processor=CommandRoutingProcessor(
            delegate=object(),
            prompt_manager=object(),
            prompt_inspection=object(),
        ),
        config=HubRuntimeConfig(coordinator_interval_seconds=0.005),
        repository=runtime_state.run_repository,
        components=(graph,),
        recorder=graph.recorder,
        information_control=information,
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(event)
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            if runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED:
                break
            time.sleep(0.02)

        assert runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED
        record = runtime_state.information_control.query(event_id=event.event_id)
        assert record is None
        assert journal.page(limit=20).items == ()
        rows = [
            json.loads(line)
            for path in graph.system_event_journal.directory.glob(
                "system_events_*.jsonl"
            )
            for line in path.read_text(encoding="utf-8").splitlines()
        ]
        assert any(
            row.get("record_kind") == "trace" and row.get("event_id") == event.event_id
            for row in rows
        )
    finally:
        runtime.stop()
        evidence.stop()
        journal.stop()
        runtime_state.stop()


def _private_event(*, message_id: int, user_id: int, text: str) -> dict:
    return {
        "post_type": "message",
        "message_type": "private",
        "message_id": message_id,
        "user_id": user_id,
        "self_id": 30003,
        "sender": {"user_id": user_id, "nickname": f"User {user_id}"},
        "message": [{"type": "text", "data": {"text": text}}],
    }
