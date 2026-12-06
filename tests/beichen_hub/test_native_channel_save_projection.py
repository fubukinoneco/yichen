import pytest

from core.beichen_hub import BeichenApplication
from core.llm_core import ChannelConfig


@pytest.mark.parametrize(
    ("base_url", "options", "api_variant"),
    [
        ("https://api.openai.com/v1/", {}, "responses"),
        ("https://models.invalid/v1", {}, "openai_chat_completions"),
        ("https://models.invalid/v1", {"api_variant": "responses"}, "responses"),
        (
            "https://ark.cn-beijing.volces.com/api/coding/v3",
            {"api_variant": "responses"},
            "openai_chat_completions",
        ),
    ],
)
def test_native_channel_save_projection_normalizes_chat_defaults(base_url, options, api_variant):
    model = BeichenApplication._llm_model_spec(
        {"model_id": "new-model", "provider_model": "model-one", "operations": ["chat"]}
    )
    channel = ChannelConfig(
        channel_id="new-chat",
        provider_id="openai",
        adapter="openai",
        channel_role="chat",
        enabled=True,
        base_url=base_url,
        auth_kind="bearer",
        models=[model],
        options=options,
    )

    projection = channel.model_dump(mode="json")
    assert projection["options"] == {"api_variant": api_variant}
    assert projection["models"][0]["capabilities"] == ["tool_calling"]
