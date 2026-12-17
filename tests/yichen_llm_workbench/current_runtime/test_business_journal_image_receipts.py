from datetime import datetime, timedelta, timezone
import json
import os

import pytest

from core.yichen_llm_workbench.v2 import business_journal as codec
from core.yichen_llm_workbench.v2.business_journal import (
    BusinessJournal, DuplicateJournalEvent, JournalWriteUncertain, RetentionProtection, TOOL_IMAGE_RECEIPT_SCHEMA, _filename,
)


_NOW = datetime.now(timezone.utc)


def _append(writer, kind, event_id, *, payload=None, attempt_id=None):
    return writer.append(kind=kind, execution_id=writer.root_execution_id, event_id=event_id,
        timestamp=_NOW, payload={} if payload is None else payload, attempt_id=attempt_id)


def _receipt(root="root", *, tool_attempt="tool-attempt", provider_attempt="provider-attempt"):
    return {"attachment_ref": "original-image", "media_type": "image/png", "sha256": "a" * 64,
        "execution_id": root, "tool_attempt_ref": tool_attempt, "provider_attempt_ref": provider_attempt,
        "transport_call_id": "model-wire:" + "b" * 32}


def test_receipts_have_independent_offsets_and_cannot_be_rebound_or_duplicated(tmp_path):
    with BusinessJournal(tmp_path) as journal:
        writer = journal.create_root("root")
        _append(writer, "task_admitted", "admitted")
        assert journal.read("root", schema=TOOL_IMAGE_RECEIPT_SCHEMA).events == ()
        with pytest.raises(ValueError, match="original attempts"):
            _append(writer, "tool_image_delivered", "wrong", payload=_receipt(root="foreign"), attempt_id="provider-attempt")
        with pytest.raises(ValueError, match="invalid image delivery receipt"):
            _append(writer, "tool_image_delivered", "invalid", payload={**_receipt(), "sha256": "fake"}, attempt_id="provider-attempt")
        assert not (tmp_path / _filename("root", schema=TOOL_IMAGE_RECEIPT_SCHEMA)).exists()
        first = _append(writer, "tool_image_delivered", "first", payload=_receipt(), attempt_id="provider-attempt")
        assert writer.locate("first") == first
        with pytest.raises(DuplicateJournalEvent):
            _append(writer, "task_terminal", "first")
        with pytest.raises(DuplicateJournalEvent, match="already has a delivery receipt"):
            _append(writer, "tool_image_delivered", "duplicate", payload=_receipt(provider_attempt="second-provider"),
                attempt_id="second-provider")
        second = _append(writer, "tool_image_delivered", "second", payload=_receipt(tool_attempt="second-tool", provider_attempt="second-provider"),
            attempt_id="second-provider")
        _append(writer, "task_terminal", "terminal")
        _append(writer, "terminal_report_ack", "ack")
    with BusinessJournal(tmp_path) as journal:
        assert [event.location.sequence for event in journal.read("root").events] == [1, 2, 3]
        assert [event.location.kind for event in journal.read("root").events] == ["task_admitted", "task_terminal", "terminal_report_ack"]
        assert journal.catalog().entries[0].root_execution_id == "root"
        page = journal.read("root", schema=TOOL_IMAGE_RECEIPT_SCHEMA, limit=1)
        assert page.events[0].location == first and first.offset == 0
        assert page.next_offset == second.offset
        next_page = journal.read("root", schema=TOOL_IMAGE_RECEIPT_SCHEMA, offset=page.next_offset)
        assert not next_page.diagnostics and next_page.next_offset is None
        assert next_page.events[0] == journal.read_at(second)
        assert set(next_page.events[0].payload) == set(_receipt())


def test_development_inline_history_is_read_only_and_side_tail_cannot_hide_an_ack(tmp_path):
    root, side_root = "development", "current"
    old_file = tmp_path / _filename(root)
    current_main = tmp_path / _filename(side_root)
    current_receipts = tmp_path / _filename(side_root, schema=TOOL_IMAGE_RECEIPT_SCHEMA)
    lines = []
    for sequence, kind in enumerate(("task_admitted", "tool_image_delivered", "terminal_report_ack"), 1):
        lines.append({"schema": 1, "root_execution_id": root, "execution_id": root, "parent_execution_id": None,
            "attempt_id": "old-provider" if sequence == 2 else None, "event_id": str(sequence), "kind": kind,
            "timestamp": _NOW.isoformat(), "sequence": sequence, "payload": {"legacy": True}})
    original = b"".join((json.dumps(row) + "\n").encode("ascii") for row in lines)
    old_file.write_bytes(original)
    with BusinessJournal(tmp_path) as journal:
        writer = journal.create_root(side_root)
        _append(writer, "task_admitted", "admitted")
        _append(writer, "tool_image_delivered", "receipt", payload=_receipt(side_root), attempt_id="provider-attempt")
        _append(writer, "terminal_report_ack", "ack")
    main_bytes, receipt_bytes = current_main.read_bytes(), current_receipts.read_bytes()
    current_receipts.write_bytes(receipt_bytes[:24])
    with BusinessJournal(tmp_path) as journal:
        legacy = journal.read(root)
        assert [event.location.kind for event in legacy.events] == [row["kind"] for row in lines]
        assert not legacy.diagnostics
        assert journal.read(root, schema=TOOL_IMAGE_RECEIPT_SCHEMA).events == ()
        side = journal.read(side_root, schema=TOOL_IMAGE_RECEIPT_SCHEMA)
        assert not side.events and side.diagnostics[0].code == "partial_tail"
        assert [event.location.kind for event in journal.read(side_root).events] == ["task_admitted", "terminal_report_ack"]
        assert journal.catalog().source_incomplete is False
    assert old_file.read_bytes() == original and current_main.read_bytes() == main_bytes


def test_uncertain_receipt_append_does_not_disable_original_business_record(tmp_path, monkeypatch):
    real_write = codec._write_record

    def partial_write(stream, encoded):
        if b'"kind":"tool_image_delivered"' in encoded:
            os.write(stream.fileno(), encoded[:12])
            raise OSError("injected interrupted receipt")
        real_write(stream, encoded)

    monkeypatch.setattr(codec, "_write_record", partial_write)
    with BusinessJournal(tmp_path) as journal:
        writer = journal.create_root("root")
        _append(writer, "task_admitted", "admitted")
        with pytest.raises(JournalWriteUncertain):
            _append(writer, "tool_image_delivered", "receipt", payload=_receipt(), attempt_id="provider-attempt")
        assert writer.can_append
        _append(writer, "task_terminal", "terminal", payload={"disposition": "failed"})
        _append(writer, "terminal_report_ack", "ack")
    with BusinessJournal(tmp_path) as journal:
        assert journal.read("root", schema=TOOL_IMAGE_RECEIPT_SCHEMA).diagnostics[0].code == "partial_tail"
        page = journal.read("root")
        assert not page.diagnostics
        assert page.events[-2].payload == {"disposition": "failed"}
        assert page.events[-1].location.kind == "terminal_report_ack"


def test_receipt_retention_follows_a_proven_owner_expiry_and_keeps_orphans(tmp_path):
    image_file = tmp_path / _filename("root", schema=TOOL_IMAGE_RECEIPT_SCHEMA)
    orphan = tmp_path / _filename("orphan", schema=TOOL_IMAGE_RECEIPT_SCHEMA)
    later = _NOW + timedelta(days=8)
    with BusinessJournal(tmp_path) as journal:
        writer = journal.create_root("root")
        _append(writer, "task_admitted", "admitted")
        _append(writer, "tool_image_delivered", "receipt", payload=_receipt(), attempt_id="provider-attempt")
        writer.close()
        orphan.write_bytes(b"fixture orphan\n")
        hold = RetentionProtection(frozenset(), frozenset({"root"}), frozenset())
        assert set(journal.cleanup(now=later, protection=hold).retained_files) == {image_file.name, orphan.name, _filename("root")}
        release = RetentionProtection(frozenset(), frozenset(), frozenset())
        result = journal.cleanup(now=later, protection=release)
        assert result.deleted_root_ids == ("root",)
        assert set(result.deleted_file_names) == {image_file.name, _filename("root")}
        assert result.retained_files == (orphan.name,) and orphan.read_bytes() == b"fixture orphan\n"
