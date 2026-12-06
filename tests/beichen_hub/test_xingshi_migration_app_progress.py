"""Pure fixture observations preserve callback behavior; no native authority claim."""
from __future__ import annotations

import json
from pathlib import Path

import pytest

from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError


@pytest.fixture
def progress_class(monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).resolve().parents[1] / "fixtures"))
    from xingshi_migration_app_progress import FixtureMigrationProgress
    return FixtureMigrationProgress


def test_progress_calls_original_disclosure_and_records_only_fixed_metadata(progress_class, tmp_path):
    path = tmp_path / "progress.json"
    progress = progress_class(path)
    calls = []
    event = object()

    def original(**kwargs):
        calls.append(kwargs)
        return True

    observed = progress.observe_disclosure(original)
    assert observed(capability_id="beichen.xingshi.migration.seal", run_id="private-run", root_event=event) is True
    assert calls == [{"capability_id": "beichen.xingshi.migration.seal", "run_id": "private-run", "root_event": event}]
    assert not path.exists(), "observing each qualification does not add a disk round trip"
    progress.record("xingshi_migration_seal", "describe_begin", cancelled=False)
    metadata = json.loads(path.read_text(encoding="ascii"))
    assert metadata[-1]["qualification_calls"] == 1
    assert metadata[-1]["last_qualification"]["allowed"] is True
    assert "private-run" not in path.read_text(encoding="ascii")


def test_progress_keeps_original_rejection_and_shutdown_classification(progress_class, tmp_path):
    path = tmp_path / "progress.json"
    progress = progress_class(path)
    error = SidecarHostGatewayError("xingshi.migration.scope_changed")

    def original(**_kwargs):
        raise error

    with pytest.raises(SidecarHostGatewayError) as caught:
        progress.observe_disclosure(original)(capability_id="beichen.xingshi.migration.seal", run_id="run", root_event=object())
    assert caught.value is error
    progress.record("xingshi_migration_seal", "tool_failed", cancelled=True, error=error)
    metadata = json.loads(path.read_text(encoding="ascii"))[-1]
    assert metadata["cancelled"] is True
    assert metadata["last_qualification"]["allowed"] is False
    assert metadata["last_qualification"]["failure_code"] == "xingshi.migration.scope_changed"
    assert metadata["failure_code"] == "xingshi.migration.scope_changed"


def test_progress_rejects_unfixed_fields_drops_private_error_and_stays_bounded(progress_class, tmp_path):
    path = tmp_path / "progress.json"
    progress = progress_class(path)
    with pytest.raises(ValueError):
        progress.record("private tool name", "describe_begin", cancelled=False)
    for _ in range(130):
        progress.record("xingshi_migration_status", "tool_failed", cancelled=False,
                        error=SidecarHostGatewayError("private payload must not be written"))
    content = path.read_text(encoding="ascii")
    assert "private payload" not in content
    metadata = json.loads(content)
    assert len(metadata) == 128
    assert all(record["failure_code"] is None for record in metadata)


def test_progress_preserves_optional_one_set_call_and_counts_requested_definitions(progress_class, tmp_path):
    path = tmp_path / "progress.json"
    progress = progress_class(path)
    calls = []
    event = object()
    names = ("beichen.xingshi.migration.sources", "beichen.xingshi.migration.read")

    class Original:
        def __call__(self, **_kwargs):
            raise AssertionError("set observations must not call the scalar owner")

        def qualified_definitions(self, **kwargs):
            calls.append(kwargs)
            return frozenset(names[:1])

    observed = progress.observe_disclosure(Original())
    assert observed.qualified_definitions(capability_ids=names, run_id="private-run", root_event=event) == frozenset(names[:1])
    assert calls == [{"capability_ids":names,"run_id":"private-run","root_event":event}]
    assert not path.exists()
    progress.record("xingshi_migration_sources", "definition_freeze_end", cancelled=False)
    metadata = json.loads(path.read_text(encoding="ascii"))[-1]
    assert (metadata["qualification_calls"], metadata["batch_qualification_calls"], metadata["scalar_qualification_calls"], metadata["definition_checks"]) == (1, 1, 0, 2)
    assert metadata["last_qualification"]["allowed_count"] == 1
    assert metadata["utc"].endswith("+00:00")
    assert "private-run" not in path.read_text(encoding="ascii")
