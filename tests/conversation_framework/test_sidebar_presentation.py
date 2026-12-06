from base64 import b64decode
from hashlib import sha256
from types import SimpleNamespace
from uuid import uuid4

import pytest

from core.conversation_framework import FRAMEWORK_OPERATIONS, FrameworkError
from core.conversation_framework.attachments import MAX_READ_BYTES, AttachmentError
from core.conversation_framework.native_host import NativeConversationHost
from core.conversation_framework.presentation import (
    ACK_PRESENTATION, CLOSE_PRESENTATION, PRESENTATION_OPERATIONS, READ_PRESENTATION,
)


def uid():
    return uuid4().hex


@pytest.fixture
def sidebar(tmp_path):
    selected = tmp_path / "selected.mp4"
    payload = b"\0\0\0\x1cftypmp42" + b"\xff" * MAX_READ_BYTES
    selected.write_bytes(payload)

    class Gateway:
        def request(self, **kwargs):
            assert kwargs["payload"]["action"] == "attachment.select"
            return {"paths": [str(selected)]}

    host = NativeConversationHost(roots=SimpleNamespace(data_root=tmp_path / "private"),
        model_options=lambda: (), tool_options=lambda: (), gateway=Gateway(), enable_plugin_mcp=False)
    native = {"owner_person_id": "owner", "subject_id": "principal", "workspace_id": "workspace", "identity_epoch": "epoch"}

    def invoke(operation, request, **kwargs):
        with host.invocation({**native, "operation": operation, "payload": request}, **kwargs) as value:
            return host.dispatch(value.operation, value.payload)

    def session():
        row = invoke("conversation.framework.session.create", {"mutation_id": uid(), "project_id": None, "title": "Sidebar"})["session"]
        return host._catalog.state.sessions[row["session"]["conversation_id"]]

    now = [0.0]
    host.presentation._now = lambda: now[0]
    try:
        yield SimpleNamespace(host=host, invoke=invoke, session=session, now=now, payload=payload)
    finally:
        host.close()


def target(session, projection_id=None):
    return {"project_id": session.project_id, "conversation_id": session.conversation_id,
            "owner_epoch": session.owner_epoch, "projection_id": projection_id or uid()}


def test_sidebar_is_backend_owned_and_only_exact_display_can_confirm(sidebar):
    session, other = sidebar.session(), sidebar.session()
    actor = sidebar.host._bound_actor("principal", "workspace")
    presentation = sidebar.host.presentation
    identifier = uid()
    active = target(session)
    assert PRESENTATION_OPERATIONS.isdisjoint(FRAMEWORK_OPERATIONS)
    assert presentation.offer(actor, session, action="sidebar_show", operation_id=identifier,
                              arguments={"view": "browser"}) == {"action": "sidebar_show", "state": "pending"}
    assert presentation.receipt(actor, session, operation_id=identifier)["state"] == "pending"
    assert presentation.receipt(actor, other, operation_id=identifier) is None
    assert sidebar.invoke(READ_PRESENTATION, target(other))["intent"] is None
    with pytest.raises(FrameworkError, match="presentation_unavailable"):
        sidebar.invoke(READ_PRESENTATION, {**active, "owner_epoch": session.owner_epoch + 1})
    with pytest.raises(FrameworkError, match="native_operation_denied"):
        sidebar.invoke(READ_PRESENTATION, active, _control_only=True)
    with pytest.raises(FrameworkError, match="actor_denied"):
        sidebar.host.dispatch(READ_PRESENTATION, active)
    with pytest.raises(FrameworkError, match="presentation_unavailable"):
        sidebar.invoke(ACK_PRESENTATION, {**active, "intent_id": identifier, "state": "applied"})
    assert sidebar.invoke(READ_PRESENTATION, active)["intent"] == {
        "intent_id": identifier, "action": "sidebar_show", "view": "browser",
    }
    assert sidebar.invoke(READ_PRESENTATION, target(session))["intent"] is None
    assert presentation.receipt(actor, session, operation_id=identifier)["state"] == "pending"
    with pytest.raises(FrameworkError, match="presentation_unavailable"):
        sidebar.invoke(ACK_PRESENTATION, {**target(session), "intent_id": identifier, "state": "applied"})
    for _ in range(2):
        sidebar.invoke(ACK_PRESENTATION, {**active, "intent_id": identifier, "state": "applied"})
    assert presentation.receipt(actor, session, operation_id=identifier)["state"] == "applied"
    assert presentation.offer(actor, session, action="sidebar_show", operation_id=identifier,
                              arguments={"view": "browser"})["state"] == "applied"
    assert sidebar.invoke(READ_PRESENTATION, target(session))["intent"] is None


def test_sidebar_expiry_supersession_revocation_and_closed_projection_do_not_replay(sidebar):
    session = sidebar.session()
    actor = sidebar.host._bound_actor("principal", "workspace")
    presentation = sidebar.host.presentation

    def offer(action, **args):
        identifier = uid()
        assert presentation.offer(actor, session, action=action, operation_id=identifier, arguments=args)["state"] == "pending"
        return identifier

    def state(identifier):
        return presentation.receipt(actor, session, operation_id=identifier)["state"]

    first, second = offer("sidebar_show", view="files"), offer("sidebar_hide")
    assert state(first) == "superseded"
    active = target(session)
    assert sidebar.invoke(READ_PRESENTATION, active)["intent"]["intent_id"] == second
    sidebar.invoke(CLOSE_PRESENTATION, target(session))
    assert state(second) == "pending"
    sidebar.invoke(CLOSE_PRESENTATION, active)
    assert state(second) == "unconfirmed"
    assert sidebar.invoke(READ_PRESENTATION, target(session))["intent"] is None
    third = offer("sidebar_show", view="timeline")
    sidebar.now[0] += 31
    assert state(third) == "expired"
    assert sidebar.invoke(READ_PRESENTATION, target(session))["intent"] is None
    fourth = offer("sidebar_preview", attachment_id=uid())
    sidebar.host._catalog.state.sessions[session.conversation_id] = session.model_copy(
        update={"permission_revision": session.permission_revision + 1})
    assert sidebar.invoke(READ_PRESENTATION, target(session))["intent"] is None
    assert state(fourth) == "blocked"
    with pytest.raises(FrameworkError, match="presentation_request_invalid"):
        presentation.offer(actor, session, action="sidebar_preview", operation_id=uid(), arguments={"path": "I:/private"})


def test_visual_preview_uses_only_exact_scoped_copy_chunks(sidebar):
    session, other = sidebar.session(), sidebar.session()
    scope = {"project_id": session.project_id, "conversation_id": session.conversation_id}
    selection = sidebar.invoke("conversation.framework.attachment.select", {**scope, "request_id": uid(), "limit": 1})
    operation = "conversation.framework.attachment.visual_preview"
    attachment_id = uid()
    sidebar.invoke("conversation.framework.attachment.add", {**scope, "request_id": attachment_id,
                   "selection_ref": selection["items"][0]["selection_ref"]})
    request = {**scope, "attachment_id": attachment_id, "offset": 0}
    with pytest.raises(FrameworkError, match="attachment_scope_denied"):
        sidebar.invoke(operation, {**request, "conversation_id": other.conversation_id})
    with pytest.raises(AttachmentError, match="attachment_unavailable"):
        sidebar.invoke(operation, {**request, "project_id": other.project_id, "conversation_id": other.conversation_id})
    first = sidebar.invoke(operation, request)
    assert first["size_bytes"] == len(sidebar.payload)
    assert first["sha256"] == sha256(sidebar.payload).hexdigest()
    assert len(b64decode(first["bytes_base64"])) == MAX_READ_BYTES
    next_chunk = {**request, "offset": MAX_READ_BYTES}
    with pytest.raises(AttachmentError, match="attachment_changed"):
        sidebar.invoke(operation, {**next_chunk, "expected_sha256": "0" * 64})
    second = sidebar.invoke(operation, {**next_chunk, "expected_sha256": first["sha256"]})
    assert b64decode(first["bytes_base64"]) + b64decode(second["bytes_base64"]) == sidebar.payload
    sidebar.invoke("conversation.framework.attachment.remove", {**scope, "request_id": uid(), "attachment_id": attachment_id})
    with pytest.raises(AttachmentError, match="attachment_unavailable"):
        sidebar.invoke(operation, request)
