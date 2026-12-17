from __future__ import annotations

import json

import pytest

from core.beichen_hub.model_roles import ModelRoleSettings, ModelRoleStatus


def _routes():
    return [
        {
            "channel_id": "local_placeholder",
            "provider_id": "local",
            "model_id": "local_all",
            "enabled": True,
            "selectable": True,
            "operations": ["chat", "embedding", "rerank"],
        },
        {
            "channel_id": "local_stt",
            "provider_id": "local",
            "model_id": "sensevoice_zh_int8",
            "enabled": True,
            "selectable": True,
            "operations": ["speech_to_text"],
        },
        {
            "channel_id": "local_tts",
            "provider_id": "local",
            "model_id": "vits_aishell3_zh_int8",
            "enabled": True,
            "selectable": True,
            "operations": ["text_to_speech"],
            "default_parameters": {"voice": "speaker-66"},
        },
        {
            "channel_id": "volc_vision",
            "provider_id": "volcengine",
            "model_id": "vision-model",
            "enabled": True,
            "selectable": True,
            "operations": ["image_understanding"],
            "capabilities": ["vision_input"],
        },
    ]


def test_model_roles_migrate_legacy_primary_and_default_local_speech(tmp_path) -> None:
    path = tmp_path / "native_frontend.json"
    path.write_text(
        json.dumps({"channel_id": "local_placeholder", "model_id": "local_all"}),
        encoding="utf-8",
    )
    settings = ModelRoleSettings(path, _routes)

    value = settings.get()

    assert value["selected"] == {
        "channel_id": "local_placeholder",
        "model_id": "local_all",
    }
    assert value["roles"]["stt"]["model_id"] == "sensevoice_zh_int8"
    assert value["roles"]["tts"]["model_id"] == "vits_aishell3_zh_int8"
    assert "voice" not in value["roles"]["tts"]


@pytest.mark.parametrize("contents,problem", [
    (None, None), ("{}", None), ('{"roles":{"vision":null}}', None),
    ('{"roles":{"vision":{"enabled":false,"channel_id":"retired","model_id":"m"}}}', None),
    ('{"roles":{"vision":{"enabled":true,"channel_id":"retired","model_id":"m"}}}', "binding_unavailable"),
    ('{"roles":{"vision":{"enabled":"broken"}}}', "binding_unavailable"),
    ("truncated json", "settings_unreadable"), ('{"roles":[]}', "settings_unreadable"),
    ('{"schema_version":"2.0","roles":{"vision":null}}', "settings_unreadable"),
    ('{"schema_version":null,"roles":{}}', "settings_unreadable"),
    ('{"roles":{"vision":{},"vision":null}}', "settings_unreadable"),
])
def test_chat_image_admission_does_not_treat_failed_settings_normalization_as_role_off(tmp_path, contents, problem):
    from core.llm_core.chat_image_policy import ChatImagePolicy

    path = tmp_path / "roles.json"
    if contents is not None:
        path.write_text(contents, encoding="utf-8")
    settings = ModelRoleSettings(path, _routes)
    display = settings.get()
    assert display["roles"]["vision"] is None
    assert display.get("vision_binding_problem") == problem
    policy = ChatImagePolicy.from_role(settings.get(for_chat_images=True)["roles"]["vision"])
    assert policy.enabled is (problem is not None) and policy.route is None
    observed = ModelRoleStatus(settings).snapshot({})["roles"]["vision"]
    assert observed["availability"] == ("unavailable" if problem else "unconfigured")
    assert observed["enabled"] is (problem == "binding_unavailable")
    if problem == "settings_unreadable":
        assert settings.runnable_binding("primary_chat") is None  # No legacy migration from a bad source.
        with pytest.raises(ValueError, match="配置无法读取"):
            settings.update_with_activation({"roles": {"vision": None}}, lambda _: pytest.fail("unexpected activation"))
        assert path.read_text(encoding="utf-8") == contents


def test_model_roles_keep_explicit_null_bindings_unconfigured(tmp_path) -> None:
    path = tmp_path / "native_frontend.json"
    path.write_text(
        json.dumps(
            {
                "schema_version": "1.0",
                "channel_id": None,
                "model_id": None,
                "roles": {
                    "primary_chat": None,
                    "stt": None,
                },
            }
        ),
        encoding="utf-8",
    )
    settings = ModelRoleSettings(path, _routes)

    value = settings.get()

    assert value["selected"] is None
    assert value["roles"]["primary_chat"] is None
    assert value["roles"]["stt"] is None
    assert value["roles"]["tts"]["model_id"] == "vits_aishell3_zh_int8"


def test_model_roles_are_non_exclusive_and_speech_can_be_disabled(tmp_path) -> None:
    settings = ModelRoleSettings(tmp_path / "roles.json", _routes)
    binding = {
        "enabled": True,
        "channel_id": "local_placeholder",
        "model_id": "local_all",
    }

    value = settings.update(
        {
            "roles": {
                "primary_chat": binding,
                "embedding": binding,
                "tts": {
                    "enabled": False,
                    "channel_id": "local_placeholder",
                    "model_id": "vits_aishell3_zh_int8",
                },
            }
        }
    )

    assert value["roles"]["primary_chat"] == value["roles"]["embedding"]
    assert "fallback_chat" not in value["roles"]
    assert value["roles"]["tts"]["enabled"] is False
    assert "voice" not in value["roles"]["tts"]


def test_vision_role_defaults_disabled_and_persists_caption_prompt(tmp_path) -> None:
    path = tmp_path / "roles.json"
    settings = ModelRoleSettings(path, _routes)
    primary = {
        "enabled": True,
        "channel_id": "local_placeholder",
        "model_id": "local_all",
    }

    value = settings.update(
        {
            "roles": {
                "primary_chat": primary,
                "vision": {
                    "enabled": True,
                    "channel_id": "volc_vision",
                    "model_id": "vision-model",
                    "caption_prompt": "请描述这张图片",
                },
            }
        }
    )

    assert value["roles"]["vision"]["enabled"] is True
    assert value["roles"]["vision"]["caption_prompt"] == "请描述这张图片"
    persisted = json.loads(path.read_text(encoding="utf-8"))
    assert persisted["roles"]["vision"]["caption_prompt"] == "请描述这张图片"

    default = ModelRoleSettings(tmp_path / "fresh.json", _routes).get()
    assert default["roles"]["vision"] is None


def test_vision_role_rejects_routes_without_image_understanding(tmp_path) -> None:
    settings = ModelRoleSettings(tmp_path / "roles.json", _routes)
    primary = {
        "enabled": True,
        "channel_id": "local_placeholder",
        "model_id": "local_all",
    }

    with pytest.raises(ValueError, match="does not support operation"):
        settings.update(
            {
                "roles": {
                    "primary_chat": primary,
                    "vision": {
                        "enabled": True,
                        "channel_id": "local_placeholder",
                        "model_id": "local_all",
                    },
                }
            }
        )


def test_model_role_status_includes_vision_as_unconfigured(tmp_path) -> None:
    settings = ModelRoleSettings(tmp_path / "roles.json", _routes)
    status = ModelRoleStatus(settings)

    snapshot = status.snapshot({})

    assert snapshot["roles"]["vision"]["enabled"] is False
    assert snapshot["roles"]["vision"]["availability"] == "unconfigured"


def test_model_role_status_is_updated_only_by_invocation_events(tmp_path) -> None:
    path = tmp_path / "roles.json"
    path.write_text(
        json.dumps(
            {
                "roles": {
                    "stt": {
                        "enabled": True,
                        "channel_id": "local_stt",
                        "model_id": "sensevoice_zh_int8",
                    }
                }
            }
        ),
        encoding="utf-8",
    )
    settings = ModelRoleSettings(path, _routes)
    status = ModelRoleStatus(settings)
    token = status.begin(
        "stt", "speech_to_text", "local_stt", "sensevoice_zh_int8"
    )

    running = status.snapshot(
        {
            "status": "healthy",
            "generation": 2,
            "channels": {
                "local_stt": {
                    "status": "ready",
                    "models": {
                        "sensevoice_zh_int8": {"available": True, "loaded": True}
                    },
                }
            },
        }
    )
    assert running["activity"]["role"] == "stt"
    assert running["roles"]["stt"]["loaded"] is True

    status.finish(token, succeeded=False, error_code="speech.inference_timed_out")
    stopped = status.snapshot({"status": "healthy", "channels": {}})
    assert stopped["activity"]["state"] == "idle"
    assert stopped["roles"]["stt"]["last_error_code"] == ("speech.inference_timed_out")


def test_configured_non_runnable_binding_is_preserved_but_not_selected(
    tmp_path,
) -> None:
    path = tmp_path / "roles.json"
    path.write_text(
        json.dumps(
            {
                "roles": {
                    "primary_chat": {
                        "enabled": True,
                        "channel_id": "remote",
                        "model_id": "chat-model",
                    }
                }
            }
        ),
        encoding="utf-8",
    )
    routes = [
        {
            "channel_id": "remote",
            "provider_id": "openai",
            "model_id": "chat-model",
            "enabled": False,
            "credential_ready": True,
            "selectable": False,
            "operations": ["chat"],
        }
    ]
    settings = ModelRoleSettings(path, lambda: routes)

    value = settings.get()

    assert value["roles"]["primary_chat"] == {
        "enabled": True,
        "channel_id": "remote",
        "model_id": "chat-model",
    }
    assert value["configured_selected"] == {
        "channel_id": "remote",
        "model_id": "chat-model",
    }
    assert value["selected"] is None
    assert settings.binding("primary_chat") is not None
    assert settings.runnable_binding("primary_chat") is None


def test_legacy_non_runnable_primary_is_preserved_for_reactivation(tmp_path) -> None:
    path = tmp_path / "roles.json"
    path.write_text(
        json.dumps({"channel_id": "remote", "model_id": "chat-model"}),
        encoding="utf-8",
    )
    routes = [
        {
            "channel_id": "remote",
            "provider_id": "openai",
            "model_id": "chat-model",
            "enabled": False,
            "credential_ready": True,
            "selectable": False,
            "operations": ["chat"],
        }
    ]

    value = ModelRoleSettings(path, lambda: routes).get()

    assert value["configured_selected"] == {
        "channel_id": "remote",
        "model_id": "chat-model",
    }
    assert value["roles"]["primary_chat"]["enabled"] is True
    assert value["selected"] is None


def test_update_rejects_non_runnable_binding_without_persisting(tmp_path) -> None:
    path = tmp_path / "roles.json"
    routes = [
        {
            "channel_id": "remote",
            "provider_id": "openai",
            "model_id": "chat-model",
            "enabled": False,
            "credential_ready": True,
            "selectable": False,
            "operations": ["chat"],
        }
    ]
    settings = ModelRoleSettings(path, lambda: routes)

    with pytest.raises(ValueError, match="not selectable"):
        settings.update(
            {
                "channel_id": "remote",
                "model_id": "chat-model",
            }
        )

    assert not path.exists()


def test_update_with_activation_batches_then_persists(tmp_path) -> None:
    path = tmp_path / "roles.json"
    routes = [
        {
            "channel_id": "remote",
            "provider_id": "openai",
            "model_id": "chat-model",
            "enabled": False,
            "credential_ready": True,
            "selectable": False,
            "operations": ["chat"],
        }
    ]
    settings = ModelRoleSettings(path, lambda: routes)
    calls = []

    def activate(requests):
        calls.append(requests)
        routes[0]["enabled"] = True
        routes[0]["selectable"] = True

    value = settings.update_with_activation(
        {
            "roles": {
                "primary_chat": {
                    "enabled": True,
                    "channel_id": "remote",
                    "model_id": "chat-model",
                },
            }
        },
        activate,
    )

    assert calls == [
        [
            {
                "role": "primary_chat",
                "operation": "chat",
                "channel_id": "remote",
                "model_id": "chat-model",
            }
        ]
    ]
    assert value["selected"] == {
        "channel_id": "remote",
        "model_id": "chat-model",
    }
    assert settings.runnable_binding("primary_chat") is not None
    assert json.loads(path.read_text(encoding="utf-8"))["channel_id"] == "remote"


def test_update_with_activation_rejects_missing_credential_before_activation(
    tmp_path,
) -> None:
    path = tmp_path / "roles.json"
    routes = [
        {
            "channel_id": "remote",
            "provider_id": "openai",
            "model_id": "chat-model",
            "enabled": False,
            "credential_ready": False,
            "selectable": False,
            "operations": ["chat"],
        }
    ]
    settings = ModelRoleSettings(path, lambda: routes)
    calls = []

    with pytest.raises(ValueError, match="credential is not available"):
        settings.update_with_activation(
            {"channel_id": "remote", "model_id": "chat-model"},
            lambda requests: calls.append(requests),
        )

    assert calls == []
    assert not path.exists()


def test_update_with_activation_does_not_persist_if_route_stays_disabled(
    tmp_path,
) -> None:
    path = tmp_path / "roles.json"
    routes = [
        {
            "channel_id": "remote",
            "provider_id": "openai",
            "model_id": "chat-model",
            "enabled": False,
            "credential_ready": True,
            "selectable": False,
            "operations": ["chat"],
        }
    ]
    settings = ModelRoleSettings(path, lambda: routes)

    with pytest.raises(ValueError, match="not selectable"):
        settings.update_with_activation(
            {"channel_id": "remote", "model_id": "chat-model"},
            lambda requests: None,
        )

    assert not path.exists()


def test_clear_routes_removes_role_and_legacy_residue(tmp_path) -> None:
    path = tmp_path / "roles.json"
    path.write_text(
        json.dumps(
            {
                "schema_version": "1.0",
                "channel_id": "removed",
                "model_id": "chat-model",
                "selected": {
                    "channel_id": "removed",
                    "model_id": "chat-model",
                },
                "roles": {
                    "primary_chat": {
                        "enabled": True,
                        "channel_id": "removed",
                        "model_id": "chat-model",
                    },
                    "fallback_chat": {
                        "enabled": True,
                        "channel_id": "removed",
                        "model_id": "chat-model",
                    },
                    "tts": {
                        "enabled": False,
                        "channel_id": "local",
                        "model_id": "tts-model",
                    },
                },
            }
        ),
        encoding="utf-8",
    )
    settings = ModelRoleSettings(path, _routes)

    assert settings.clear_routes({("removed", "chat-model")}) is True

    persisted = json.loads(path.read_text(encoding="utf-8"))
    assert persisted["channel_id"] is None
    assert persisted["model_id"] is None
    assert persisted["selected"] is None
    assert persisted["roles"]["primary_chat"] is None
    assert "fallback_chat" not in persisted["roles"]
    assert persisted["roles"]["tts"]["model_id"] == "tts-model"
    assert settings.clear_routes({("removed", "chat-model")}) is False


def test_clear_routes_marks_legacy_only_primary_explicitly_unconfigured(
    tmp_path,
) -> None:
    path = tmp_path / "roles.json"
    path.write_text(
        json.dumps({"channel_id": "removed", "model_id": "chat-model"}),
        encoding="utf-8",
    )
    settings = ModelRoleSettings(path, _routes)

    assert settings.clear_routes({("removed", "chat-model")}) is True

    persisted = json.loads(path.read_text(encoding="utf-8"))
    assert persisted["channel_id"] is None
    assert persisted["model_id"] is None
    assert persisted["roles"]["primary_chat"] is None
    assert settings.get()["roles"]["primary_chat"] is None


def test_model_role_status_distinguishes_configuration_states(tmp_path) -> None:
    path = tmp_path / "roles.json"
    path.write_text(
        json.dumps(
            {
                "roles": {
                    "primary_chat": {
                        "enabled": True,
                        "channel_id": "channel-off",
                        "model_id": "chat-off",
                    },
                    "fallback_chat": {
                        "enabled": True,
                        "channel_id": "missing-key",
                        "model_id": "chat-missing-key",
                    },
                    "tts": {
                        "enabled": False,
                        "channel_id": "speech",
                        "model_id": "tts-model",
                    },
                    "stt": {
                        "enabled": True,
                        "channel_id": "speech",
                        "model_id": "stt-model",
                    },
                }
            }
        ),
        encoding="utf-8",
    )
    routes = [
        {
            "channel_id": "channel-off",
            "model_id": "chat-off",
            "enabled": False,
            "credential_ready": True,
            "selectable": False,
            "operations": ["chat"],
        },
        {
            "channel_id": "missing-key",
            "model_id": "chat-missing-key",
            "enabled": True,
            "credential_ready": False,
            "selectable": False,
            "operations": ["chat"],
        },
        {
            "channel_id": "speech",
            "model_id": "tts-model",
            "enabled": True,
            "credential_ready": True,
            "selectable": True,
            "operations": ["text_to_speech"],
        },
        {
            "channel_id": "speech",
            "model_id": "stt-model",
            "enabled": True,
            "credential_ready": True,
            "selectable": True,
            "operations": ["speech_to_text"],
        },
    ]
    status = ModelRoleStatus(ModelRoleSettings(path, lambda: routes))

    value = status.snapshot(
        {
            "status": "healthy",
            "channels": {
                "speech": {
                    "status": "ready",
                    "models": {"stt-model": {"available": True, "loaded": True}},
                }
            },
        }
    )

    assert value["roles"]["primary_chat"]["availability"] == "channel_disabled"
    assert "fallback_chat" not in value["roles"]
    assert value["roles"]["tts"]["availability"] == "disabled"
    assert value["roles"]["stt"]["availability"] == "ready"
