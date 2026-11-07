from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timedelta, timezone
import json
import os
import threading

import pytest

from core.yichen_llm_workbench.v2 import business_journal as module
from core.yichen_llm_workbench.v2.business_journal import (
    BusinessJournal, DuplicateJournalEvent, JournalError,
    JournalWriteUncertain, RetentionProtection,
)


NOW = datetime(2026, 9, 24, tzinfo=timezone.utc)
EMPTY_PROTECTION = RetentionProtection(frozenset(), frozenset(), frozenset())


def append(writer, event_id="admitted", **values):
    defaults = dict(kind="task_admitted", execution_id=writer.root_execution_id,
                    event_id=event_id, timestamp=NOW, payload={"input": "hello"})
    defaults.update(values)
    return writer.append(**defaults)


def test_one_root_body_once_one_encoding_and_location_only_index(tmp_path, monkeypatch):
    real_dumps = json.dumps
    encodes = []

    def encode(value, **kwargs):
        encodes.append(value.get("event_id", "journal_index"))
        return real_dumps(value, **kwargs)

    with BusinessJournal(tmp_path / "history") as journal:
        writer = journal.create_root("root")
        monkeypatch.setattr(module.json, "dumps", encode)
        first = append(writer)
        payload = {"model": "actual-adapted-model", "max_tokens": 8192,
                   "messages": [{"role": "user", "content": "UNIQUE_BODY_SENTINEL"}],
                   "stream": True, "token": "ordinary-business-token"}
        request = append(writer, "request", kind="model_request", execution_id="child",
                         parent_execution_id="root", attempt_id="model-1", payload=payload)
        assert encodes == ["admitted", "request"]
        assert writer.locate("request") == request
        assert not hasattr(request, "payload")
        assert journal.read_at(request).payload == payload
        assert journal.read_at(first).location.sequence == 1
        page = journal.read("root", execution_id="child", attempt_id="model-1")
        assert [event.location for event in page.events] == [request]
        assert not page.diagnostics
        files = list(journal.directory.iterdir())
        assert len(files) == 1
        assert files[0].read_bytes().count(b"UNIQUE_BODY_SENTINEL") == 1
        assert not journal.debug_enabled
        writer.close()
        assert writer.locate("request") is None
        assert writer._index == {}


def test_duplicate_is_explicit_and_not_encoded_again(tmp_path, monkeypatch):
    with BusinessJournal(tmp_path / "history") as journal:
        writer = journal.create_root("root")
        append(writer)

        def forbidden(*_args, **_kwargs):
            raise AssertionError("duplicate must not encode a second body")

        with monkeypatch.context() as patch:
            patch.setattr(module.json, "dumps", forbidden)
            with pytest.raises(DuplicateJournalEvent):
                append(writer, payload={"different": "body"})
        assert len(journal.read("root").events) == 1


def test_concurrent_append_is_sequential_and_not_interleaved(tmp_path):
    with BusinessJournal(tmp_path / "history") as journal:
        writer = journal.create_root("root")
        with ThreadPoolExecutor(max_workers=8) as pool:
            locations = list(pool.map(lambda n: append(writer, str(n), payload={"n": n}), range(80)))
        page = journal.read("root", limit=100)
        assert not page.diagnostics
        assert [event.location.sequence for event in page.events] == list(range(1, 81))
        assert sorted(event.payload["n"] for event in page.events) == list(range(80))
        ordered = sorted(locations, key=lambda location: location.offset)
        assert all(left.offset + left.length == right.offset for left, right in zip(ordered, ordered[1:]))


def test_short_writes_complete_the_same_encoded_event(tmp_path, monkeypatch):
    real_write = os.write
    calls = []

    def short_write(fd, data):
        calls.append(len(data))
        return real_write(fd, data[:17])

    with BusinessJournal(tmp_path / "history") as journal:
        writer = journal.create_root("root")
        monkeypatch.setattr(module.os, "write", short_write)
        location = append(writer)
        assert len(calls) > 1
        assert journal.read_at(location).payload == {"input": "hello"}
        assert len(journal.read("root").events) == 1


def test_partial_write_poison_and_read_diagnostic_do_not_repair(tmp_path, monkeypatch):
    real_write = os.write
    with BusinessJournal(tmp_path / "history") as journal:
        writer = journal.create_root("root")
        append(writer)
        calls = 0

        def fail_after_prefix(fd, data):
            nonlocal calls
            calls += 1
            if calls == 1:
                return real_write(fd, data[:19])
            raise OSError("injected disk failure")

        monkeypatch.setattr(module.os, "write", fail_after_prefix)
        with pytest.raises(JournalWriteUncertain):
            append(writer, "second")
        with pytest.raises(JournalError, match="uncertain"):
            append(writer, "third")
        page = journal.read("root")
        assert [event.location.event_id for event in page.events] == ["admitted"]
        assert [diagnostic.code for diagnostic in page.diagnostics] == ["partial_tail"]
        assert writer.locate("second") is None
        writer.close()
        before = next(journal.directory.iterdir()).read_bytes()
        assert journal.read("root").diagnostics == page.diagnostics
        assert next(journal.directory.iterdir()).read_bytes() == before


def test_zero_progress_and_fsync_failure_disable_writer(tmp_path, monkeypatch):
    with BusinessJournal(tmp_path / "history") as journal:
        writer = journal.create_root("zero")
        with monkeypatch.context() as patch:
            patch.setattr(module.os, "write", lambda *_args: 0)
            with pytest.raises(JournalWriteUncertain):
                append(writer)
        with pytest.raises(JournalError):
            append(writer)
        writer.close()
        writer = journal.create_root("fsync")

        def fail(_fd):
            raise OSError("injected fsync failure")

        monkeypatch.setattr(module.os, "fsync", fail)
        with pytest.raises(JournalWriteUncertain):
            append(writer)
        # A complete visible line is still not proof that fsync succeeded.
        assert len(journal.read("fsync").events) == 1
        with pytest.raises(JournalError):
            append(writer)


def test_history_is_read_only_after_close_and_restart(tmp_path):
    directory = tmp_path / "history"
    with BusinessJournal(directory) as journal:
        writer = journal.create_root("root")
        location = append(writer)
    with BusinessJournal(directory) as restarted:
        assert restarted._writers == {}
        assert restarted.read_at(location).payload == {"input": "hello"}
        with pytest.raises(OSError):
            restarted.create_root("root")
        assert restarted._writers == {}


def test_pages_and_direct_read_do_not_load_entire_history(tmp_path, monkeypatch):
    with BusinessJournal(tmp_path / "history") as journal:
        writer = journal.create_root("root")
        locations = [append(writer, str(n)) for n in range(5)]
        first = journal.read("root", limit=2)
        second = journal.read("root", limit=2, offset=first.next_offset)
        third = journal.read("root", limit=2, offset=second.next_offset)
        assert [len(page.events) for page in (first, second, third)] == [2, 2, 1]
        assert third.next_offset is None
        with pytest.raises(ValueError):
            journal.read("root", offset=3)
        real_decode = journal._decode
        decodes = []

        def decode(line, offset, root):
            decodes.append((offset, len(line)))
            return real_decode(line, offset, root)

        monkeypatch.setattr(journal, "_decode", decode)
        assert journal.read_at(locations[-1]).location == locations[-1]
        assert decodes == [(locations[-1].offset, locations[-1].length)]


def test_retention_uses_timestamps_and_owner_protection_not_mtime(tmp_path):
    with BusinessJournal(tmp_path / "history") as journal:
        for root in ("expired", "active", "unknown", "unacked", "open", "boundary", "recent-child"):
            writer = journal.create_root(root)
            append(writer, timestamp=NOW - timedelta(days=8))
            if root == "boundary":
                append(writer, "edge", timestamp=NOW - timedelta(days=7))
            if root == "recent-child":
                append(writer, "child", execution_id="child", parent_execution_id=root)
            if root != "open":
                writer.close()
        protection = RetentionProtection(frozenset({"active"}), frozenset({"unknown"}), frozenset({"unacked"}))
        result = journal.cleanup(now=NOW, protection=protection)
        assert result.deleted_root_ids == ("expired",)
        assert len(result.retained_files) == 6
        assert len(journal.read("unknown").events) == 1
        assert not hasattr(journal, "recover_tasks")


def test_retention_preserves_partial_invalid_and_empty_history(tmp_path):
    with BusinessJournal(tmp_path / "history") as journal:
        for root in ("partial", "invalid", "empty"):
            writer = journal.create_root(root)
            if root != "empty":
                append(writer, timestamp=NOW - timedelta(days=8))
            writer.close()
        # Test-only fault injection, never journal task recovery or production repair.
        with (journal.directory / module._filename("partial")).open("ab") as stream:
            stream.write(b'{"incomplete":')
        with (journal.directory / module._filename("invalid")).open("ab") as stream:
            stream.write(b'not-json\n')
        result = journal.cleanup(now=NOW, protection=EMPTY_PROTECTION)
        assert not result.deleted_root_ids
        assert len(result.retained_files) == 3
        assert journal.read("invalid").diagnostics[0].code == "invalid_record"


def test_append_does_not_reverify_pinned_ancestors(tmp_path, monkeypatch):
    with BusinessJournal(tmp_path / "history") as journal:
        writer = journal.create_root("root")
        with monkeypatch.context() as patch:
            def forbidden(*_args, **_kwargs):
                raise AssertionError("append must use held descriptor, not revalidate ancestors")
            patch.setattr(module._PinnedDirectoryAuthority, "verify", forbidden)
            patch.setattr(module._PinnedDirectoryAuthority, "verify_live_epoch_hold", forbidden)
            append(writer)
            append(writer, "second")
        assert len(journal.read("root").events) == 2


def test_credentials_and_diagnostics_are_not_ingested_from_neighbors(tmp_path):
    credentials = tmp_path / "credentials.json"
    credentials.write_text('{"api_key":"DO_NOT_INGEST"}', encoding="utf-8")
    with BusinessJournal(tmp_path / "history") as journal:
        writer = journal.create_root("../credentials.json")
        append(writer, payload={"max_tokens": 99, "usage": {"input_tokens": 7}, "token": "business"})
        writer.close()
        assert len(list(journal.directory.iterdir())) == 1
        data = next(journal.directory.iterdir()).read_bytes()
        assert b"DO_NOT_INGEST" not in data
        assert journal.read("../credentials.json").events[0].payload["token"] == "business"
        assert "DO_NOT_INGEST" in credentials.read_text(encoding="utf-8")


def test_external_file_link_is_rejected_without_touching_target(tmp_path):
    target = tmp_path / "credential.json"
    target.write_bytes(b"outside-secret")
    with BusinessJournal(tmp_path / "history") as journal:
        link = journal.directory / module._filename("root")
        try:
            os.link(target, link)
        except OSError:
            pytest.skip("hard links unavailable on this filesystem")
        with pytest.raises(JournalError, match="one link"):
            journal.read("root")
        assert target.read_bytes() == b"outside-secret"


@pytest.mark.parametrize("values", [
    {"kind": "internal_revision"},
    {"kind": "model_request"},
    {"execution_id": "child"},
    {"timestamp": datetime(2026, 9, 24)},
    {"payload": {"usage": float("nan")}},
])
def test_invalid_input_never_publishes_a_record(tmp_path, values):
    with BusinessJournal(tmp_path / "history") as journal:
        writer = journal.create_root("root")
        with pytest.raises(ValueError):
            append(writer, **values)
        assert journal.read("root").events == ()
        assert append(writer).sequence == 1


def test_event_size_bound_and_no_unbounded_tail_read(tmp_path):
    with BusinessJournal(tmp_path / "history", max_event_bytes=1024) as journal:
        writer = journal.create_root("root")
        with pytest.raises(ValueError, match="byte bound"):
            append(writer, payload={"input": "x" * 2000})
        writer.close()
        with (journal.directory / module._filename("root")).open("ab") as stream:
            stream.write(b"x" * 3000)
        assert journal.read("root").diagnostics[0].code == "oversized_record"


def test_filtered_pages_bound_scanned_records_and_bytes(tmp_path):
    with BusinessJournal(tmp_path / "history") as journal:
        writer = journal.create_root("root")
        locations = [append(writer, str(n)) for n in range(7)]
        page = journal.read("root", attempt_id="absent", scan_limit=2)
        assert page.events == () and not page.diagnostics
        assert page.next_offset == locations[2].offset
        page = journal.read("root", attempt_id="absent", offset=page.next_offset,
                            scan_limit=2)
        assert page.events == () and page.next_offset == locations[4].offset
        page = journal.read("root", attempt_id="absent", scan_byte_limit=1)
        assert page.events == () and page.next_offset == locations[1].offset
        writer.close()
        page = journal.read("root", offset=locations[-1].offset, attempt_id="absent")
        assert page.events == () and page.next_offset is None and not page.diagnostics


def test_cleanup_reads_only_bounded_index_not_business_bodies(tmp_path, monkeypatch):
    with BusinessJournal(tmp_path / "history") as journal:
        writer = journal.create_root("root")
        for index in range(20):
            append(writer, str(index), timestamp=NOW - timedelta(days=8),
                   payload={"large_body": "z" * 8192})
        writer.close()
        original_filename = module._filename
        hashes = []

        def filename(root):
            hashes.append(root)
            return original_filename(root)

        def forbidden(*_args):
            raise AssertionError("retention must not decode business bodies")

        monkeypatch.setattr(module, "_filename", filename)
        monkeypatch.setattr(journal, "_decode", forbidden)
        assert journal.cleanup(now=NOW, protection=EMPTY_PROTECTION).deleted_root_ids == ("root",)
        assert hashes == ["root"]


def test_long_root_read_does_not_block_another_root_append(tmp_path, monkeypatch):
    with BusinessJournal(tmp_path / "history") as journal:
        reader_root = journal.create_root("reader")
        other_root = journal.create_root("other")
        append(reader_root)
        entered = threading.Event()
        release = threading.Event()
        original_decode = journal._decode

        def decode(line, offset, root):
            if root == "reader":
                entered.set()
                assert release.wait(5)
            return original_decode(line, offset, root)

        monkeypatch.setattr(journal, "_decode", decode)
        with ThreadPoolExecutor(max_workers=2) as pool:
            reading = pool.submit(journal.read, "reader")
            try:
                assert entered.wait(5)
                writing = pool.submit(append, other_root)
                assert writing.result(timeout=5).root_execution_id == "other"
            finally:
                release.set()
            assert len(reading.result(timeout=5).events) == 1


def test_index_failure_stays_readable_but_not_retention_eligible(tmp_path, monkeypatch):
    real_write = os.write
    with BusinessJournal(tmp_path / "history") as journal:
        writer = journal.create_root("root")
        append(writer, timestamp=NOW - timedelta(days=8))
        calls = 0

        def broken(fd, data):
            nonlocal calls
            calls += 1
            if calls == 1:
                return real_write(fd, data[:13])
            raise OSError("index tail failure")

        with monkeypatch.context() as patch:
            patch.setattr(module.os, "write", broken)
            with pytest.raises(JournalWriteUncertain):
                writer.close()
        assert writer.locate("admitted") is None
        assert "root" not in journal._writers
        page = journal.read("root")
        assert len(page.events) == 1 and page.diagnostics[0].code == "partial_tail"
        assert not journal.cleanup(now=NOW, protection=EMPTY_PROTECTION).deleted_root_ids
