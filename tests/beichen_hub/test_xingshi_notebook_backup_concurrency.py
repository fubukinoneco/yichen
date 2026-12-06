from __future__ import annotations

import hashlib
import threading
from concurrent.futures import ThreadPoolExecutor

from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub.sidecar_application import (
    XINGSHI_FORMAL_NOTEBOOK_BACKUP_OPERATION,
    SidecarApplicationRuntime,
)
from core.beichen_hub.sidecar_protocol import SidecarRequest

from .test_sidecar_application import CaptureResponder, resource_fixture


def _request(
    runtime: SidecarApplicationRuntime,
    payload: dict[str, object],
    *,
    request_id: str,
) -> CaptureResponder:
    responder = CaptureResponder()
    runtime.handle(
        SidecarRequest(
            request_id=request_id,
            operation=XINGSHI_FORMAL_NOTEBOOK_BACKUP_OPERATION,
            trace={
                "trace_id": "0123456789abcdef0123456789abcdef",
                "span_id": "0123456789abcdef",
            },
            payload=payload,
            max_output_bytes=1_048_576,
        ),
        responder,  # type: ignore[arg-type]
        threading.Event(),
    )
    return responder


def test_concurrent_duplicate_monthly_backup_advances_cursor_once(tmp_path) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    runtime = SidecarApplicationRuntime(roots)
    runtime.start()
    try:
        application = runtime.application
        assert application is not None
        repository = application.xingshi_graph.notebook_v3_repository
        repository.set_active_note(
            "temporary_memo",
            content="Concurrent monthly backup evidence",
            expected_revision=0,
            modified_by="beichen",
        )
        payload = {
            "schema_version": 1,
            "run_id": "monthly-backup-concurrent-run",
            "workspace_id": "workspace-concurrent-1",
            "period_key": "2026-08",
            "postgres_manifest_sha256": "a" * 64,
        }
        barrier = threading.Barrier(2)

        def invoke(index: int) -> CaptureResponder:
            barrier.wait(timeout=5)
            return _request(
                runtime,
                payload,
                request_id=f"notebook-backup-concurrent-{index}",
            )

        with ThreadPoolExecutor(max_workers=2) as executor:
            futures = [executor.submit(invoke, index) for index in (1, 2)]
            responses = [future.result(timeout=15) for future in futures]

        assert all(response.failure is None for response in responses)
        results = [response.result for response in responses]
        assert all(result is not None for result in results)
        first, second = results
        assert first == second
        assert first["verified"] is True
        assert first["status"] == "completed"
        assert first["entry_count"] > 0
        assert first["segment_count"] == 1

        target_id = str(first["target_id"])
        last_seq, cursor_revision = repository.backup_cursor(target_id)
        assert last_seq == first["to_change_seq"]
        assert cursor_revision == 1

        workspace_digest = hashlib.sha256(
            payload["workspace_id"].encode("utf-8")
        ).hexdigest()[:24]
        backup_directory = (
            roots.data_root / "backups" / "xingshi_notebook_v3" / workspace_digest
        )
        assert len(list(backup_directory.glob("notebook_delta_*.manifest.json"))) == 1
    finally:
        runtime.stop()
