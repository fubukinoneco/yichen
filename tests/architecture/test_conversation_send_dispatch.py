from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]


def test_formal_memory_sync_runs_at_read_boundary_not_input_admission() -> None:
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )
    send = main.split("fn beichen_conversation_send(", 1)[1].split(
        "fn beichen_conversation_cancel(", 1
    )[0]
    worker = main.split("fn spawn_beichen_conversation_worker(", 1)[1].split(
        "pub(crate) fn import_pending_repair_evidence_into_m01(", 1
    )[0]
    assert "sync_formal_memory_before_conversation" not in send
    assert "spawn_beichen_conversation_worker(" in send
    assert worker.index("std::thread::spawn(move ||") < worker.index(
        "state.run_conversation("
    )
    assert "sync_formal_memory_before_conversation" not in worker
    read_sync = main.split(".attach_formal_memory_read_sync(", 1)[1].split(
        ".unwrap_or_else(", 1
    )[0]
    assert "xingshi_formal::sync_formal_memory_before_conversation(" in read_sync
    assert main.count("xingshi_formal::sync_formal_memory_before_conversation(") == 1
