from __future__ import annotations

import threading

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


def test_notebook_monthly_backup_operation_is_verified_and_run_idempotent(
    tmp_path,
) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    runtime = SidecarApplicationRuntime(roots)
    runtime.start()
    try:
        application = runtime.application
        assert application is not None
        application.xingshi_graph.notebook_v3_repository.set_active_note(
            "temporary_memo",
            content="Monthly backup evidence",
            expected_revision=0,
            modified_by="beichen",
        )
        payload = {
            "schema_version": 1,
            "run_id": "monthly-backup-run-1",
            "workspace_id": "workspace-1",
            "period_key": "2026-08",
            "postgres_manifest_sha256": "a" * 64,
        }
        first = _request(runtime, payload, request_id="notebook-backup-1")
        assert first.failure is None
        assert first.result is not None
        assert first.result["verified"] is True
        assert first.result["status"] == "completed"
        assert first.result["entry_count"] > 0
        assert first.result["segment_sha256"]
        assert first.result["manifest_sha256"]
        assert len(first.result["chain_sha256"]) == 64
        assert first.result["segment_count"] == 1

        duplicate = _request(runtime, payload, request_id="notebook-backup-2")
        assert duplicate.failure is None
        assert duplicate.result == first.result

        noop_payload = {
            **payload,
            "run_id": "monthly-backup-run-2",
        }
        noop = _request(runtime, noop_payload, request_id="notebook-backup-3")
        assert noop.failure is None
        assert noop.result is not None
        assert noop.result["verified"] is True
        assert noop.result["status"] == "noop"
        assert noop.result["from_change_seq"] == noop.result["to_change_seq"]
        assert noop.result["segment_file"] is None
        assert noop.result["chain_sha256"] == first.result["chain_sha256"]
        assert noop.result["segment_count"] == first.result["segment_count"]

        invalid = _request(
            runtime,
            {**payload, "workspace_override": "forbidden"},
            request_id="notebook-backup-invalid",
        )
        assert invalid.failure == (
            "xingshi.formal.notebook_backup_request_invalid",
            False,
        )
    finally:
        runtime.stop()
