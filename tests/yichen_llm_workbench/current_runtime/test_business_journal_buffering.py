"""Pinned journal reads keep byte offsets while avoiding per-byte raw reads."""

from datetime import datetime, timedelta, timezone
import io
import os

import pytest

from core.yichen_llm_workbench.v2 import business_journal as module
from core.yichen_llm_workbench.v2.business_journal import (
    BusinessJournal, JournalError, RetentionProtection,
)


NOW = datetime(2026, 10, 19, tzinfo=timezone.utc)
READ_BUFFER_BYTES = 64 * 1024


def append(writer, number, payload=None):
    return writer.append(
        kind="task_admitted" if number == 1 else "task_terminal",
        execution_id=writer.root_execution_id, event_id=f"fixture-event-{number}",
        timestamp=NOW, payload={} if payload is None else payload,
    )


class CountingRaw(io.RawIOBase):
    def __init__(self, raw):
        self.raw, self.requests, self.close_count = raw, [], 0

    def readable(self):
        return self.raw.readable()

    def writable(self):
        return self.raw.writable()

    def seekable(self):
        return self.raw.seekable()

    def fileno(self):
        return self.raw.fileno()

    def tell(self):
        return self.raw.tell()

    def seek(self, offset, whence=0):
        return self.raw.seek(offset, whence)

    def readinto(self, target):
        self.requests.append(len(target))
        return self.raw.readinto(target)

    def close(self):
        if not self.closed:
            self.close_count += 1
            try:
                super().close()
            finally:
                self.raw.close()


@pytest.fixture
def counted_read_handles(monkeypatch):
    opened = []

    def buffered_reader(raw, *, buffer_size):
        assert type(raw) is io.FileIO
        assert raw.readable() and not raw.writable() and raw.seekable()
        assert buffer_size == READ_BUFFER_BYTES
        counted = CountingRaw(raw)
        opened.append(counted)
        return io.BufferedReader(counted, buffer_size=buffer_size)

    monkeypatch.setattr(module, "BufferedReader", buffered_reader)
    return opened


def test_large_catalog_line_uses_bounded_block_reads_of_validated_handle(
    tmp_path, counted_read_handles,
):
    with BusinessJournal(tmp_path / "history") as journal:
        writer = journal.create_root("fixture-large-root")
        location = append(writer, 1, {"synthetic": "x" * (4 * READ_BUFFER_BYTES + 123)})
        writer.close()
        catalog = journal.catalog()
        assert not catalog.source_incomplete
        assert len(catalog.entries) == 1
        assert catalog.entries[0].first_event.location == location
        raw, = counted_read_handles
        assert raw.requests and max(raw.requests) <= READ_BUFFER_BYTES
        assert len(raw.requests) <= (location.length + READ_BUFFER_BYTES - 1) // READ_BUFFER_BYTES + 1
        assert sum(raw.requests) <= location.length + READ_BUFFER_BYTES
        assert raw.closed and raw.raw.closed and raw.close_count == 1


def test_catalog_indexed_reads_and_paged_offsets_keep_canonical_semantics(tmp_path):
    with BusinessJournal(tmp_path / "history") as journal:
        locations = []
        payloads = [{"number": number} for number in (1, 2, 3)]
        payloads[1]["synthetic"] = "\u6d4b" * (READ_BUFFER_BYTES + 7)
        for root in ("fixture-a", "fixture-b"):
            writer = journal.create_root(root)
            locations.append([append(writer, number, payload)
                              for number, payload in enumerate(payloads, 1)])
            writer.close()
        first = journal.catalog(limit=1)
        second = journal.catalog(after_name=first.next_name, limit=1)
        assert not first.source_incomplete and not second.source_incomplete
        assert first.next_name is not None and second.next_name is None
        assert {entry.root_execution_id for entry in (*first.entries, *second.entries)} == {
            "fixture-a", "fixture-b",
        }
        for root_locations in locations:
            root = root_locations[0].root_execution_id
            offset, actual = 0, []
            while True:
                page = journal.read(root, offset=offset, limit=1, scan_byte_limit=1)
                assert not page.diagnostics
                actual.extend(event.location for event in page.events)
                if page.next_offset is None:
                    break
                event, = page.events
                assert page.next_offset == event.location.offset + event.location.length
                offset = page.next_offset
            assert actual == root_locations
            for location, payload in zip(root_locations, payloads):
                event = journal.read_at(location)
                assert event.location == location and event.payload == payload
            filtered = journal.read(root, execution_id="absent", scan_limit=1)
            assert filtered.events == () and not filtered.diagnostics
            assert filtered.next_offset == root_locations[1].offset
            with pytest.raises(ValueError, match="complete record"):
                journal.read(root, offset=3)


def test_writer_stays_raw_and_reader_owns_same_opened_handle(tmp_path, counted_read_handles):
    journal = BusinessJournal(tmp_path / "history")
    writer = journal.create_root("fixture-ownership")
    assert type(writer._stream) is io.FileIO and writer._stream.writable()
    location = append(writer, 1)
    writer.close()
    assert writer._stream.closed
    reader = journal._open(module._filename("fixture-ownership"))
    raw, = counted_read_handles
    assert reader.raw is raw and reader.fileno() == raw.raw.fileno()
    assert not reader.writable() and reader.seekable()
    assert reader.read(1) == b"{" and reader.tell() == 1
    assert reader.seek(location.length - 1) == location.length - 1
    assert reader.read(1) == b"\n" and reader.tell() == location.length
    assert reader.seek(0) == 0
    assert reader.read(location.length).endswith(b"\n")
    reader.close()
    reader.close()
    assert raw.close_count == 1 and raw.raw.closed
    journal.close()
    journal.close()
    with pytest.raises(JournalError, match="journal is closed"):
        journal.catalog()


@pytest.mark.parametrize(("tail", "code"), [
    (b'{"partial":', "partial_tail"),
    (b"not-json\n", "invalid_record"),
    (b"x" * 1025 + b"\n", "oversized_record"),
])
def test_bad_tail_remains_diagnostic_and_is_never_repaired(tmp_path, tail, code):
    directory = tmp_path / "history"
    with BusinessJournal(directory, max_event_bytes=1024) as journal:
        writer = journal.create_root("fixture-tail")
        location = append(writer, 1)
        writer.close()
    path = directory / module._filename("fixture-tail")
    original_event = path.read_bytes()[:location.length]
    path.write_bytes(original_event + tail)
    before = path.read_bytes()
    with BusinessJournal(directory, max_event_bytes=1024) as journal:
        assert not journal.catalog().source_incomplete
        page = journal.read("fixture-tail")
        assert [event.location for event in page.events] == [location]
        assert [(item.code, item.offset) for item in page.diagnostics] == [(code, location.length)]
        assert page.next_offset is None
        assert journal.read_at(location).location == location
    assert path.read_bytes() == before


def test_invalid_catalog_head_still_marks_source_incomplete(tmp_path):
    with BusinessJournal(tmp_path / "history") as journal:
        for root in ("fixture-valid-head", "fixture-invalid-head"):
            writer = journal.create_root(root)
            append(writer, 1)
            writer.close()
        path = journal.directory / module._filename("fixture-invalid-head")
        path.write_bytes(b"not-json\n")
        catalog = journal.catalog()
        assert catalog.source_incomplete
        assert [entry.root_execution_id for entry in catalog.entries] == ["fixture-valid-head"]
        assert path.read_bytes() == b"not-json\n"


def test_cleanup_protection_expiry_and_partial_tail_rewind_are_unchanged(tmp_path):
    roots = {"fixture-retention", "fixture-retention-partial"}
    with BusinessJournal(tmp_path / "history") as journal:
        for root in roots:
            writer = journal.create_root(root)
            location = append(writer, 1, {"synthetic": "x" * (READ_BUFFER_BYTES + 123)})
            writer.close()
            if root.endswith("partial"):
                path = journal.directory / module._filename(root)
                path.write_bytes(path.read_bytes()[:location.length] + b'{"partial":')
                os.utime(path, (NOW.timestamp(), NOW.timestamp()))
        protected = RetentionProtection(frozenset(), frozenset(roots), frozenset())
        result = journal.cleanup(now=NOW + timedelta(days=8), protection=protected)
        assert result.deleted_root_ids == () and len(result.retained_files) == 2
        empty = RetentionProtection(frozenset(), frozenset(), frozenset())
        result = journal.cleanup(now=NOW + timedelta(days=8), protection=empty)
        assert set(result.deleted_root_ids) == roots and result.retained_files == ()


def test_buffer_construction_failure_closes_only_its_original_read_handle(tmp_path, monkeypatch):
    opened = []
    with BusinessJournal(tmp_path / "history") as journal:
        writer = journal.create_root("fixture-buffer-failure")
        append(writer, 1)

        def reject_buffer(raw, *, buffer_size):
            assert buffer_size == READ_BUFFER_BYTES
            assert raw is not writer._stream and raw.fileno() != writer._stream.fileno()
            opened.append(raw)
            raise RuntimeError("synthetic buffer construction failure")

        monkeypatch.setattr(module, "BufferedReader", reject_buffer)
        with pytest.raises(RuntimeError, match="synthetic buffer construction failure"):
            journal.catalog()
        raw, = opened
        assert raw.closed and not writer._stream.closed
        assert append(writer, 2).sequence == 2


def test_unexpected_writable_handle_is_closed_and_never_buffered(tmp_path, monkeypatch):
    with BusinessJournal(tmp_path / "history") as journal:
        path = journal.directory / "synthetic.jsonl"
        path.write_bytes(b"unchanged synthetic bytes")
        writable = io.FileIO(path, "r+")
        if os.name == "nt":
            monkeypatch.setattr(module, "_open_windows_regular_file",
                                lambda *_args, **_kwargs: (writable, None))
        else:
            def fdopen(descriptor, *_args, **_kwargs):
                os.close(descriptor)
                return writable

            monkeypatch.setattr(module.os, "fdopen", fdopen)

        def forbidden_buffer(*_args, **_kwargs):
            raise AssertionError("writable handles must not reach the buffer constructor")

        monkeypatch.setattr(module, "BufferedReader", forbidden_buffer)
        with pytest.raises(JournalError, match="read-only and seekable"):
            journal._open("synthetic.jsonl")
        assert writable.closed and path.read_bytes() == b"unchanged synthetic bytes"
