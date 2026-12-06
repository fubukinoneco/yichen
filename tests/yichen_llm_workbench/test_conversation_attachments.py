from pathlib import Path
from uuid import uuid4

import pytest

from core.conversation_framework.attachments import (
    ATTACHMENT_COPY_LIMIT, AttachmentError, ConversationAttachments, SelectedFile,
)


def make_store(root: Path, selected: dict, *, allowed=True, existing=lambda *_: False):
    return ConversationAttachments(root, authorize=lambda *_: allowed,
        resolve_selection=lambda conversation, proof: selected[proof], existing_access=existing)


@pytest.mark.parametrize("size,kind", [(11, "copy"), (ATTACHMENT_COPY_LIMIT, "copy"), (ATTACHMENT_COPY_LIMIT + 1, "reference")])
def test_native_selection_size_boundary_and_never_delete_original(tmp_path, size, kind):
    original = tmp_path / "user-file.txt"
    original.write_bytes(b"a" * size)
    selected = {"native-proof": SelectedFile.inspect(original)}
    conversation = uuid4().hex
    request = uuid4().hex
    with_store = make_store(tmp_path / "owned", selected)
    try:
        item = with_store.add(conversation, request_id=request, selection_id="native-proof")
        assert item["kind"] == kind
        assert item["size"] == size
        assert with_store.read(conversation, request, limit=4) == b"aaaa"
        assert with_store.add(conversation, request_id=request, selection_id="native-proof") == item
        assert len(with_store.list(conversation)) == 1
        assert with_store.grants_path(conversation, original, "read") is (kind == "reference")
        assert not with_store.grants_path(conversation, original, "write")
        remove_id = uuid4().hex
        with_store.remove(conversation, attachment_id=request, request_id=remove_id)
        with_store.remove(conversation, attachment_id=request, request_id=remove_id)
        assert not with_store.grants_path(conversation, original, "read")
        assert with_store.list(conversation) == ()
        with_store.delete_owned(conversation)
        assert original.stat().st_size == size
    finally:
        with_store.close()


def test_reference_read_grant_survives_reopen_but_not_removal(tmp_path):
    original = tmp_path / "large.bin"
    with original.open("wb") as stream:
        stream.seek(ATTACHMENT_COPY_LIMIT)
        stream.write(b"z")
    selected = {"receipt": SelectedFile.inspect(original)}
    conversation, request = uuid4().hex, uuid4().hex
    store = make_store(tmp_path / "owned", selected)
    store.add(conversation, request_id=request, selection_id="receipt")
    store.close()
    reopened = make_store(tmp_path / "owned", {})
    try:
        assert reopened.grants_path(conversation, original, "read")
        assert reopened.read(conversation, request, offset=ATTACHMENT_COPY_LIMIT, limit=1) == b"z"
        reopened.delete_owned(conversation)
        assert original.is_file()
        assert not reopened.grants_path(conversation, original, "read")
    finally:
        reopened.close()


def test_existing_write_authority_is_not_replaced_by_attachment_read_grant(tmp_path):
    external = tmp_path / "project.txt"
    external.write_text("business result")
    conversation = uuid4().hex
    store = make_store(tmp_path / "owned", {}, existing=lambda uid, path, op: uid == conversation and path == external)
    try:
        assert store.grants_path(conversation, external, "write")
        store.delete_owned(conversation)
        assert external.read_text() == "business result"
    finally:
        store.close()


def test_untrusted_paths_and_wrong_scope_cannot_import(tmp_path):
    original = tmp_path / "private.txt"
    original.write_text("not selected")
    store = make_store(tmp_path / "owned", {})
    try:
        with pytest.raises(KeyError):
            store.add(uuid4().hex, request_id=uuid4().hex, selection_id=str(original))
    finally:
        store.close()
    denied = make_store(tmp_path / "denied", {"proof": SelectedFile.inspect(original)}, allowed=False)
    try:
        with pytest.raises(AttachmentError, match="denied"):
            denied.add(uuid4().hex, request_id=uuid4().hex, selection_id="proof")
    finally:
        denied.close()
