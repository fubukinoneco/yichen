from types import SimpleNamespace
from uuid import uuid4

from pydantic import ValidationError
import pytest

from core.conversation_framework.attachment_port import AttachmentPort
from core.conversation_framework.attachments import ATTACHMENT_COPY_LIMIT, AttachmentError
from core.conversation_framework.contracts import FrameworkError


class Host:
    def __init__(self, native_receipt):
        self.actor = object()
        self.project = uuid4().hex
        self.allowed = True
        self.native_receipt = native_receipt
        self.native_calls = []

    def _actor(self):
        return self.actor

    def attachment_scope(self, conversation, right):
        assert right in {"attach", "read"}
        if not self.allowed:
            raise FrameworkError("attachment_denied")
        return self.actor, SimpleNamespace(project_id=self.project, directory_grant_refs=())

    def authorize_attachment(self, _conversation, _operation):
        return self.allowed

    def _native_request(self, action, payload, *, timeout):
        assert action in {"attachment.select", "attachment.desktop"} and timeout <= 90
        self.native_calls.append(payload)
        return {"performed": True} if action == "attachment.desktop" else self.native_receipt


def select(port, **request):
    return port.dispatch("conversation.framework.attachment.select", request)


def add(port, scope, selected):
    return port.dispatch("conversation.framework.attachment.add", {
        **scope, "request_id": uuid4().hex, "selection_ref": selected["selection_ref"],
    })["attachment"]


def test_drop_selection_uses_existing_copy_boundary_and_original_read_grant_only(tmp_path):
    small, large = tmp_path / "small.txt", tmp_path / "large.txt"
    for path, size in ((small, ATTACHMENT_COPY_LIMIT), (large, ATTACHMENT_COPY_LIMIT + 1)):
        with path.open("wb") as stream:
            stream.truncate(size)
    host = Host({"paths": [str(small), str(large)]})
    scope = {"project_id": host.project, "conversation_id": uuid4().hex}
    request = {**scope, "request_id": uuid4().hex, "shortcut_ref": uuid4().hex, "limit": 2}
    port = AttachmentPort(host, tmp_path / "owned")
    try:
        with pytest.raises(ValidationError):
            select(port, **request, paths=[str(small)])
        host.allowed = False
        with pytest.raises(FrameworkError, match="attachment_denied"):
            select(port, **request)
        assert host.native_calls == []
        host.allowed = True
        receipt = select(port, **request)
        assert host.native_calls == [request]
        assert select(port, **request) == receipt
        with pytest.raises(FrameworkError, match="attachment_selection_conflict"):
            select(port, **(request | {"shortcut_ref": uuid4().hex}))
        assert host.native_calls == [request]
        with pytest.raises(FrameworkError, match="attachment_selection_expired"):
            add(port, scope | {"conversation_id": uuid4().hex}, receipt["items"][0])
        original_actor, host.actor = host.actor, object()
        with pytest.raises(FrameworkError, match="attachment_selection_expired"):
            add(port, scope, receipt["items"][0])
        host.actor = original_actor
        copy, reference = [add(port, scope, selected) for selected in receipt["items"]]
        assert (copy["kind"], reference["kind"]) == ("copy", "reference")
        assert set(reference) == {"id", "name", "kind", "size"}
        thread = scope["conversation_id"]
        assert not port.owner.grants_path(thread, small, "read")
        assert port.owner.grants_path(thread, large, "read")
        assert not port.owner.grants_path(thread, large, "write")
        port.dispatch("conversation.framework.attachment.remove", {
            **scope, "request_id": uuid4().hex, "attachment_id": reference["id"],
        })
        assert large.exists() and not port.owner.grants_path(thread, large, "read")
    finally:
        port.close()


def test_clipboard_receipt_keeps_native_image_name_and_cannot_become_a_reference(tmp_path):
    native_source = tmp_path / "private-generated-name.png"
    native_source.write_bytes(b"image staged and validated by native owner")
    host = Host({"paths": [str(native_source)], "clipboard_name": "clipboard.png"})
    scope = {"project_id": host.project, "conversation_id": uuid4().hex}
    port = AttachmentPort(host, tmp_path / "owned")
    try:
        with pytest.raises(FrameworkError, match="attachment_selection_invalid"):
            select(port, **scope, request_id=uuid4().hex, limit=1)
        receipt = select(port, **scope, request_id=uuid4().hex, shortcut_ref=uuid4().hex, limit=1)
        selected = receipt["items"][0]
        assert selected["name"] == "clipboard.png"
        copy = add(port, scope, selected)
        assert (copy["name"], copy["kind"]) == ("clipboard.png", "copy")
        with native_source.open("r+b") as stream:
            stream.truncate(ATTACHMENT_COPY_LIMIT + 1)
        with pytest.raises(AttachmentError, match="selected_file_changed"):
            add(port, scope, selected)
        assert not port.owner.grants_path(scope["conversation_id"], native_source, "read")
    finally:
        port.close()


def test_desktop_action_uses_only_the_exact_live_attachment_record(tmp_path):
    source = tmp_path / "report.txt"
    source.write_text("report", encoding="utf-8")
    host = Host({"paths": [str(source)]})
    scope = {"project_id": host.project, "conversation_id": uuid4().hex}
    port = AttachmentPort(host, tmp_path / "owned")
    action = "conversation.framework.attachment.desktop"
    try:
        selected = select(port, **scope, request_id=uuid4().hex, limit=1)["items"][0]
        attachment = add(port, scope, selected)
        request = {**scope, "attachment_id": attachment["id"], "admission_ref": uuid4().hex, "action": "copy"}
        owned = port.owner.root / "copies" / scope["conversation_id"] / attachment["id"]
        assert port.dispatch(action, request) == {"performed": True}
        assert host.native_calls[-1] == {**request, "path": str(owned), "name": "report.txt", "copied": True}
        with pytest.raises(ValidationError):
            port.dispatch(action, request | {"path": str(source)})
        with pytest.raises(FrameworkError, match="attachment_scope_denied"):
            port.dispatch(action, request | {"project_id": uuid4().hex})
        with pytest.raises(AttachmentError, match="attachment_unavailable"):
            port.dispatch(action, request | {"attachment_id": uuid4().hex})
        owned.write_text("forged", encoding="utf-8")
        with pytest.raises(AttachmentError, match="selected_file_changed"):
            port.dispatch(action, request)
        assert len(host.native_calls) == 2
    finally:
        port.close()
