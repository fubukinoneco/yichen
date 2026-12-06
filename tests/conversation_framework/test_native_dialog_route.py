from queue import Queue
from threading import Lock, Thread
from types import SimpleNamespace

import pytest

from core.conversation_framework.native_host import NativeConversationHost
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway, SidecarHostGatewayError


def _owner(gateway):
    return SimpleNamespace(
        _request_actor=object,
        _native_lock=Lock(),
        _native_identity=("owner", "subject", "workspace", "epoch"),
        _native_gateway=gateway,
    )


@pytest.mark.parametrize("action, payload, route", [
    ("directory.access.select", {"directory": "test-root", "access": "read"}, "conversation-native-dialog"),
    ("directory.select", {}, "conversation-native-dialog"),
    ("plugin.select-directory", {}, "conversation-native-dialog"),
    ("plugin.mcp.select-program", {}, "conversation-native-dialog"),
    ("plugin.mcp.confirm", {"phase": "review"}, "conversation-native-dialog"),
    ("plugin.upgrade.confirm", {}, "conversation-native-dialog"),
    ("directory.access.select.extra", {}, "conversation-framework-native"),
    ("plugin.channel-catalog", {}, "conversation-framework-native"),
])
def test_exact_native_dialog_action_routes_keep_owner_and_payload(action, payload, route):
    owner = _owner(SimpleNamespace(request=lambda **frame: frame))
    assert NativeConversationHost._native_request(owner, action, payload, timeout=90.0) == {
        "parent_request_id": route,
        "operation": "conversation.framework.native",
        "payload": {"owner_person_id": "owner", "subject_id": "subject", "workspace_id": "workspace",
                    "identity_epoch": "epoch", "action": action, "payload": payload},
        "timeout_seconds": 90.0,
    }


def test_expired_directory_dialog_cannot_answer_new_picker_or_block_ordinary_gateway_call():
    dialogs = Queue()
    gateway = SidecarHostGateway()
    owner = _owner(gateway)

    def reply(request, payload):
        gateway.resolve({"type": "host_result", "protocol_version": request["protocol_version"],
                         "gateway_request_id": request["gateway_request_id"], "payload": payload})

    def dispatch(request):
        if request["parent_request_id"] == "conversation-native-dialog":
            dialogs.put(request)
        else:
            reply(request, {"current": True})

    gateway.bind(SimpleNamespace(write=dispatch))
    payload = {"directory": "test-root", "access": "read"}
    with pytest.raises(SidecarHostGatewayError, match="sidecar.host_request_timed_out"):
        NativeConversationHost._native_request(owner, "directory.access.select", payload, timeout=0.02)
    expired = dialogs.get_nowait()
    outcomes = Queue()

    def retry():
        try:
            outcomes.put(NativeConversationHost._native_request(owner, "directory.access.select", payload, timeout=2.0))
        except SidecarHostGatewayError as error:
            outcomes.put(error)

    thread = Thread(target=retry)
    thread.start()
    try:
        current = dialogs.get(timeout=1)
        assert expired["gateway_request_id"] != current["gateway_request_id"]
        reply(expired, {"path": "expired-selection"})
        assert NativeConversationHost._native_request(owner, "project.archive.current", {}) == {"current": True}
        reply(current, {"path": None})
        assert outcomes.get(timeout=1) == {"path": None}
    finally:
        thread.join(timeout=3)
    assert not thread.is_alive()
