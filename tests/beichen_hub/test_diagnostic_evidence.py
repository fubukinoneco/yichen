from __future__ import annotations

import sys
from types import ModuleType

from core.beichen_hub.bootstrap import DataRootMarkerVerifier, WorkerRuntimeController
from core.beichen_hub.diagnostic_evidence import collect_safe_exception_evidence


def test_packaged_first_party_origin_uses_loaded_module_identity_and_module_suffix() -> None:
    module_name = "core.beichen_hub.packaged_diagnostic_fixture"
    build_filename = (
        "C:\\build-agent\\checkout\\core\\beichen_hub\\"
        "packaged_diagnostic_fixture.py"
    )
    module = ModuleType(module_name)
    module.__file__ = (
        "C:\\runtime\\_internal\\core\\beichen_hub\\"
        "packaged_diagnostic_fixture.py"
    )
    exec(
        compile(
            "def raise_packaged_failure():\n    raise ValueError('private')\n",
            build_filename,
            "exec",
        ),
        module.__dict__,
    )
    sys.modules[module_name] = module
    try:
        try:
            module.raise_packaged_failure()  # type: ignore[attr-defined]
        except ValueError as exc:
            evidence = collect_safe_exception_evidence(exc)
    finally:
        sys.modules.pop(module_name, None)

    assert evidence.origin is not None
    assert evidence.origin.module_basename == "packaged_diagnostic_fixture.py"
    assert evidence.origin.function == "raise_packaged_failure"
    assert evidence.origin.line == 2
    assert evidence.diagnostic_stack_fingerprint is not None
    assert len(evidence.diagnostic_stack_fingerprint) == 64


def test_exception_attribute_failure_returns_bounded_incomplete_evidence() -> None:
    class HostileDiagnosticError(RuntimeError):
        @property
        def code(self) -> str:
            raise RuntimeError("private property failure")

    error = HostileDiagnosticError("private")
    evidence = collect_safe_exception_evidence(
        error,
        fallback_diagnostic_code="beichen.processor_failed",
    )

    assert evidence.diagnostic_code == "beichen.processor_failed"
    assert evidence.component_name is None
    assert evidence.stage_id is None
    assert evidence.origin is None
    assert evidence.incomplete is True


def test_bootstrap_failure_projection_preserves_safe_deepest_exception_evidence(
    tmp_path,
) -> None:
    verifier = DataRootMarkerVerifier(
        tmp_path,
        marker_name=".yichen-generation.v1",
        generation_field="data_generation",
    )
    controller = WorkerRuntimeController(
        worker_mode="normal",
        runtime_factory=lambda: None,  # type: ignore[arg-type,return-value]
        marker_verifier=verifier,
    )
    deepest = OSError(5, "private")
    deepest.beichen_diagnostic_code = "beichen.conversation_history_read_failed"
    deepest.beichen_start_component = "conversation_history"
    deepest.beichen_logical_path = (
        "runtime_state/beichen_hub/conversation_history.sqlite3"
    )
    outer = RuntimeError("private outer")
    outer.__cause__ = deepest

    controller.control_failed(
        "beichen.fallback_failed",
        "bootstrap.test.failed",
        outer,
    )
    snapshot = controller.health_snapshot()

    assert snapshot["diagnostic_code"] == "beichen.conversation_history_read_failed"
    assert snapshot["failure"]["stage"] == "bootstrap.test.failed"
    assert snapshot["failure"]["component_name"] == "conversation_history"
    assert snapshot["failure"]["logical_path"] == (
        "runtime_state/beichen_hub/conversation_history.sqlite3"
    )
    assert snapshot["failure"]["exception_type"] == "OSError"
    assert snapshot["failure"]["os_error"] == 5
    assert snapshot["failure"]["diagnostic_stack_fingerprint"] is None
