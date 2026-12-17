from __future__ import annotations

import json
import shutil
from pathlib import Path

import httpx
import pytest

from core.yichen_llm_workbench.config_store import (
    WorkbenchConfigStore,
    WorkbenchConfigStoreError,
)
from core.yichen_llm_workbench.contracts import (
    INTERNAL_NATIVE_TOOL_STATE_KEY,
    ChannelConfig,
    ChannelsConfig,
    JobRequest,
    Operation,
    RuntimeConfig,
)
from core.yichen_llm_workbench.providers import ProviderClient


PROJECT_ROOT = Path(__file__).resolve().parents[2]
RESOURCE_CONFIG = PROJECT_ROOT / "core" / "yichen_llm_workbench" / "config"
RECONCILIATION_MARKER = "packaged_channel_reconciliation.json"
FLASH_MODEL_FIXTURE: dict[str, object] = {
    "model_id": "deepseek_flash",
    "provider_model": "deepseek-v4-flash",
    "operations": ["chat"],
    "capabilities": ["structured_output", "tool_calling"],
    "default_parameters": {"thinking": {"type": "disabled"}},
}


def _data_store_with_deepseek(
    tmp_path: Path,
    *,
    base_url: str = "https://api.deepseek.com",
    models: list[dict[str, object]] | None = None,
    marker_payload: dict[str, object] | None = None,
) -> WorkbenchConfigStore:
    data_config = tmp_path / "config"
    shutil.copytree(RESOURCE_CONFIG, data_config)
    payload = json.loads((data_config / "channels.json").read_text(encoding="utf-8"))
    deepseek = next(
        channel
        for channel in payload["channels"]
        if channel["channel_id"] == "deepseek"
    )
    deepseek.update(
        {
            "enabled": bool(models),
            "base_url": base_url,
            "api_key": "existing-user-key",
            "max_concurrent": 3,
            "headers": {"X-User-Header": "preserve"},
            "models": [] if models is None else models,
            "options": {
                "api_variant": "openai_chat_completions",
                "user_option": "preserve",
            },
        }
    )
    (data_config / "channels.json").write_text(
        json.dumps(payload, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    if marker_payload is not None:
        (data_config / RECONCILIATION_MARKER).write_text(
            json.dumps(marker_payload) + "\n",
            encoding="utf-8",
        )
    return WorkbenchConfigStore(data_config, RESOURCE_CONFIG)


@pytest.mark.parametrize(
    "marker_payload",
    [
        None,
        {
            "schema_version": "1.0",
            "revision": "workbench-default-channels-v1",
            "adopted_channel_ids": ["glm_rerank"],
        },
        {
            "schema_version": "1.0",
            "revision": "workbench-default-channels-v2",
            "adopted_channel_ids": ["glm_rerank"],
            "adopted_model_routes": ["deepseek/deepseek_flash"],
        },
    ],
    ids=["unreconciled", "v1-marker", "v2-marker"],
)
def test_existing_official_empty_stub_stays_empty_and_preserves_user_fields(
    tmp_path: Path,
    marker_payload: dict[str, object] | None,
) -> None:
    store = _data_store_with_deepseek(tmp_path, marker_payload=marker_payload)
    channels_before = store.channels_path.read_bytes()
    marker_path = store.data_config_dir / RECONCILIATION_MARKER
    marker_before = marker_path.read_bytes() if marker_payload is not None else None

    store.initialize()

    deepseek = next(
        channel
        for channel in store.load_channels().channels
        if channel.channel_id == "deepseek"
    )
    assert deepseek.enabled is False
    assert deepseek.api_key == "existing-user-key"
    assert deepseek.max_concurrent == 3
    assert deepseek.headers == {"X-User-Header": "preserve"}
    assert deepseek.options == {
        "api_variant": "openai_chat_completions",
        "user_option": "preserve",
    }
    assert deepseek.models == []
    assert store.channels_path.read_bytes() == channels_before
    if marker_before is not None:
        assert marker_path.read_bytes() == marker_before


def test_fresh_store_exposes_deepseek_channel_without_a_model_or_default_route(
    tmp_path: Path,
) -> None:
    store = WorkbenchConfigStore(tmp_path / "config", RESOURCE_CONFIG)

    store.initialize()

    deepseek = next(
        channel
        for channel in store.load_channels().channels
        if channel.channel_id == "deepseek"
    )
    assert deepseek.provider_id == deepseek.adapter == "deepseek"
    assert deepseek.base_url == "https://api.deepseek.com"
    assert deepseek.auth_kind == "bearer"
    assert deepseek.options == {"api_variant": "openai_chat_completions"}
    assert deepseek.models == []
    assert deepseek.enabled is False
    assert deepseek.api_key == ""
    assert store.load_settings().default_chat_route is None
    marker = json.loads(
        (store.data_config_dir / RECONCILIATION_MARKER).read_text(encoding="utf-8")
    )
    assert marker["revision"] == "workbench-default-channels-v2"
    assert marker["adopted_model_routes"] == []


@pytest.mark.parametrize(
    ("base_url", "models"),
    [
        ("https://private.example/v1", []),
        ("https://api.deepseek.com", [FLASH_MODEL_FIXTURE]),
        (
            "https://api.deepseek.com",
            [
                {
                    "model_id": "deepseek_flash",
                    "provider_model": "user-provider-model",
                    "operations": ["chat"],
                    "capabilities": ["tool_calling"],
                    "default_parameters": {"temperature": 0.2},
                }
            ],
        ),
    ],
    ids=["custom-endpoint", "saved-former-default", "custom-same-id"],
)
def test_custom_or_populated_deepseek_channel_is_never_rewritten(
    tmp_path: Path,
    base_url: str,
    models: list[dict[str, object]],
) -> None:
    store = _data_store_with_deepseek(
        tmp_path,
        base_url=base_url,
        models=models,
    )
    before = store.channels_path.read_bytes()
    route = (
        {"channel_id": "deepseek", "model_id": "deepseek_flash"} if models else None
    )
    store.patch_settings(default_chat_route=route)

    store.initialize()

    assert store.channels_path.read_bytes() == before
    assert store.load_settings().default_chat_route == route


def test_channel_write_precedes_marker_and_interrupted_marker_write_recovers(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    store = _data_store_with_deepseek(tmp_path)
    payload = json.loads(store.channels_path.read_text(encoding="utf-8"))
    payload["channels"] = [
        channel
        for channel in payload["channels"]
        if channel["channel_id"] != "glm_rerank"
    ]
    store.channels_path.write_text(json.dumps(payload), encoding="utf-8")
    real_write = store._write_json  # noqa: SLF001
    writes: list[str] = []

    def fail_marker(path: Path, value: dict[str, object]) -> None:
        writes.append(path.name)
        if path.name == RECONCILIATION_MARKER:
            raise WorkbenchConfigStoreError("simulated marker interruption")
        real_write(path, value)

    monkeypatch.setattr(store, "_write_json", fail_marker)
    with pytest.raises(WorkbenchConfigStoreError, match="marker interruption"):
        store._reconcile_packaged_default_channels()  # noqa: SLF001

    assert writes == ["channels.json", RECONCILIATION_MARKER]
    channels = {
        channel.channel_id: channel for channel in store.load_channels().channels
    }
    assert "glm_rerank" in channels
    assert channels["deepseek"].models == []
    assert not (store.data_config_dir / RECONCILIATION_MARKER).exists()

    monkeypatch.setattr(store, "_write_json", real_write)
    store._reconcile_packaged_default_channels()  # noqa: SLF001
    recovered_marker = json.loads(
        (store.data_config_dir / RECONCILIATION_MARKER).read_text(encoding="utf-8")
    )
    assert recovered_marker["revision"] == "workbench-default-channels-v2"


def test_configured_deepseek_transport_preserves_wire_contract_on_tool_continuation() -> None:
    config = ChannelsConfig.model_validate(
        json.loads((RESOURCE_CONFIG / "channels.json").read_text(encoding="utf-8"))
    )
    packaged = next(
        channel for channel in config.channels if channel.channel_id == "deepseek"
    )
    active = ChannelConfig.model_validate(
        {
            **packaged.model_dump(mode="json"),
            "enabled": True,
            "api_key": "sk-test",
            "models": [FLASH_MODEL_FIXTURE],
        }
    )
    model = active.models[0]
    observed: list[tuple[str, str | None, dict[str, object]]] = []

    def handler(request: httpx.Request) -> httpx.Response:
        observed.append(
            (
                request.url.path,
                request.headers.get("Authorization"),
                json.loads(request.content),
            )
        )
        if len(observed) == 1:
            return httpx.Response(
                200,
                json={
                    "id": "deepseek-tool-call",
                    "choices": [
                        {
                            "message": {
                                "role": "assistant",
                                "content": None,
                                "tool_calls": [
                                    {
                                        "id": "call-status",
                                        "type": "function",
                                        "function": {
                                            "name": "read_status",
                                            "arguments": "{}",
                                        },
                                    }
                                ],
                            },
                            "finish_reason": "tool_calls",
                        }
                    ],
                },
            )
        return httpx.Response(
            200,
            json={
                "id": "deepseek-tool-result",
                "choices": [
                    {
                        "message": {"role": "assistant", "content": "ok"},
                        "finish_reason": "stop",
                    }
                ],
            },
        )

    client = ProviderClient(
        active,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
    )
    try:
        tools = [
            {
                "type": "function",
                "function": {
                    "name": "read_status",
                    "description": "Read current status.",
                    "parameters": {
                        "type": "object",
                        "properties": {},
                        "additionalProperties": False,
                    },
                },
            }
        ]
        first_request = JobRequest(
            job_id="deepseek-job",
            step_id="deepseek-step",
            channel_id="deepseek",
            model_id="deepseek_flash",
            operation=Operation.CHAT,
            input={"messages": [{"role": "user", "content": "hello"}]},
            parameters={"max_tokens": 64},
        ).model_copy(
            update={
                "input": {
                    "messages": [{"role": "user", "content": "hello"}],
                    INTERNAL_NATIVE_TOOL_STATE_KEY: True,
                },
                "parameters": {
                    "max_tokens": 64,
                    "tools": tools,
                    "parallel_tool_calls": False,
                },
            }
        )
        first = client.execute(first_request, model)
        assert first["data"]["tool_calls"][0]["function"]["name"] == "read_status"
        second = client.execute(
            first_request.model_copy(
                update={
                    "input": {
                        "messages": [
                            {"role": "user", "content": "hello"},
                            {
                                "role": "assistant",
                                "content": None,
                                "tool_calls": first["data"]["tool_calls"],
                            },
                            {
                                "role": "tool",
                                "tool_call_id": "call-status",
                                "content": '{"status":"ready"}',
                            },
                        ],
                        INTERNAL_NATIVE_TOOL_STATE_KEY: True,
                    }
                }
            ),
            model,
        )
        assert second["data"]["text"] == "ok"
    finally:
        client.close()

    assert len(observed) == 2
    assert {path for path, _, _ in observed} == {"/chat/completions"}
    assert {authorization for _, authorization, _ in observed} == {
        "Bearer sk-test"
    }
    assert {payload["model"] for _, _, payload in observed} == {
        "deepseek-v4-flash"
    }
    assert all(
        payload["thinking"] == {"type": "disabled"}
        for _, _, payload in observed
    )
    assert observed[0][2]["tools"][0]["function"]["name"] == "read_status"
    assert observed[1][2]["messages"][-1] == {
        "role": "tool",
        "tool_call_id": "call-status",
        "content": '{"status":"ready"}',
    }



