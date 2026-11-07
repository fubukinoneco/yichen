from __future__ import annotations

import io
import json

import pytest

from core.yichen_llm_workbench import sidecar
from core.yichen_llm_workbench.bootstrap_roots import WorkbenchRoots
from core.yichen_llm_workbench.v2.out_of_band_diagnostics import (
    attach_recovery_envelope_diagnostic,
)


def test_bootstrap_diagnostic_uses_deepest_cause_without_private_text() -> None:
    def fail_from_owner() -> None:
        raise OSError(5, "private-token and private-path")

    try:
        fail_from_owner()
    except OSError as cause:
        error = RuntimeError("private configuration")
        error.__cause__ = cause
    diagnostic = sidecar._safe_bootstrap_diagnostic("runtime_construct", error)
    assert diagnostic["stage"] == "runtime_construct"
    assert diagnostic["exception_type"] == "OSError"
    assert diagnostic["errno"] == 5
    assert str(diagnostic["frame_owner"]).endswith("test_sidecar_diagnostics")
    assert diagnostic["frame_function"] == "fail_from_owner"
    assert type(diagnostic["frame_line"]) is int
    assert "private" not in json.dumps(diagnostic)


def test_bootstrap_diagnostic_bounds_cycles_and_rejects_unsafe_components() -> None:
    error = RuntimeError("private")
    error.__cause__ = error
    error.workbench_start_component = "private/token"  # type: ignore[attr-defined]
    diagnostic = sidecar._safe_bootstrap_diagnostic("runtime_start", error)
    assert diagnostic == {"stage": "runtime_start", "exception_type": "RuntimeError"}
    error.workbench_start_component = "web_runtime"  # type: ignore[attr-defined]
    assert sidecar._safe_bootstrap_diagnostic("runtime_start", error)["start_component"] == "web_runtime"


def test_bootstrap_diagnostic_projects_recovery_predicates_without_raw_envelope() -> None:
    error = RuntimeError("private envelope")
    attach_recovery_envelope_diagnostic(
        error,
        {
            "stage": "catalog-compare",
            "reason": "registry-digest-mismatch",
            "failing_execution_alias": "a" * 16,
            "management_registry_sha256_matches": False,
            "health_checked_at_only_mismatch_count": 2,
            "registry_hash_only_unattributed": False,
            "raw_envelope": "must-not-escape",
        },
    )
    diagnostic = sidecar._safe_bootstrap_diagnostic("runtime_start", error)
    assert diagnostic["recovery_envelope"] == {
        "schema": "workbench.recovery-envelope-check.v1",
        "management_registry_sha256_matches": False,
        "registry_hash_only_unattributed": False,
        "health_checked_at_only_mismatch_count": 2,
        "failing_execution_alias": "a" * 16,
        "reason": "registry-digest-mismatch",
        "stage": "catalog-compare",
    }
    assert "private" not in json.dumps(diagnostic)
    assert "must-not-escape" not in json.dumps(diagnostic)


def test_bootstrap_diagnostic_respects_suppressed_context_and_bounds_tokens() -> None:
    try:
        raise OSError(5, "private suppressed context")
    except OSError:
        try:
            raise RuntimeError("public wrapper") from None
        except RuntimeError as error:
            diagnostic = sidecar._safe_bootstrap_diagnostic("runtime_start", error)

    assert diagnostic["exception_type"] == "RuntimeError"
    assert diagnostic["frame_function"] == (
        "test_bootstrap_diagnostic_respects_suppressed_context_and_bounds_tokens"
    )
    assert "errno" not in diagnostic

    long_exception = type("X" * 129, (RuntimeError,), {})("private")
    bounded = sidecar._safe_bootstrap_diagnostic("x" * 129, long_exception)
    assert "stage" not in bounded
    assert "exception_type" not in bounded


def test_missing_session_token_is_attributed_to_auth_stage(
    tmp_path, monkeypatch,
) -> None:
    roots = WorkbenchRoots(tmp_path / "data", tmp_path / "resources")
    monkeypatch.setattr(WorkbenchRoots, "resolve", lambda *args: roots)
    monkeypatch.setattr(sidecar, "_prepend_ocr_python_runtime", lambda root: None)
    monkeypatch.delenv(sidecar.SIDECAR_SESSION_TOKEN_ENV, raising=False)
    output = io.StringIO()
    monkeypatch.setattr(sidecar.sys, "stderr", output)

    assert sidecar.main(
        [
            "--stdio",
            "--data-root",
            str(roots.data_root),
            "--resource-root",
            str(roots.resource_root),
        ]
    ) == 2
    result = json.loads(output.getvalue())
    assert result["error"] == "sidecar.authentication_unavailable"
    diagnostic = result["diagnostic"]
    assert diagnostic["stage"] == "session_auth"
    assert diagnostic["exception_type"] == "WorkbenchBootstrapError"
    assert diagnostic["frame_owner"] == "core.yichen_llm_workbench.sidecar"
    assert diagnostic["frame_function"] == "main"
    assert type(diagnostic["frame_line"]) is int


@pytest.mark.parametrize("failure_stage", ["runtime_construct", "runtime_start"])
def test_main_emits_managed_diagnostic_and_preserves_failure_exit(
    tmp_path, monkeypatch, failure_stage: str,
) -> None:
    roots = WorkbenchRoots(tmp_path / "data", tmp_path / "resources")
    monkeypatch.setattr(WorkbenchRoots, "resolve", lambda *args: roots)
    monkeypatch.setattr(sidecar, "_prepend_ocr_python_runtime", lambda root: None)
    monkeypatch.setattr(sidecar, "health_check", lambda root: {})
    monkeypatch.setenv(sidecar.SIDECAR_SESSION_TOKEN_ENV, "private-token")
    crashes = []
    monkeypatch.setattr(sidecar, "_write_crash_diagnostic", lambda *args: crashes.append(args))
    output = io.StringIO()
    monkeypatch.setattr(sidecar.sys, "stderr", output)

    class FailingRuntime:
        def __init__(self, *args, **kwargs):
            if failure_stage == "runtime_construct":
                raise TypeError("private configuration value")

        def handle(self, *args):
            raise AssertionError("must not serve")

        def start(self):
            raise TypeError("private configuration value")

    monkeypatch.setattr(sidecar, "WorkbenchV2SidecarRuntime", FailingRuntime)
    assert sidecar.main(["--stdio", "--data-root", str(roots.data_root), "--resource-root", str(roots.resource_root)]) == 1
    result = json.loads(output.getvalue())
    assert result["protocol"] == sidecar.BOOTSTRAP_PROTOCOL
    assert result["error"] == "workbench.bootstrap_failed"
    diagnostic = result["diagnostic"]
    assert diagnostic["stage"] == failure_stage
    assert diagnostic["exception_type"] == "TypeError"
    assert str(diagnostic["frame_owner"]).endswith("test_sidecar_diagnostics")
    assert diagnostic["frame_function"] == (
        "__init__" if failure_stage == "runtime_construct" else "start"
    )
    assert type(diagnostic["frame_line"]) is int
    assert len(crashes) == 1
    assert "private" not in output.getvalue()
