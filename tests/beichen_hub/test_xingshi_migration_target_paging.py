from __future__ import annotations

from datetime import datetime, timezone
from types import SimpleNamespace

import pytest

from core.beichen_hub.experience_journal.contracts import ExperienceEntry, ExperiencePage
from core.beichen_hub.experience_journal.normalization import ExperienceEnvelopeCodec, ExperienceNormalizerRegistry
from core.beichen_hub.sidecar_protocol import SIDECAR_MAX_FRAME_BYTES, SIDECAR_MAX_RESULT_BYTES, _encode_json
from core.beichen_hub.xingshi_migration import target_paging
from core.beichen_hub.xingshi_migration.native_target import NativeMigrationTarget
from core.beichen_hub.xingshi_migration.target import prepare_migration_history

from .test_experience_journal_lifecycle import _request
from .test_xingshi_migration_target_boundary import _payload


_BUDGET = SIDECAR_MAX_RESULT_BYTES - 4096
_NOW = datetime(2026, 10, 7, tzinfo=timezone.utc)


def _entry(sequence, text):
    request = _request(f"synthetic-target:{sequence}", text)
    normalized = ExperienceNormalizerRegistry().normalize(version="canonical-json-v1", algorithm="sha256",
        producer_id=request.producer_id, envelope=request.envelope)
    return ExperienceEntry(entry_id=f"exp_{sequence:032x}", sequence=sequence, producer_id=request.producer_id,
        idempotency_key=request.idempotency_key, envelope=request.envelope, content_hash=normalized.content_hash,
        journaled_at=_NOW)


class _SyntheticJournalPages:
    def __init__(self, entries):
        self.entries = tuple(entries)

    def source_page(self, *, cursor, limit):
        assert limit == 50
        remaining = tuple(item for item in self.entries if item.sequence > cursor)
        selected = remaining[:limit]
        return ExperiencePage(items=selected, cursor=cursor,
            next_cursor=selected[-1].sequence if selected else cursor,
            has_more=len(remaining) > len(selected), high_watermark=self.entries[-1].sequence if self.entries else 0)


class _SyntheticAllowedCallback:
    def request(self, *, parent_request_id, operation, payload, timeout_seconds):
        assert parent_request_id == "synthetic-exact-trusted-parent"
        assert operation == "xingshi.migration.target.check" and timeout_seconds == 1.0
        assert payload["operation_id"] == "c" * 64
        return {"allowed": True}


def _frame(payload):
    return {"type": "result", "protocol_version": 2, "request_id": "library-" + "f" * 32,
            "sequence": 0, "payload": payload}


def test_extreme_unicode_owner_item_fits_trusted_budget_with_real_wire_frame_headroom():
    entry = _entry(1, "\U0001f600" * ((1_048_576 - 4096) // 4))
    assert ExperienceEnvelopeCodec(4096).encode(entry.envelope).uncompressed_bytes <= 1_048_576
    journal = _SyntheticJournalPages((entry, entry.model_copy(update={"sequence": 2})))
    page = target_paging.target_owner_page(journal, cursor=0, max_output_bytes=_BUDGET)
    assert len(page["items"]) == 1 and page["next_cursor"] == 1 and page["has_more"] is True
    assert page["high_watermark"] == 2
    assert 3_000_000 < len(_encode_json(page)) <= _BUDGET
    assert len(_encode_json(_frame(page))) + 1 < SIDECAR_MAX_FRAME_BYTES
    exact_budget_payload = {"text": "x" * (_BUDGET - len(_encode_json({"text": ""})))}
    assert len(_encode_json(exact_budget_payload)) == _BUDGET
    assert len(_encode_json(_frame(exact_budget_payload))) + 1 < SIDECAR_MAX_FRAME_BYTES


def test_whole_item_cursor_prefixes_never_skip_or_repeat_original_sequences_or_hashes():
    journal = _SyntheticJournalPages(_entry(sequence, "x" * 300) for sequence in range(1, 10))
    original = [item.model_dump(mode="json") for item in journal.entries]
    cursor, collected = 0, []
    while True:
        page = target_paging.target_owner_page(journal, cursor=cursor, max_output_bytes=2600)
        assert page["cursor"] == cursor and page["high_watermark"] == 9
        assert len(_encode_json(page)) <= 2600
        assert page["items"] and page["next_cursor"] == page["items"][-1]["sequence"] > cursor
        collected.extend(page["items"])
        cursor = page["next_cursor"]
        if not page["has_more"]:
            break
    assert collected == original and cursor == 9
    empty = target_paging.target_owner_page(journal, cursor=cursor, max_output_bytes=2600)
    assert empty["items"] == [] and empty["next_cursor"] == cursor and empty["has_more"] is False


def test_page_wire_budget_counts_each_item_once_without_reencoding_a_growing_page(monkeypatch):
    journal = _SyntheticJournalPages(_entry(sequence, "small") for sequence in range(1, 51))
    encode = target_paging._encode_json
    observations = []
    def counted(value):
        observations.append(value)
        return encode(value)
    monkeypatch.setattr(target_paging, "_encode_json", counted)
    page = target_paging.target_owner_page(journal, cursor=0, max_output_bytes=_BUDGET)
    assert len(page["items"]) == 50 and len(observations) == 51
    assert observations[0]["items"] == []
    assert all("items" not in value for value in observations[1:])


@pytest.mark.parametrize("budget", (10, 500))
def test_nonempty_owner_page_cannot_become_a_silent_zero_prefix_or_truncated_item(budget):
    journal = _SyntheticJournalPages((_entry(1, "x" * 1000),))
    with pytest.raises(ValueError, match="native target (page header|item)"):
        target_paging.target_owner_page(journal, cursor=0, max_output_bytes=budget)


def test_historical_binding_shape_remains_bounded_without_an_active_import_port():
    bindings = [{"source_ordinal": index, "source_entry_id": "exp_" + "a" * 32,
        "source_origin_m01_seq": (1 << 63) - 1, "source_journal_content_hash": "a" * 64,
        "source_information_id": "\U0001f600" * 512, "source_final_hash": "b" * 64,
        "target_information_id": "migration:" + "c" * 40, "target_final_hash": "d" * 64,
        "target_journal_content_hash": "e" * 64} for index in range(64)]
    response = {"bindings": bindings}
    assert response["bindings"] == bindings
    assert 65_536 < len(_encode_json(response)) < 512 * 1024 < _BUDGET
    assert len(_encode_json(_frame(response))) + 1 < SIDECAR_MAX_FRAME_BYTES


def test_maximum_source_page_plan_and_real_generated_completion_fit_without_a_new_result_protocol():
    # Maximum response shape only: no 100,000-row owner or fabricated effect receipt.
    prepared = prepare_migration_history(operation_id="c" * 64, package_id="b" * 64,
        workspace_id="\U0001f600" * 512, source_items=(), prepared_at=_NOW)
    final = prepared.completion_final.model_dump(mode="json")
    response = {"source_count": 100_000, "imported_history_sha256": prepared.imported_history_sha256,
        "pages": [[index, index + 1] for index in range(100_000)],
        "completion": {"origin_m01_seq": 1, "information_id": final["information_id"],
            "final_hash": final["final_hash"], "journal_content_hash": prepared.completion_journal_content_hash,
            "inline_snapshot": final}}
    assert 65_536 < len(_encode_json(response)) < 2 * 1024 * 1024 < _BUDGET
    assert len(_encode_json(_frame(response))) + 1 < SIDECAR_MAX_FRAME_BYTES
