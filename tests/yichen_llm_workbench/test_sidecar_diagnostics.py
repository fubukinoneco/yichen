from __future__ import annotations

import io
import json
from pathlib import Path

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


def test_bootstrap_diagnostic_keeps_generator_location_without_payload() -> None:
    try:
        next(value.is_dir() for value in ("private-path",))
    except AttributeError as error:
        diagnostic = sidecar._safe_bootstrap_diagnostic("runtime_start", error)
    else:
        pytest.fail("expected a generator traceback")

    assert diagnostic["exception_type"] == "AttributeError"
    assert str(diagnostic["frame_owner"]).endswith("test_sidecar_diagnostics")
    assert diagnostic["frame_function"] == "generator_expression"
    assert isinstance(diagnostic["frame_line"], int)
    assert "private-path" not in json.dumps(diagnostic)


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
    roots = WorkbenchRoots(tmp_path / "data", tmp_path / "resources",
                           channel_config_root=tmp_path / "beichen" / "config",
                           search_channel_config=tmp_path / "beichen" / "search.json",
                           channel_permit_root=tmp_path / "permits")
    monkeypatch.setattr(WorkbenchRoots, "resolve", lambda *args, **kwargs: roots)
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
    roots = WorkbenchRoots(tmp_path / "data", tmp_path / "resources",
                           channel_config_root=tmp_path / "beichen" / "config",
                           search_channel_config=tmp_path / "beichen" / "search.json",
                           channel_permit_root=tmp_path / "permits")
    monkeypatch.setattr(WorkbenchRoots, "resolve", lambda *args, **kwargs: roots)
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

        def publish_host_channel_state(self, _payload):
            raise AssertionError("must not serve")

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


@pytest.mark.parametrize("mode", ["--stdio", "--staged-stdio", "--health-check"])
def test_standalone_mode_cannot_initialize_retired_channel_state(tmp_path, monkeypatch, mode):
    resources = Path(__file__).resolve().parents[2]
    data = tmp_path / "data"
    output = io.StringIO()
    monkeypatch.setattr(sidecar.sys, "stderr" if mode != "--health-check" else "stdout", output)
    exit_status = sidecar.main([mode, "--data-root", str(data), "--resource-root", str(resources)])
    result = json.loads(output.getvalue())
    if mode == "--health-check":
        assert exit_status == 0 and result["status"] == "ready"
    else:
        assert exit_status == 2 and result["error"] == "workbench.shared_channel_config_required"
    assert not (data / "config").exists() and not (data / "v2_control").exists()


def test_stdio_never_accepts_its_private_data_as_shared_channel_owner(tmp_path, monkeypatch):
    data = tmp_path / "workbench"
    resources = Path(__file__).resolve().parents[2]
    std_error = io.StringIO()
    monkeypatch.setattr(sidecar.sys, "stderr", std_error)
    result = sidecar.main(["--stdio", "--data-root", str(data), "--resource-root", str(resources),
        "--channel-config-root", str(data / "config"), "--search-channel-config", str(data / "v2_control" / "search.json"),
        "--channel-permit-root", str(tmp_path / "permits")])
    assert result == 2 and json.loads(std_error.getvalue())["error"] == "workbench.shared_channel_config_overlap"
    assert not data.exists()
