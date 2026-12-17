"""Identifiers and size bounds of the private Workbench/Furnace CLI port."""

OFFICIAL_CLI_PLUGIN_ID = "yichen.official_cli_agents"
CLI_IDS = frozenset({"codex", "antigravity", "claude_code"})
CLI_MODEL_PREFIX = "official-cli:"
CLI_MODEL_REFS = tuple(CLI_MODEL_PREFIX + name for name in sorted(CLI_IDS))
CLI_PROMPT_BYTES = 64 * 1024
CLI_RESULT_BYTES = 128 * 1024
CLI_IMAGE_SCOPE = "interactive_cli_image"
CLI_IMAGE_PROMPT_BYTES = 4 * 1024
CLI_IMAGE_PNG_BYTES = 10 * 1024 * 1024
CLI_IMAGE_ASSET_ID = "codex-image"
CLI_IMAGE_PNG_HEADER = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR"
# The harness has a 240s process deadline. Leave time for setup and reaping.
CLI_BRIDGE_SECONDS = 260


def cli_model_id(model_ref: str | None) -> str | None:
    return model_ref[len(CLI_MODEL_PREFIX):] if model_ref in CLI_MODEL_REFS else None


def cli_text_valid(value: object, limit: int) -> bool:
    if type(value) is not str or len(value) > limit or not value.strip() or "\0" in value:
        return False
    try:
        return len(value.encode("utf-8")) <= limit
    except UnicodeError:
        return False


def private_cli_option(cli_id: str, label: str) -> dict:
    return {"model_option_ref": CLI_MODEL_PREFIX + cli_id, "display_name": label,
            "operations": ["chat"], "capabilities": ["official_cli_harness"],
            "enabled": True, "selectable": True, "health": "unknown"}
