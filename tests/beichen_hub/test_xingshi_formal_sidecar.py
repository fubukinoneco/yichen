from __future__ import annotations

import threading
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub.sidecar_application import (
    BEICHEN_SELF_IDENTITY_NAME_OPERATION,
    XINGSHI_FORMAL_CANCEL_OPERATION,
    XINGSHI_FORMAL_POLL_OPERATION,
    XINGSHI_FORMAL_PREPARE_OPERATION,
    XINGSHI_FORMAL_SUBMIT_OPERATION,
    SidecarApplicationRuntime,
)
from core.beichen_hub.sidecar_protocol import SidecarRequest

from .test_sidecar_application import CaptureResponder, resource_fixture


def _request(
    runtime: SidecarApplicationRuntime,
    operation: str,
    payload: dict[str, object],
    *,
    request_id: str,
) -> CaptureResponder:
    responder = CaptureResponder()
    runtime.handle(
        SidecarRequest(
            request_id=request_id,
            operation=operation,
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


def _runtime(tmp_path: Path) -> SidecarApplicationRuntime:
    return SidecarApplicationRuntime(
        SidecarRoots.resolve(
            str(tmp_path / "data"),
            str(resource_fixture(tmp_path / "resources")),
        )
    )


def test_self_identity_name_projection_reads_only_effective_appearance(tmp_path: Path) -> None:
    runtime = _runtime(tmp_path)
    runtime.application = SimpleNamespace(hub_settings=SimpleNamespace(
        load_appearance=lambda: {"ai_name": "Configured name", "avatar_data_url": "not exposed"}
    ))
    response = _request(runtime, BEICHEN_SELF_IDENTITY_NAME_OPERATION, {}, request_id="self-name")
    assert response.result == {"ai_name": "Configured name"}
    rejected = _request(runtime, BEICHEN_SELF_IDENTITY_NAME_OPERATION, {"ai_name": "Spoofed"},
                        request_id="self-name-injected")
    assert rejected.result is None
    assert rejected.failure == ("beichen.self_identity_name_invalid", False)


@pytest.mark.parametrize(
    "operation",
    [
        XINGSHI_FORMAL_PREPARE_OPERATION,
        XINGSHI_FORMAL_SUBMIT_OPERATION,
        XINGSHI_FORMAL_POLL_OPERATION,
        XINGSHI_FORMAL_CANCEL_OPERATION,
    ],
)
def test_formal_lifecycle_entrypoints_fail_closed_before_runtime_start(
    tmp_path: Path,
    operation: str,
) -> None:
    response = _request(
        _runtime(tmp_path),
        operation,
        {},
        request_id=f"invalid-{operation.rsplit('.', 1)[-1]}",
    )
    assert response.result is None
    assert response.failure is not None
    assert response.failure == ("beichen.runtime_not_started", True)


def test_formal_lifecycle_surface_is_only_generic_control() -> None:
    assert {
        XINGSHI_FORMAL_PREPARE_OPERATION,
        XINGSHI_FORMAL_SUBMIT_OPERATION,
        XINGSHI_FORMAL_POLL_OPERATION,
        XINGSHI_FORMAL_CANCEL_OPERATION,
    } == {
        "xingshi.formal.prepare",
        "xingshi.formal.submit",
        "xingshi.formal.poll",
        "xingshi.formal.cancel",
    }
