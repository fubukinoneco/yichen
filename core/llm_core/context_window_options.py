"""Chat window metadata, separate from executable provider parameters."""

from collections.abc import Iterable, Mapping

from .contracts import OFFICIAL_OPENAI_BASE_URL, Operation

MODEL_CONTEXT_WINDOW_TOKENS = "model_context_window_tokens"
CHANNEL_CONTEXT_WINDOW_KEYS = ("context_window_tokens", "context_window")


def _valid_window(value: object) -> bool:
    return type(value) is int and 128 <= value <= 2_000_000


def model_context_window_options(options: Mapping, model_ids: Iterable[str]) -> dict[str, int]:
    configured = options.get(MODEL_CONTEXT_WINDOW_TOKENS)
    if not isinstance(configured, Mapping):
        return {}
    return {model_id: configured[model_id] for model_id in model_ids if _valid_window(configured.get(model_id))}


def configured_context_window(options: Mapping, model_id: str) -> int | None:
    if selected := model_context_window_options(options, (model_id,)).get(model_id):
        return selected
    values = (options.get(key) for key in CHANNEL_CONTEXT_WINDOW_KEYS)
    return min((value for value in values if _valid_window(value)), default=None)


def official_openai_context(channel, model) -> dict[str, int | str] | None:
    if ((channel.adapter, channel.provider_id, channel.channel_role, channel.auth_kind)
            != ("openai", "openai", "chat", "bearer")
            or channel.base_url.rstrip("/") != OFFICIAL_OPENAI_BASE_URL
            or channel.options.get("api_variant") not in ("responses", "openai_chat_completions")
            or Operation.CHAT not in model.operations
            or any(name.strip().casefold() in {"host", ":authority", "authorization"} for name in channel.headers)):
        return None
    if model.provider_model == "gpt-6-astra":
        # Official published text window, not a per-account or media estimate.
        # https://developers.openai.com/api/docs/models/gpt-6-astra
        return {"window_tokens": 1_050_000, "max_output_tokens": 128_000, "source": "official_openai_model_spec"}
    if model.provider_model == "gpt-5.4-2026-03-05":
        # https://developers.openai.com/api/docs/models/gpt-5.4
        # https://developers.openai.com/api/docs/guides/images-vision
        return {"window_tokens": 1_050_000, "max_output_tokens": 128_000, "source": "official_openai_snapshot",
                "image_reserve_tokens": 3000 if channel.options["api_variant"] == "responses" else 12000}
    return None
