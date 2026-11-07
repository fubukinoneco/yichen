import pytest

from core.beichen_hub.runtime_evidence import RuntimeEvidenceService
from core.beichen_hub.xingshi_graph.config import XingshiConfig
from core.beichen_hub.xingshi_graph.service import XingshiGraphService


def test_external_evidence_owns_trace_and_mirror_lifecycle(tmp_path) -> None:
    config = XingshiConfig(data_directory=str(tmp_path))
    evidence = RuntimeEvidenceService(config=config)
    graph = XingshiGraphService(
        config=config,
        evidence_service=evidence,
    )

    with pytest.raises(RuntimeError, match="evidence must start before Xingshi"):
        graph.start()
    assert not graph.notebook_v3_repository.database.started
    assert not evidence.trace_database.started
    assert evidence.system_event_journal.health()["status"] == "stopped"

    evidence.start()
    graph.start()
    try:
        assert evidence.trace_database.started
        assert evidence.system_event_journal.health()["status"] == "healthy"
        assert graph.health()["status"] == "healthy"
        assert (tmp_path / config.notebook_database).is_file()
        assert (tmp_path / config.trace_database).is_file()
        assert not (tmp_path / "memory.sqlite3").exists()
        assert not (tmp_path / "memory_replay.sqlite3").exists()
        assert not (tmp_path / "memory_archive.sqlite3").exists()
    finally:
        graph.stop()
        assert evidence.trace_database.started
        evidence.stop()


def test_evidence_health_exposes_shared_log_without_claiming_m02_ownership(
    tmp_path,
) -> None:
    evidence = RuntimeEvidenceService(
        config=XingshiConfig(data_directory=str(tmp_path))
    )
    evidence.start()
    try:
        roles = evidence.health()["storage_roles"]
        assert roles["m01_full_trace"]["backend"] == "sqlite"
        assert roles["m01_system_event_journal_7d"]["backend"] == "jsonl"
        assert roles["m01_system_event_journal_7d"]["retention_days"] == 7
        assert roles["shared_system_logging"] == {
            "owner": "module01_runtime_evidence",
            "module2_table": False,
            "durable_role": "m01_full_trace",
            "diagnostic_projection_role": "m01_system_event_journal_7d",
            "status": "healthy",
        }
        assert "m02_formal_system_log" not in roles
    finally:
        evidence.stop()
