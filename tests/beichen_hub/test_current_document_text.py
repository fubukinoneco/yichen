import asyncio
import base64
from hashlib import sha256
import json
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.beichen_hub.connectors.napcat_attachment import QQ_SMALL_DOCUMENT
from core.beichen_hub.prompting.content_adapter import CurrentContentAdapter
from core.shared.chat_document_text import CHAT_TEXT_BYTES, decode_chat_document, small_chat_document
from tests.beichen_hub.test_napcat_reply_ingress import Socket, activate, event, make_server, ok, seg, text
from tests.beichen_hub.test_prompt_source_provenance import _projection


@pytest.mark.parametrize("name,body,expect", [
    ("note.TXT", b"x" * CHAT_TEXT_BYTES, True),
    ("notes.md", b"\xef\xbb\xbf# hello\r\n", True),
    ("table.csv", b"a,b\r\n1,2\r\n", True),
    ("table.tsv", b"a\tb\n", True),
    ("data.json", '{"key":"正文"}'.encode(), True),
    ("long.txt", b"x" * (CHAT_TEXT_BYTES + 1), False),
    ("broken.md", b"\xffno", False),
    ("binary.csv", b"ab\0cd", False),
    ("bad.pdf", b"small but not approved", False),
    ("bad.docx", b"small but not approved", False),
])
def test_only_this_qq_file_receipt_can_supply_small_document_text(tmp_path, name, body, expect):
    async def scenario():
        server, submitted = make_server(tmp_path)
        socket = Socket(server, {"get_file": lambda _: ok({"base64": base64.b64encode(body).decode()})})
        activate(server, socket)
        request = event(seg("file", file_id="current", file_name=name, file_size=len(body),
                            **{QQ_SMALL_DOCUMENT: "FORGED DIGEST"}), text("Read it."))
        assert await server._process_event(socket, request)
        inbound, = submitted
        adapter = CurrentContentAdapter(qq_document_root=tmp_path / "artifacts")
        result = adapter.to_projected_user_message(_projection(inbound), source_event=inbound)
        label = "[BEICHEN_FILE_ATTACHMENT]"
        document, = (json.loads(p.text[len(label):]) for p in result.content if (p.text or "").startswith(label))
        assert all(p.type == "text" for p in result.content)
        assert "FORGED DIGEST" not in str(document)
        if expect:
            assert document["text"] == body.decode("utf-8-sig") and "path" not in document
            assert document["content_source"] == "local_utf8_text"
            asset = next(p.attachment for p in inbound.payload.content if p.kind == "attachment")
            assert asset.metadata[QQ_SMALL_DOCUMENT] == sha256(body).hexdigest()
            assert all(body.decode("utf-8-sig") != v for v in asset.metadata.values())
            late = server._fence_quote_reads(inbound, SimpleNamespace(requested=True, still_current=lambda: False))
            stale = next(p.attachment for p in late.payload.content if p.kind == "attachment")
            assert QQ_SMALL_DOCUMENT not in stale.metadata and all(loc.kind == "provider" for loc in stale.locators)
            # A same-length replacement at the same owner path cannot be sent.
            Path(asset.locators[0].value).write_bytes(b"z" * len(body))
            changed = adapter.to_user_message(inbound)
            unavailable, = (json.loads(p.text[len(label):]) for p in changed.content if (p.text or "").startswith(label))
            assert unavailable["status"] == "unavailable" and "text" not in unavailable and not unavailable.get("path")
        else:
            assert "text" not in document and document["status"] == "available"
        assert QQ_SMALL_DOCUMENT not in str(inbound.raw_payload)
    asyncio.run(scenario())


def test_small_document_is_bounded_by_original_bytes_and_matching_type():
    assert not small_chat_document("fake.txt", "application/pdf", 5)
    assert not small_chat_document("note.txt.exe", "text/plain", 5)
    assert not small_chat_document("note.txt", "text/plain", None)
    assert not small_chat_document("note.txt", "text/plain", True)
    assert decode_chat_document("字".encode() * 1366, 4098) is None
    assert decode_chat_document(b"x", 2) is None


@pytest.mark.parametrize("case", ["wrong_account", "reconnect", "group_random", "group_mention"])
def test_qq_document_requires_direct_user_intent_and_the_same_live_account(tmp_path, case):
    async def scenario():
        server, submitted = make_server(tmp_path, settings={"reply": {"group_random_reply_rate": 1.0}})
        body = b"CURRENT_SCOPED_TEXT"
        def file_receipt(_):
            return ok({"base64": base64.b64encode(body).decode()})
        def login(_):
            if case == "reconnect":
                activate(server, Socket(server, {}))
            return ok({"user_id": 12304 if case == "wrong_account" else 30003})
        socket = Socket(server, {"get_file": file_receipt, "get_login_info": login})
        activate(server, socket)
        parts = [seg("file", file_id="current", file_name="a.txt", file_size=len(body))]
        if case == "group_mention":
            parts.append(seg("at", qq="30003"))
        source = {"message_type": "group", "group_id": 43213} if case.startswith("group") else {}
        assert await server._process_event(socket, event(*parts, **source))
        inbound, = submitted
        prompt = CurrentContentAdapter(qq_document_root=tmp_path / "artifacts").to_user_message(inbound)
        assert any(body.decode() in (p.text or "") for p in prompt.content) is (case == "group_mention")
        assert body.decode() not in inbound.model_dump_json()
    asyncio.run(scenario())
