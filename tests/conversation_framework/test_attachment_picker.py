from contextlib import closing
from threading import Lock
from types import SimpleNamespace
from uuid import uuid4

import pytest

from core.conversation_framework.native_host import NATIVE_INVOKE, NativeConversationHost
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway, SidecarRequest
from core.yichen_llm_workbench.v2.agent_runtime.contracts import READ_EVENTS
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime


ATTACH = "conversation.framework.attachment."
IDENTITY = {"owner_person_id": "owner", "subject_id": "subject", "workspace_id": "space", "identity_epoch": "epoch"}


def test_expired_attachment_picker_cannot_mint_a_selection_or_satisfy_the_next_picker(tmp_path, monkeypatch):
    late, chosen = tmp_path / "late.txt", tmp_path / "chosen.txt"
    late.write_bytes(b"this answer arrives after the deadline")
    chosen.write_bytes(b"only the new request selected this file")
    gateway = SidecarHostGateway()
    frames = []
    decision = "hold"

    def deliver(request, *, paths=None, code=None):
        gateway.resolve({"type": "host_result" if code is None else "host_failure",
                         "protocol_version": request["protocol_version"],
                         "gateway_request_id": request["gateway_request_id"],
                         **({"payload": {"paths": paths}} if code is None else {"code": code})})

    def desktop(frame):
        assert frame["parent_request_id"] == "conversation-attachment-picker"
        assert frame["operation"] == "conversation.framework.native"
        assert frame["payload"] == {**IDENTITY, "action": "attachment.select", "payload": {**scope, "limit": 1}}
        frames.append(frame)
        if decision == "busy":
            deliver(frame, code="conversation.framework.attachment_selection_busy")
        elif decision == "limit":
            deliver(frame, code="conversation.framework.attachment_selection_limit")
        elif decision == "cancel":
            assert frames[0]["gateway_request_id"] != frame["gateway_request_id"]
            deliver(frames[0], paths=[str(late)])
            deliver(frame, paths=[])
        elif decision == "select":
            deliver(frame, paths=[str(chosen)])

    gateway.bind(SimpleNamespace(write=desktop))
    roots = SimpleNamespace(data_root=tmp_path / "data", resource_root=tmp_path / "resources")
    roots.data_root.mkdir()
    roots.resource_root.mkdir()
    with closing(NativeConversationHost(roots=roots, model_options=lambda: (), tool_options=lambda: (),
                                        gateway=gateway, enable_plugin_mcp=False)) as host:
        native = host._native_request
        monkeypatch.setattr(host, "_native_request", lambda action, payload, *, timeout:
                            native(action, payload, timeout=0.02 if action == "attachment.select" else timeout))
        runtime = WorkbenchV2SidecarRuntime.__new__(WorkbenchV2SidecarRuntime)
        runtime._interactive_framework = host

        def invoke(operation, **payload):
            replies = []
            responder = SimpleNamespace(complete=replies.append, fail=lambda code: replies.append({"failure": code}))
            wire = {**IDENTITY, "operation": operation, "payload": payload}
            runtime.handle(SidecarRequest(uuid4().hex, NATIVE_INVOKE, {}, wire, 1024 * 1024), responder, None)
            reply, = replies
            return reply

        row = invoke("conversation.framework.session.create", mutation_id=uuid4().hex, project_id=None,
                     title="Attachment picker")["session"]
        scope = {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}
        history = invoke(READ_EVENTS, **scope)
        assert "failure" not in history
        expired_id = uuid4().hex
        assert invoke(ATTACH + "select", **scope, request_id=expired_id, limit=1) == {
            "failure": "conversation.framework.attachment_selection_timed_out",
        }
        assert invoke(READ_EVENTS, **scope) == history
        assert invoke(ATTACH + "select", **scope, request_id=expired_id, limit=1) == {
            "failure": "conversation.framework.attachment_selection_pending",
        }
        assert len(frames) == 1
        for decision in ("busy", "limit"):
            assert invoke(ATTACH + "select", **scope, request_id=uuid4().hex, limit=1) == {
                "failure": "conversation.framework.attachment_selection_" + decision,
            }
        decision = "cancel"
        new_id = uuid4().hex
        assert invoke(ATTACH + "select", **scope, request_id=new_id, limit=1) == {
            "request_id": new_id, "status": "cancelled", "items": [],
        }
        dropped, = gateway.diagnostics()["dropped_host_responses"]
        assert dropped["gateway_request_id"] == frames[0]["gateway_request_id"]
        assert not host.attachments._selections
        assert invoke(ATTACH + "list", **scope) == {"attachments": [], "next_cursor": None}

        decision = "select"
        receipt = invoke(ATTACH + "select", **scope, request_id=uuid4().hex, limit=1)
        item, = receipt["items"]
        assert receipt["status"] == "selected" and item["name"] == chosen.name
        attachment = invoke(ATTACH + "add", **scope, request_id=uuid4().hex, selection_ref=item["selection_ref"])["attachment"]
        assert attachment["name"] == chosen.name
        assert invoke(ATTACH + "list", **scope)["attachments"] == [attachment]


@pytest.mark.parametrize(("action", "fields"), [
    ("attachment.select", {"request_id": "r", "shortcut_ref": "s"}),
    ("attachment.select", {"shortcut_ref": None}),
    ("attachment.desktop", {}),
    ("attachment.select.extra", {}),
])
def test_non_picker_attachment_actions_keep_the_existing_host_route(action, fields):
    owner = SimpleNamespace(_request_actor=object, _native_lock=Lock(), _native_identity=tuple(IDENTITY.values()),
                            _native_gateway=SimpleNamespace(request=lambda **frame: frame))
    result = NativeConversationHost._native_request(owner, action, {"project_id": "p", "limit": 1, **fields})
    assert result["parent_request_id"] == "conversation-framework-native"
