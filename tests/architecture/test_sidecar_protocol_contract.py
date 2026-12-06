from __future__ import annotations

import json
import re
from pathlib import Path

from core.beichen_hub import sidecar_protocol as python_protocol


ROOT = Path(__file__).resolve().parents[2]
RUST_CONTRACT = ROOT / "crates/yichen-contracts/src/sidecar_protocol.rs"


def rust_constant(name: str) -> int:
    source = RUST_CONTRACT.read_text(encoding="utf-8")
    match = re.search(rf"pub const {name}: [^=]+ = ([0-9_]+);", source)
    assert match is not None, name
    return int(match.group(1).replace("_", ""))


def test_python_and_rust_transport_limits_do_not_drift() -> None:
    assert rust_constant("SIDECAR_PROTOCOL_VERSION") == (
        python_protocol.SIDECAR_PROTOCOL_VERSION
    )
    assert rust_constant("SIDECAR_SESSION_TOKEN_HEX_LENGTH") == (
        python_protocol.SIDECAR_SESSION_TOKEN_HEX_LENGTH
    )
    assert rust_constant("SIDECAR_MAX_FRAME_BYTES") == (
        python_protocol.SIDECAR_MAX_FRAME_BYTES
    )
    assert rust_constant("SIDECAR_MAX_REQUEST_BYTES") == (
        python_protocol.SIDECAR_MAX_REQUEST_BYTES
    )
    assert rust_constant("SIDECAR_MAX_RESULT_BYTES") == (
        python_protocol.SIDECAR_MAX_RESULT_BYTES
    )
    assert rust_constant("SIDECAR_MAX_HOST_PAYLOAD_BYTES") == (
        python_protocol.SIDECAR_MAX_HOST_PAYLOAD_BYTES
    )
    assert rust_constant("SIDECAR_MAX_IN_FLIGHT") == (
        python_protocol.SIDECAR_MAX_IN_FLIGHT
    )


def test_transport_uses_stdio_and_launch_scoped_environment_authentication() -> None:
    bootstrap = (ROOT / "core/beichen_hub/sidecar.py").read_text(encoding="utf-8")
    protocol = (ROOT / "core/beichen_hub/sidecar_protocol.py").read_text(
        encoding="utf-8"
    )

    assert 'actions.add_argument("--stdio", action="store_true")' in bootstrap
    assert "os.environ.pop(SIDECAR_SESSION_TOKEN_ENV, None)" in bootstrap
    assert "sys.stdin.buffer" in bootstrap
    assert "sys.stdout.buffer" in bootstrap
    assert "socket" not in protocol
    assert "http" not in protocol
    assert "hmac.compare_digest" in protocol


def test_sidecar_contract_has_stream_cancel_and_single_terminal_shapes() -> None:
    source = RUST_CONTRACT.read_text(encoding="utf-8")

    assert "SidecarStreamEvent" in source
    assert "SidecarCancel" in source
    assert "SidecarCancelAccepted" in source
    assert "SidecarResult" in source
    assert "SidecarFailure" in source
    assert "SidecarHostRequest" in source
    assert "SidecarHostResult" in source
    assert "SidecarHostFailure" in source
    assert '#[serde(tag = "type", rename_all = "snake_case")]' in source


def test_conversation_enters_the_real_application_through_the_native_adapter() -> None:
    application = (ROOT / "core/beichen_hub/sidecar_application.py").read_text(
        encoding="utf-8"
    )
    runtime = (ROOT / "core/beichen_hub/runtime.py").read_text(encoding="utf-8")

    assert "NativeFrontendAdapter(application)" in application
    assert 'CONVERSATION_OPERATION = "conversation.send"' in application
    conversation_validation = application.split(
        "def _validate_conversation_payload", maxsplit=1
    )[1].split("def _validate_conversation_attachments", maxsplit=1)[0]
    for field in (
        "text",
        "session_id",
        "actor_id",
        "actor_name",
        "workspace_id",
        "activity_context",
    ):
        assert f'"{field}"' in conversation_validation
    assert "allowed = required | {" in conversation_validation
    for optional_field in (
        "attachments",
        "context_text",
        "context_attachments",
        "speech_input",
        "speech_output",
        "speech_voice_id",
    ):
        assert f'"{optional_field}"' in conversation_validation
    assert 'application.model_role_settings.runnable_binding(' in application
    assert '"primary_chat"' in application
    assert 'self.frontend.settings.get().get("selected")' not in application
    assert "route = _select_chat_route(" in application
    assert 'attachments=payload["model_attachments"]' in application
    assert 'payload.get("route")' not in application
    assert "def cancel_run(" in runtime


def test_star_forge_llm_protocol_remains_owned_by_the_beichen_sidecar() -> None:
    application = (ROOT / "core/beichen_hub/sidecar_application.py").read_text(
        encoding="utf-8"
    )

    for operation in ("llm.submit", "llm.poll", "llm.cancel", "llm.channels"):
        assert operation in application
    assert "application.llm_gateway.submit" in application
    assert '"stream": False' in application
    assert '"tools": []' in application
    assert "core.yichen_llm_workbench" not in application


def test_bundled_llm_configuration_never_contains_provider_secrets() -> None:
    configuration = json.loads(
        (ROOT / "core/llm_core/config/channels.json").read_text(encoding="utf-8")
    )

    assert configuration["channels"]
    assert all(channel.get("api_key") == "" for channel in configuration["channels"])
    assert all("credential_ref" not in channel for channel in configuration["channels"])


def test_embedded_legacy_frontend_is_loopback_tokenized_and_has_no_global_chat() -> None:
    frontend = (ROOT / "core/beichen_hub/native_frontend.py").read_text(
        encoding="utf-8"
    )
    application = (ROOT / "core/beichen_hub/sidecar_application.py").read_text(
        encoding="utf-8"
    )

    assert 'host="127.0.0.1"' in application
    assert "port=0" in application
    assert "secrets.token_hex(32)" in application
    assert 'FRONTEND_EMBED_INFO_OPERATION = "frontend.embed_info"' in application
    assert 'handler.headers.get("X-Yichen-Embed-Token", "")' in frontend
    assert "hmac.compare_digest(candidate, self.access_token)" in frontend
    assert '"" if self.embedded else render(_FLOATING_CHAT_HTML)' in frontend
    assert "workbench" not in frontend.lower()
    shared_ui = (ROOT / "core/beichen_hub/native_ui/shared.js").read_text(
        encoding="utf-8"
    )
    assert 'location.href = link.getAttribute("href") + location.hash' in shared_ui
