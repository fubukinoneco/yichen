from __future__ import annotations

import importlib.util
import json
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest


ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location(
    "data_chart_lifecycle_verifier", ROOT / "tools/verify/verify-data-chart-lifecycle.py"
)
assert SPEC is not None and SPEC.loader is not None
VERIFIER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(VERIFIER)


@pytest.fixture
def run_verifier(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    fixtures = tmp_path / "tests/beichen_hub/fixtures/data_chart"
    fixtures.mkdir(parents=True)
    for chart_type in ("pie", "class"):
        (fixtures / f"{chart_type}.json").write_text(
            json.dumps({"type": chart_type}), encoding="utf-8"
        )
    output = tmp_path / ".validation/evidence"
    monkeypatch.setattr(VERIFIER, "ROOT", tmp_path)
    monkeypatch.setattr(
        sys, "argv", ["verify-data-chart-lifecycle.py", "--program-root",
                      str(tmp_path / "installation"), "--output-root", str(output)]
    )
    monkeypatch.setattr(
        VERIFIER, "ChartRuntime", lambda *args: SimpleNamespace(require_available=lambda: None)
    )
    monkeypatch.setattr(
        VERIFIER.psutil, "Process",
        lambda: SimpleNamespace(memory_info=lambda: SimpleNamespace(rss=1024)),
    )

    def run(outcomes, *, process_overrides=None, cancel_at_start=True):
        pending = iter(outcomes)
        invocations = []
        process_report = {
            "observed_processes": 3,
            "observed_process_names": ["msedge.exe", "node.exe"],
            "peak_processes": 3,
            "peak_tree_working_set_bytes": 2048,
            "browser_seen": True,
            "remaining_owned_processes": [],
            "observation_errors": [],
            "observer_finished": True,
            **(process_overrides or {}),
        }

        class Service:
            def execute(self, operation, arguments, context):
                invocations.append(arguments["registration"]["type"])
                outcome = next(pending)
                if isinstance(outcome, Exception):
                    raise outcome
                return outcome

        class Observation:
            def __init__(self, cancel=None):
                self.thread = SimpleNamespace(
                    start=lambda: cancel.set() if cancel is not None and cancel_at_start else None
                )

            def finish(self):
                return process_report.copy()

        monkeypatch.setattr(VERIFIER, "DataChartService", lambda *args, **kwargs: Service())
        monkeypatch.setattr(VERIFIER, "OwnedObservation", Observation)
        exit_code = VERIFIER.main()
        report = json.loads((output / "report.json").read_text(encoding="utf-8"))
        return exit_code, report, invocations

    return run


def completed():
    return {"status": "completed", "images": [{"png": "outputs/fixture.png"}]}


def cancelled():
    return VERIFIER.HubRuntimeError(
        VERIFIER.HUB_ENGINEERING_PROCESS_CANCELLED,
        "The controlled chart process did not complete.",
        details={"outcome": "cancelled"},
    )


def test_normal_failure_retains_safe_diagnostics_and_stops_without_replay(run_verifier):
    details = {"renderer_code": "render/browser", "repair": "Inspect existing receipts."}
    error = VERIFIER.HubRuntimeError(
        "data_chart.execution_failed", "The fixed chart renderer failed.", details=details
    )
    exit_code, report, invocations = run_verifier([error], process_overrides={"browser_seen": False})

    assert exit_code == 1 and report["status"] == "failed"
    assert invocations == ["pie"] and len(report["calls"]) == 1
    call = report["calls"][0]
    assert call["result"] == "failed"
    assert call["error_code"] == error.code
    assert call["error_message"] == error.message
    assert call["error_details"] == details
    assert call["processes"]["observer_finished"] is True
    assert report["error"]["type"] == "AssertionError"


def test_three_completions_and_confirmed_cancellation_are_still_required(run_verifier):
    exit_code, report, invocations = run_verifier(
        [completed(), completed(), completed(), cancelled()]
    )

    assert exit_code == 0 and report["status"] == "passed"
    assert invocations == ["pie", "class", "pie", "pie"]
    assert [call["result"] for call in report["calls"]] == [
        "completed", "completed", "completed", "cancelled"
    ]
    assert report["calls"][-1]["error_details"] == {"outcome": "cancelled"}
    assert len(report["host_idle_rss_bytes"]) == 5


@pytest.mark.parametrize("failure", ["not_cancelled", "wrong_error", "returned_success"])
def test_cancel_case_cannot_pass_without_its_existing_cancellation_contract(run_verifier, failure):
    outcome = {
        "not_cancelled": cancelled(),
        "wrong_error": VERIFIER.HubRuntimeError("data_chart.execution_failed", "Failed."),
        "returned_success": completed(),
    }[failure]
    exit_code, report, _ = run_verifier(
        [completed(), completed(), completed(), outcome],
        cancel_at_start=failure != "not_cancelled",
    )

    assert exit_code == 1 and report["status"] == "failed"
    assert report["calls"][-1]["result"] == "failed"
    assert report["error"]["type"] == "AssertionError"


@pytest.mark.parametrize("process_overrides", [
    {"browser_seen": False},
    {"remaining_owned_processes": [{"pid": 42, "created": 1.0, "name": "node.exe"}]},
    {"observation_errors": ["AccessDenied"]},
    {"observer_finished": False},
])
def test_existing_process_gates_still_reject_a_completed_chart(run_verifier, process_overrides):
    exit_code, report, invocations = run_verifier([completed()], process_overrides=process_overrides)

    assert exit_code == 1 and report["status"] == "failed"
    assert invocations == ["pie"]
    assert report["calls"][0]["result"] == "completed"
    assert report["error"]["type"] == "AssertionError"


def test_observer_reports_only_names_already_observed_in_its_owned_tree(monkeypatch):
    monkeypatch.setattr(VERIFIER.psutil, "Process", lambda: SimpleNamespace())
    observation = VERIFIER.OwnedObservation()
    observation.known = {(1, 1.0): "node.exe", (2, 1.0): "helper.exe", (3, 1.0): "node.exe"}
    monkeypatch.setattr(observation, "live", lambda: [])
    monkeypatch.setattr(observation.thread, "join", lambda timeout: None)

    report = observation.finish()

    assert report["observed_processes"] == 3
    assert report["observed_process_names"] == ["helper.exe", "node.exe"]
    assert report["remaining_owned_processes"] == []
