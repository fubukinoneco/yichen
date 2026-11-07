from __future__ import annotations

import json
import os
import subprocess
import sys
import threading
import time
from collections import Counter
from pathlib import Path
from types import SimpleNamespace

import psutil
import pytest

from tools.dev.diagnostics import windows_process_observer as observer_module

from tools.dev.diagnostics.windows_process_observer import (
    BoundedJsonl,
    MAX_OBSERVER_DURATION_SECONDS,
    ProcessIdentity,
    SafeReceiptReader,
    WaitChainCapture,
    WindowsProcessObserver,
    _diagnostics_root_from_data_root,
    _instance_nonce,
    _parser,
    _project_py_spy,
    _start_ms,
    _vendored_py_spy,
    _wct_helper,
    prune_diagnostic_receipts,
)


def _events(path: Path) -> list[dict[str, object]]:
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines()]


def _discovery_fixture(monkeypatch: pytest.MonkeyPatch, *, capacity: int):
    observer = object.__new__(WindowsProcessObserver)
    executable = Path(sys.executable).resolve()
    root = ProcessIdentity(100, None, 1000, "image", executable, "root", 0.0, 0.0)
    observer.tracked = {(100, 1000): root}
    observer.active_by_pid = {100: (100, 1000)}
    observer.max_processes = capacity
    observer.exited_image_hashes = Counter()
    events = []
    observer.writer = SimpleNamespace(dropped=Counter(), write=events.append)
    monkeypatch.setattr(psutil, "Process", lambda pid: SimpleNamespace(pid=pid, exe=lambda: str(executable)))
    monkeypatch.setattr(observer_module, "_start_ms", lambda process: 1000 + process.pid)
    monkeypatch.setattr(observer_module, "_instance_nonce", lambda *_args: "test-nonce")
    return observer, events


@pytest.mark.parametrize("capacity", [2, 16])
def test_discovery_does_not_count_tracked_children_as_capacity_losses(monkeypatch, capacity):
    observer, events = _discovery_fixture(monkeypatch, capacity=capacity)
    monkeypatch.setattr(observer_module, "_pid_parent_snapshot", lambda: {100: 0, 101: 100})
    for tick in range(3):
        observer._discover(float(tick))
    assert len(observer.active_by_pid) == 2
    assert len(events) == 1
    assert observer.writer.dropped["process_tracking_cap"] == 0


def test_discovery_enforces_capacity_inside_one_snapshot(monkeypatch):
    observer, events = _discovery_fixture(monkeypatch, capacity=2)
    monkeypatch.setattr(observer_module, "_pid_parent_snapshot", lambda: {
        100: 0, 101: 100, 102: 100, 103: 100, 999: 777,
    })
    observer._discover(0.0)
    assert len(observer.active_by_pid) == 2
    assert len(events) == 1
    assert observer.writer.dropped["process_tracking_cap"] == 2
    observer._discover(1.0)
    assert len(observer.active_by_pid) == 2
    assert len(events) == 1
    # This is a cumulative candidate-observation count, not unique process loss.
    assert observer.writer.dropped["process_tracking_cap"] == 4


def _observer(
    process: subprocess.Popen[str],
    tmp_path: Path,
    *,
    name: str,
    duration: float = 3,
    interval: float = 0.05,
    safe_receipt_root: Path | None = None,
    capture_session: str | None = None,
) -> WindowsProcessObserver:
    target = psutil.Process(process.pid)
    executable = Path(target.exe())
    return WindowsProcessObserver(
        pid=process.pid,
        executable=executable,
        root=executable.parent,
        started_at_ms=_start_ms(target),
        duration=duration,
        interval=interval,
        output=tmp_path / f"{name}.jsonl",
        stop_file=tmp_path / f"{name}.stop",
        max_bytes=2 * 1024 * 1024,
        max_events=10_000,
        max_event_bytes=64 * 1024,
        max_processes=16,
        max_threads=128,
        exit_grace=0.2,
        wait_chain_interval=None,
        wait_chain_timeout=1,
        safe_receipt_root=safe_receipt_root,
        capture_session=capture_session,
        deadline_unix_ms=(
            int((time.time() + duration) * 1000)
            if safe_receipt_root is not None
            else None
        ),
    )


@pytest.mark.parametrize("duration", [3_600, 5_400, MAX_OBSERVER_DURATION_SECONDS])
def test_external_observer_duration_boundaries_construct_without_binding(
    tmp_path: Path, duration: float
) -> None:
    executable = Path(sys.executable).resolve()
    output = tmp_path / f"duration-{int(duration)}.jsonl"
    observer = WindowsProcessObserver(
        pid=os.getpid(),
        executable=executable,
        root=executable.parent,
        started_at_ms=0,
        duration=duration,
        interval=0.5,
        output=output,
        stop_file=tmp_path / f"duration-{int(duration)}.stop",
        max_bytes=2 * 1024 * 1024,
        max_events=10_000,
        max_event_bytes=64 * 1024,
        max_processes=16,
        max_threads=128,
        exit_grace=0.2,
        wait_chain_interval=None,
        wait_chain_timeout=1,
        safe_receipt_root=None,
        capture_session=None,
        deadline_unix_ms=int((time.time() + duration) * 1000),
    )
    try:
        assert observer.duration == duration
    finally:
        observer.writer.close({"event": "observer_stopped", "reason": "test"})


def test_external_observer_duration_above_limit_rejected_before_binding(
    tmp_path: Path,
) -> None:
    executable = Path(sys.executable).resolve()
    output = tmp_path / "duration-too-long.jsonl"
    with pytest.raises(
        ValueError,
        match=rf"duration must be within \(0, {MAX_OBSERVER_DURATION_SECONDS}\]",
    ):
        WindowsProcessObserver(
            pid=os.getpid(),
            executable=executable,
            root=executable.parent,
            started_at_ms=0,
            duration=MAX_OBSERVER_DURATION_SECONDS + 0.1,
            interval=0.5,
            output=output,
            stop_file=tmp_path / "duration-too-long.stop",
            max_bytes=2 * 1024 * 1024,
            max_events=10_000,
            max_event_bytes=64 * 1024,
            max_processes=16,
            max_threads=128,
            exit_grace=0.2,
            wait_chain_interval=None,
            wait_chain_timeout=1,
            safe_receipt_root=None,
            capture_session=None,
        )
    assert not output.exists()


def test_observer_tracks_hanging_tree_and_excludes_unrelated_pid(tmp_path: Path) -> None:
    child_pid_file = tmp_path / "child.pid"
    script = tmp_path / "tree.py"
    script.write_text(
        "import subprocess,sys,time\n"
        "from pathlib import Path\n"
        "p=subprocess.Popen([sys.executable,'-c','import time; time.sleep(10)'])\n"
        "path=Path(sys.argv[1])\n"
        "staging=path.with_suffix('.tmp')\n"
        "staging.write_text(str(p.pid),encoding='ascii')\n"
        "staging.replace(path)\n"
        "while True: time.sleep(1)\n",
        encoding="ascii",
    )
    root = subprocess.Popen([sys.executable, str(script), str(child_pid_file)], text=True)
    unrelated = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(10)"], text=True
    )
    try:
        deadline = time.monotonic() + 3
        while not child_pid_file.exists() and time.monotonic() < deadline:
            time.sleep(0.02)
        child_pid = int(child_pid_file.read_text(encoding="ascii"))
        observer = _observer(root, tmp_path, name="hang")
        thread = threading.Thread(target=observer.run)
        thread.start()
        time.sleep(0.35)
        observer.stop_file.touch()
        thread.join(timeout=5)
        assert not thread.is_alive()
        events = _events(tmp_path / "hang.jsonl")
        observed_pids = {event.get("pid") for event in events if "pid" in event}
        assert root.pid in observed_pids
        assert child_pid in observed_pids
        assert unrelated.pid not in observed_pids
        assert events[-1]["event"] == "observer_stopped"
        assert events[-1]["reason"] == "stop_file"
        assert any(event["event"] == "process_sample" for event in events)
        serialized = (tmp_path / "hang.jsonl").read_text(encoding="utf-8")
        assert "cmdline" not in serialized
        assert "environ" not in serialized
    finally:
        for pid in [root.pid, unrelated.pid]:
            try:
                psutil.Process(pid).kill()
            except psutil.Error:
                pass
        if child_pid_file.exists():
            try:
                psutil.Process(int(child_pid_file.read_text(encoding="ascii"))).kill()
            except psutil.Error:
                pass


def test_observer_survives_bound_process_exit(tmp_path: Path) -> None:
    process = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(.2)"], text=True
    )
    observer = _observer(process, tmp_path, name="exit")
    reason = observer.run()
    process.wait(timeout=3)
    events = _events(tmp_path / "exit.jsonl")
    assert reason == "root_exit"
    assert any(
        event["event"] == "process_exit" and event["pid"] == process.pid
        for event in events
    )
    assert events[-1]["event"] == "observer_stopped"


def test_observer_rejects_wrong_start_time_without_sampling(tmp_path: Path) -> None:
    process = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(5)"], text=True
    )
    try:
        observer = _observer(process, tmp_path, name="mismatch")
        observer.started_at_ms += 1
        with pytest.raises(ValueError, match="start time mismatch"):
            observer.run()
        events = _events(tmp_path / "mismatch.jsonl")
        assert not any(event["event"] == "process_sample" for event in events)
        assert events[-1]["reason"] == "observer_error"
    finally:
        process.kill()
        process.wait(timeout=3)


def test_unified_absolute_deadline_shortens_local_duration(tmp_path: Path) -> None:
    process = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(5)"], text=True
    )
    try:
        observer = _observer(process, tmp_path, name="absolute-deadline")
        observer.deadline_unix_ms = int((time.time() + 0.25) * 1000)
        started = time.monotonic()
        assert observer.run() == "deadline"
        assert time.monotonic() - started < 1.5
        events = _events(tmp_path / "absolute-deadline.jsonl")
        assert events[-1]["event"] == "observer_stopped"
        assert events[-1]["reason"] == "deadline"
    finally:
        process.kill()
        process.wait(timeout=3)


def test_safe_receipt_requires_exact_tracked_instance_and_projects_no_alias(
    tmp_path: Path,
) -> None:
    process = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(5)"], text=True
    )
    session = "0123456789abcdef"
    receipt_root = tmp_path / "logs" / "llm-workbench-diagnostics"
    receipt_root.mkdir(parents=True)
    observer = _observer(
        process,
        tmp_path,
        name="receipt",
        safe_receipt_root=receipt_root,
        capture_session=session,
    )
    target = psutil.Process(process.pid)
    started_at_ms = _start_ms(target)
    executable = Path(target.exe())
    receipt = receipt_root / (
        f"workbench-out-of-band-progress.{process.pid}.{session}.json"
    )
    receipt.write_text(
        json.dumps(
            {
                "schema_version": "workbench.out-of-band-progress.v1",
                "writer_pid": process.pid,
                "writer_started_at_unix_ms": started_at_ms + 10,
                "process_instance_ref": _instance_nonce(
                    process.pid, started_at_ms, executable
                ),
                "capture_session": session,
                "generation": 1,
                "sequence": 2,
                "written_at_unix_ms": int(time.time() * 1000),
                "active_state_counts": {"provider_wait": 1},
                "transitions": [
                    {
                        "execution_alias": "must-not-leak",
                        "state": "provider_wait",
                        "cycle_no": 4,
                    }
                ],
            }
        ),
        encoding="utf-8",
    )
    thread = threading.Thread(target=observer.run)
    thread.start()
    time.sleep(0.25)
    observer.stop_file.touch()
    thread.join(timeout=5)
    try:
        content = (tmp_path / "receipt.jsonl").read_text(encoding="utf-8")
        events = [json.loads(line) for line in content.splitlines()]
        projected = next(event for event in events if event["event"] == "safe_receipt")
        assert projected["active_state_counts"] == {"provider_wait": 1}
        assert "must-not-leak" not in content
        assert "process_instance_ref" not in content
    finally:
        process.kill()
        process.wait(timeout=3)


def test_real_python_progress_writer_round_trips_through_safe_reader(
    tmp_path: Path,
) -> None:
    session = "1234567890abcdef"
    deadline = int((time.time() + 30) * 1000)
    data_root = tmp_path / "data"
    receipt_root = data_root / "logs" / "llm-workbench-diagnostics"
    receipt_root.mkdir(parents=True)
    script = tmp_path / "real_oob_writer.py"
    script.write_text(
        "import sys,time\n"
        "from pathlib import Path\n"
        "from core.yichen_llm_workbench.v2.out_of_band_diagnostics import "
        "OutOfBandProgressJournal\n"
        "journal=OutOfBandProgressJournal(Path(sys.argv[1]))\n"
        "journal.record('execution-must-not-leak','driver.worker-start',"
        "outcome='active',cycle_ordinal=4,controller_yield='provider_wait',"
        "progress={'cycle_phase':'provider_wait','latest_controller_yield':"
        "'provider_wait','open_prepared_step_count':1})\n"
        "time.sleep(5)\n",
        encoding="ascii",
    )
    environment = os.environ.copy()
    environment["YICHEN_TEST_CAPTURE_SESSION"] = session
    environment["YICHEN_TEST_CAPTURE_DEADLINE_UNIX_MS"] = str(deadline)
    process = subprocess.Popen(
        [sys.executable, str(script), str(data_root)],
        cwd=Path(__file__).resolve().parents[2],
        env=environment,
        text=True,
    )
    target = psutil.Process(process.pid)
    started_at_ms = _start_ms(target)
    executable = Path(target.exe()).resolve(strict=True)
    identity = ProcessIdentity(
        pid=process.pid,
        ppid=target.ppid(),
        started_at_ms=started_at_ms,
        executable_hash=None,
        executable=executable,
        nonce=None,
        first_seen_monotonic=time.monotonic(),
        last_seen_monotonic=time.monotonic(),
    )
    reader = SafeReceiptReader(receipt_root, session, deadline)
    receipt = receipt_root / (
        f"workbench-out-of-band-progress.{process.pid}.{session}.json"
    )
    try:
        wait_deadline = time.monotonic() + 3
        while time.monotonic() < wait_deadline and not receipt.is_file():
            time.sleep(0.02)
        assert receipt.is_file()
        projection, gap = reader.read_changed(receipt, identity)
        assert gap is None
        assert projection is not None
        assert projection["receipt_schema"] == "workbench.out-of-band-progress.v1"
        assert projection["active_state_counts"] == {"driver.worker-start": 1}
        assert projection["producer_dropped_event_count"] == 0
        assert projection["producer_queue_overflow_count"] is None
        assert projection["producer_write_failure_count"] == 0
        transition = projection["transition_tail"][0]
        age = transition.pop("monotonic_age_ms")
        assert isinstance(age, int) and 0 <= age <= 1_000
        assert transition == {
                "stage": "driver.worker-start",
                "outcome": "active",
                "cycle_ordinal": 4,
                "controller_yield": "provider_wait",
                "cycle_phase": "provider_wait",
                "latest_controller_yield": "provider_wait",
        }
        rendered = json.dumps(projection)
        assert "execution-must-not-leak" not in rendered
        assert "execution_alias" not in rendered
        assert "process_instance_ref" not in rendered
    finally:
        process.kill()
        process.wait(timeout=3)


def test_observer_tails_rust_capture_once_and_projects_failure_predicates(
    tmp_path: Path,
) -> None:
    process = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(5)"], text=True
    )
    session = "0123456789abcdef"
    receipt_root = tmp_path / "logs" / "llm-workbench-diagnostics"
    receipt_root.mkdir(parents=True)
    observer = _observer(
        process,
        tmp_path,
        name="rust-capture",
        safe_receipt_root=receipt_root,
        capture_session=session,
        duration=2,
    )
    started_at_ms = _start_ms(psutil.Process(process.pid))
    writer_started_at_ms = started_at_ms + 10
    capture_path = receipt_root / f"llm-workbench-{session}.jsonl"

    def record(event: dict[str, object]) -> dict[str, object]:
        return {
            "schema_version": 1,
            "capture_session": session,
            "deadline_unix_ms": observer.deadline_unix_ms,
            "writer_pid": process.pid,
            "writer_started_at_unix_ms": writer_started_at_ms,
            "instance_ref": "fedcba9876543210",
            "observed_at_unix_ms": max(writer_started_at_ms, int(time.time() * 1000)),
            "capture_elapsed_ms": 20,
            "event": event,
            "payload": "must-not-leak",
        }

    capture_path.write_text(
        json.dumps(
            record(
                {
                    "source": "desktop",
                    "request_sequence": 7,
                    "operation_class": "beichen_task",
                    "phase": "inner_lock_wait_started",
                    "elapsed_ms": 12,
                    "raw_path": "C:/must-not-leak",
                }
            )
        )
        + "\n",
        encoding="utf-8",
    )
    thread = threading.Thread(target=observer.run)
    thread.start()
    time.sleep(0.2)
    with capture_path.open("a", encoding="utf-8") as stream:
        stream.write(
            json.dumps(
                record(
                    {
                        "source": "managed_sidecar",
                        "worker_generation": 3,
                        "phase": "process_failure",
                        "cause": "ExitCode",
                        "exit_code": 1,
                        "diagnostic_code": "protocol_disconnect",
                        "observed_at_unix_ms": int(time.time() * 1000),
                        "process_diagnostic": {
                            "exit_code": 1,
                            "stderr_kind": "structured",
                            "error_code": "bootstrap_failed",
                            "stderr_tail": "must-not-leak",
                        },
                        "recovery_envelope": {
                            "schema": "workbench.recovery-envelope-check.v1",
                            "stage": "catalog-compare",
                            "reason": "registry-digest-mismatch",
                            "management_registry_sha256_matches": False,
                            "descriptor_mismatch_count": 1,
                            "current_catalog_descriptor_count": 9,
                            "health_only_mismatch_count": 1,
                            "health_checked_at_only_mismatch_count": 1,
                            "descriptor_non_health_mismatch_count": 0,
                            "registry_hash_only_unattributed": False,
                            "current_registry_sha256_prefix": "0123456789abcdef",
                            "raw_registry": "must-not-leak",
                        },
                    }
                )
            )
            + "\n"
        )
        stream.write(
            json.dumps(
                record(
                    {
                        "source": "desktop",
                        "phase": "capture_finished",
                        "outcome": "failed",
                        "error_code": "file_limit_reached",
                        "writer_dropped_events": 4,
                        "written_events": 12,
                    }
                )
            )
            + "\n"
        )
    time.sleep(0.25)
    observer.stop_file.touch()
    thread.join(timeout=5)
    try:
        content = (tmp_path / "rust-capture.jsonl").read_text(encoding="utf-8")
        events = [
            event
            for event in _events(tmp_path / "rust-capture.jsonl")
            if event.get("receipt_schema") == "workbench.desktop-process-capture.v1"
            and event.get("event") == "safe_receipt"
        ]
        assert [event["capture_phase"] for event in events] == [
            "inner_lock_wait_started",
            "process_failure",
            "capture_finished",
        ]
        assert events[1]["recovery_envelope"] == {
            "schema": "workbench.recovery-envelope-check.v1",
            "stage": "catalog-compare",
            "reason": "registry-digest-mismatch",
            "descriptor_mismatch_count": 1,
            "current_catalog_descriptor_count": 9,
            "health_only_mismatch_count": 1,
            "health_checked_at_only_mismatch_count": 1,
            "descriptor_non_health_mismatch_count": 0,
            "management_registry_sha256_matches": False,
            "registry_hash_only_unattributed": False,
            "current_registry_sha256_prefix": "0123456789abcdef",
        }
        assert events[1]["process_diagnostic"] == {
            "exit_code": 1,
            "stderr_kind": "structured",
            "error_code": "bootstrap_failed",
        }
        assert events[2]["writer_dropped_events"] == 4
        assert events[2]["written_events"] == 12
        assert "must-not-leak" not in content
        assert "stderr_tail" not in content
    finally:
        process.kill()
        process.wait(timeout=3)


def test_rust_capture_tail_preserves_partial_line_and_reports_truncation(
    tmp_path: Path,
) -> None:
    process = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(5)"], text=True
    )
    session = "fedcba9876543210"
    receipt_root = tmp_path / "logs" / "llm-workbench-diagnostics"
    receipt_root.mkdir(parents=True)
    deadline = int((time.time() + 10) * 1000)
    reader = SafeReceiptReader(receipt_root, session, deadline)
    observer = _observer(process, tmp_path, name="identity")
    identity = observer._bind_root()
    writer_started_at_ms = identity.started_at_ms + 10
    path = receipt_root / f"llm-workbench-{session}.jsonl"

    def encoded(sequence: int) -> str:
        return json.dumps(
            {
                "schema_version": 1,
                "capture_session": session,
                "deadline_unix_ms": deadline,
                "writer_pid": process.pid,
                "writer_started_at_unix_ms": writer_started_at_ms,
                "instance_ref": "0123456789abcdef",
                "observed_at_unix_ms": max(
                    writer_started_at_ms, int(time.time() * 1000)
                ),
                "capture_elapsed_ms": 1,
                "event": {
                    "source": "desktop",
                    "request_sequence": sequence,
                    "operation_class": "other",
                    "phase": "request_started",
                    "elapsed_ms": 0,
                },
            }
        )

    first = encoded(1)
    second = encoded(2)
    path.write_text(first + "\n" + second, encoding="utf-8")
    projections, gaps = reader.read_rust_jsonl([identity])
    assert [item["request_sequence"] for item in projections] == [1]
    assert gaps == []
    with path.open("a", encoding="utf-8") as stream:
        stream.write("\n")
    projections, gaps = reader.read_rust_jsonl([identity])
    assert [item["request_sequence"] for item in projections] == [2]
    assert gaps == []
    assert reader.read_rust_jsonl([identity]) == ([], [])
    path.write_text("", encoding="utf-8")
    assert reader.read_rust_jsonl([identity]) == ([], ["rust_jsonl_truncated"])
    try:
        process.kill()
        process.wait(timeout=3)
    finally:
        observer.writer.close({"event": "observer_stopped", "reason": "test"})


def test_bounded_writer_reserves_terminal_receipt(tmp_path: Path) -> None:
    path = tmp_path / "bounded.jsonl"
    writer = BoundedJsonl(path, max_bytes=8192, max_events=4, max_event_bytes=2048)
    for index in range(20):
        writer.write({"event": "sample", "index": index, "payload": "x" * 1000})
    writer.close({"event": "observer_stopped", "reason": "test"})
    events = _events(path)
    assert path.stat().st_size <= 8192
    assert len(events) <= 4
    assert events[-1]["event"] == "observer_stopped"
    assert events[-1]["output"]["dropped"]


@pytest.mark.skipif(os.name != "nt", reason="Windows Wait Chain Traversal only")
def test_windows_wait_chain_helper_returns_current_thread_without_names(
    capsys: pytest.CaptureFixture[str],
) -> None:
    native_id = threading.get_native_id()
    assert _wct_helper([native_id]) == 0
    document = json.loads(capsys.readouterr().out)
    chain = next(item for item in document["chains"] if item["thread_id"] == native_id)
    assert chain["nodes"]
    assert all("ObjectName" not in node and "object_name" not in node for node in chain["nodes"])


def test_py_spy_projection_discards_full_paths_locals_and_excess_frames() -> None:
    projection = _project_py_spy(
        [
            {
                "os_thread_id": 123,
                "active": True,
                "locals": {"secret": "must-not-leak"},
                "frames": [
                    {
                        "name": "blocked_worker",
                        "filename": "C:/private/user/project/worker.py",
                        "line": 42,
                        "locals": {"token": "must-not-leak"},
                    }
                ],
            }
        ]
    )
    serialized = json.dumps(projection)
    assert projection["threads"][0]["frames"] == [
        {"function": "blocked_worker", "file": "worker.py", "line": 42}
    ]
    assert "C:/private" not in serialized
    assert "secret" not in serialized
    assert "token" not in serialized
    assert _vendored_py_spy().name == "py-spy.exe"


def test_metric_sampling_rotates_children_under_count_budget(tmp_path: Path) -> None:
    process = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(5)"], text=True
    )
    observer = _observer(process, tmp_path, name="metric-rotation")
    observer.max_process_samples_per_tick = 2
    observer.process_sample_budget = 5
    root = observer._bind_root()
    children = [
        ProcessIdentity(
            pid=10_000 + index,
            ppid=root.pid,
            started_at_ms=root.started_at_ms + index + 1,
            executable_hash=None,
            executable=None,
            nonce=None,
            first_seen_monotonic=float(index),
            last_seen_monotonic=float(index),
        )
        for index in range(4)
    ]
    calls: list[int] = []

    def sample(identity: ProcessIdentity, _process: object, _now: float) -> None:
        calls.append(identity.pid)

    observer._sample_process = sample  # type: ignore[method-assign]
    live = [(root, object()), *((child, object()) for child in children)]
    try:
        for tick in range(4):
            observer._sample_metric_batch(float(tick), live)
        assert calls[::2] == [root.pid] * 4
        assert calls[1::2] == [child.pid for child in children]
    finally:
        observer.writer.close({"event": "observer_stopped", "reason": "test"})
        process.kill()
        process.wait(timeout=3)
    events = _events(tmp_path / "metric-rotation.jsonl")
    deferred = [event for event in events if event["event"] == "sampling_deferred"]
    assert len(deferred) == 4
    assert all(event["deferred_processes"] == 3 for event in deferred)
    assert all(event["reasons"] == ["tick_count_budget"] for event in deferred)


def test_wct_timeout_preserves_completed_batch_and_foreign_identity_is_redacted(
    tmp_path: Path,
) -> None:
    process = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(5)"], text=True
    )
    observer = _observer(process, tmp_path, name="wct-partial")
    identity = observer._bind_root()
    stdout = (
        json.dumps(
            {
                "kind": "chain",
                "thread_id": 101,
                "chain": {
                    "thread_id": 101,
                    "cycle": True,
                    "nodes": [
                        {
                            "object_type": 3,
                            "object_status": 3,
                            "process_id": 987_654_321,
                            "thread_id": 123_456_789,
                            "wait_time_ms": 9,
                        }
                    ],
                },
            }
        )
        + "\n"
        + json.dumps(
            {"kind": "gap", "thread_id": 102, "code": "thread_query_error_1168"}
        )
        + "\n"
        + '{"kind":"chain"'
    )

    class TimedOutHelper:
        returncode: int | None = None

        def kill(self) -> None:
            self.returncode = -9

        def communicate(self, timeout: float) -> tuple[str, str]:
            assert timeout == 1
            return stdout, ""

    helper = TimedOutHelper()
    capture = WaitChainCapture(
        process=helper,  # type: ignore[arg-type]
        targets={101: identity, 102: identity, 103: identity},
        tracked_pids={identity.pid},
        started_monotonic=time.monotonic() - 10,
    )
    observer.wait_chain_capture = capture
    try:
        observer._stop_wait_chain_capture("helper_timeout")
    finally:
        observer.writer.close({"event": "observer_stopped", "reason": "test"})
        process.kill()
        process.wait(timeout=3)
    events = _events(tmp_path / "wct-partial.jsonl")
    sample = next(event for event in events if event["event"] == "wait_chain_sample")
    assert sample["requested_threads"] == 3
    assert sample["completed_threads"] == 2
    assert sample["partial"] is True
    assert sample["gaps"] == ["helper_partial_line"]
    assert sample["chains"][0]["owner_pid"] == identity.pid
    assert sample["chains"][0]["owner_started_at_unix_ms"] == identity.started_at_ms
    node = sample["chains"][0]["nodes"][0]
    assert node["external_blocker"] is True
    assert node["process_id"] is None
    assert node["thread_id"] is None
    gap_codes = [
        event["code"] for event in events if event["event"] == "wait_chain_gap"
    ]
    assert gap_codes == ["thread_query_error_1168", "helper_timeout"]


def test_pending_wct_helper_does_not_block_metric_tick(tmp_path: Path) -> None:
    process = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(5)"], text=True
    )
    observer = _observer(process, tmp_path, name="wct-nonblocking")
    identity = observer._bind_root()

    class PendingHelper:
        returncode: int | None = None

        def poll(self) -> None:
            return None

        def kill(self) -> None:
            self.returncode = -9

        def communicate(self, timeout: float) -> tuple[str, str]:
            return "", ""

    observer.wait_chain_timeout = 60
    observer.wait_chain_capture = WaitChainCapture(
        process=PendingHelper(),  # type: ignore[arg-type]
        targets={threading.get_native_id(): identity},
        tracked_pids={identity.pid},
        started_monotonic=time.monotonic(),
    )
    try:
        started = time.monotonic()
        observer._sample(time.monotonic())
        elapsed = time.monotonic() - started
        assert elapsed < 1
    finally:
        observer._stop_wait_chain_capture("test_stop")
        observer.writer.close({"event": "observer_stopped", "reason": "test"})
        process.kill()
        process.wait(timeout=3)
    assert any(
        event["event"] == "process_sample"
        for event in _events(tmp_path / "wct-nonblocking.jsonl")
    )


def test_stack_target_prefers_new_llm_and_cooldown_advances_to_other_target(
    tmp_path: Path,
) -> None:
    process = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(5)"], text=True
    )
    observer = _observer(process, tmp_path, name="stack-priority")
    observer.python_stack_targets = {
        "llm-workbench-sidecar.exe",
        "beichen-sidecar.exe",
    }
    base = ProcessIdentity(
        pid=30_001,
        ppid=process.pid,
        started_at_ms=1,
        executable_hash=None,
        executable=Path("beichen-sidecar.exe"),
        nonce=None,
        first_seen_monotonic=1,
        last_seen_monotonic=1,
    )
    older_llm = ProcessIdentity(
        pid=30_002,
        ppid=process.pid,
        started_at_ms=2,
        executable_hash=None,
        executable=Path("llm-workbench-sidecar.exe"),
        nonce=None,
        first_seen_monotonic=2,
        last_seen_monotonic=2,
    )
    newer_llm = ProcessIdentity(
        pid=30_003,
        ppid=process.pid,
        started_at_ms=3,
        executable_hash=None,
        executable=Path("llm-workbench-sidecar.exe"),
        nonce=None,
        first_seen_monotonic=3,
        last_seen_monotonic=3,
    )
    live = [(base, object()), (older_llm, object()), (newer_llm, object())]
    try:
        assert observer._select_stack_target(10, live) is newer_llm
        observer.stack_next_allowed[(newer_llm.pid, newer_llm.started_at_ms)] = 100
        assert observer._select_stack_target(10, live) is older_llm
        observer.stack_next_allowed[(older_llm.pid, older_llm.started_at_ms)] = 100
        assert observer._select_stack_target(10, live) is base
        observer._write_stack_gap(newer_llm, "profiler_timeout")
    finally:
        observer.writer.close({"event": "observer_stopped", "reason": "test"})
        process.kill()
        process.wait(timeout=3)
    gap = next(
        event
        for event in _events(tmp_path / "stack-priority.jsonl")
        if event["event"] == "python_stack_gap"
    )
    assert (gap["pid"], gap["started_at_unix_ms"]) == (
        newer_llm.pid,
        newer_llm.started_at_ms,
    )


def test_retention_is_direct_allowlist_only_and_protects_current_session(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(psutil, "pid_exists", lambda _pid: False)
    root = tmp_path / "data" / "logs" / "llm-workbench-diagnostics"
    root.mkdir(parents=True)
    current = "0123456789abcdef"
    old_session = "1111111111111111"
    new_session = "2222222222222222"
    current_file = root / f"llm-workbench-{current}.jsonl"
    old_file = root / f"workbench-out-of-band-progress.4000000000.{old_session}.json"
    new_file = root / f"workbench-recovery-envelope-check.4000000001.{new_session}.json"
    unrelated = root / "business.sqlite"
    nested = root / "nested"
    nested.mkdir()
    nested_receipt = nested / f"llm-workbench-{old_session}.jsonl"
    for path in (current_file, old_file, new_file):
        path.write_bytes(b"x" * 40_000)
    unrelated.write_bytes(b"private" * 20_000)
    nested_receipt.write_bytes(b"x" * 40_000)
    now = time.time()
    os.utime(old_file, (now - 7_200, now - 7_200))
    os.utime(new_file, (now - 10, now - 10))
    os.utime(current_file, (now - 20_000, now - 20_000))

    dry_run = prune_diagnostic_receipts(
        root,
        current_session=current,
        max_age_seconds=3_600,
        max_total_bytes=64 * 1024,
        delete=False,
        now_unix=now,
    )
    assert dry_run == {
        "dry_run": True,
        "scanned_files": 3,
        "eligible_files": 2,
        "protected_files": 1,
        "protected_session_count": 1,
        "unknown_aggregate_session_count": 0,
        "live_pid_session_count": 0,
        "total_bytes_before": 120_000,
        "planned_files": 2,
        "removed_files": 0,
        "removed_bytes": 0,
        "remaining_bytes": 40_000,
        "capacity_unmet_bytes": 0,
        "failure_counts": {},
    }
    assert all(path.exists() for path in (current_file, old_file, new_file))

    applied = prune_diagnostic_receipts(
        root,
        current_session=current,
        max_age_seconds=3_600,
        max_total_bytes=64 * 1024,
        delete=True,
        now_unix=now,
    )
    assert applied["removed_files"] == 2
    assert applied["removed_bytes"] == 80_000
    assert current_file.exists()
    assert not old_file.exists()
    assert not new_file.exists()
    assert unrelated.exists()
    assert nested_receipt.exists()


def test_retention_protects_live_and_unconfirmed_other_sessions(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(psutil, "pid_exists", lambda pid: pid == os.getpid())
    root = tmp_path / "data" / "logs" / "llm-workbench-diagnostics"
    root.mkdir(parents=True)
    current = "0123456789abcdef"
    unknown = "1111111111111111"
    live = "2222222222222222"
    ended = "3333333333333333"
    current_file = root / f"llm-workbench-{current}.jsonl"
    unknown_aggregate = root / f"llm-workbench-{unknown}.jsonl"
    unknown_progress = (
        root / f"workbench-out-of-band-progress.4000000000.{unknown}.json"
    )
    live_progress = root / f"workbench-out-of-band-progress.{os.getpid()}.{live}.json"
    live_sibling = (
        root / f"workbench-recovery-envelope-check.4000000001.{live}.json"
    )
    ended_aggregate = root / f"llm-workbench-{ended}.jsonl"
    ended_progress = (
        root / f"workbench-out-of-band-progress.4000000002.{ended}.json"
    )
    current_file.write_bytes(b"current" * 10_000)
    unknown_aggregate.write_text(
        json.dumps(
            {
                "schema_version": 1,
                "capture_session": unknown,
                "event": {"source": "desktop", "phase": "capture_finished"},
            },
            separators=(",", ":"),
        )
        + "\nnot-json\n",
        encoding="ascii",
    )
    unknown_progress.write_bytes(b"unknown" * 10_000)
    live_progress.write_bytes(b"live" * 20_000)
    live_sibling.write_bytes(b"sibling" * 10_000)
    ended_aggregate.write_text(
        json.dumps(
            {
                "schema_version": 1,
                "capture_session": ended,
                "event": {"source": "desktop", "phase": "capture_finished"},
            },
            separators=(",", ":"),
        )
        + "\n",
        encoding="ascii",
    )
    ended_progress.write_bytes(b"ended" * 10_000)
    old = time.time() - 7_200
    for path in root.iterdir():
        os.utime(path, (old, old))

    receipt = prune_diagnostic_receipts(
        root,
        current_session=current,
        max_age_seconds=3_600,
        max_total_bytes=64 * 1024,
        delete=True,
    )

    assert receipt["unknown_aggregate_session_count"] == 1
    assert receipt["live_pid_session_count"] == 1
    assert receipt["capacity_unmet_bytes"] > 0
    for protected in (
        current_file,
        unknown_aggregate,
        unknown_progress,
        live_progress,
        live_sibling,
    ):
        assert protected.exists()
    assert not ended_aggregate.exists()
    assert not ended_progress.exists()


def test_retention_rechecks_session_activity_before_delete(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    root = tmp_path / "data" / "logs" / "llm-workbench-diagnostics"
    root.mkdir(parents=True)
    current = "0123456789abcdef"
    became_active = "1111111111111111"
    receipt_file = (
        root
        / f"workbench-out-of-band-progress.4000000000.{became_active}.json"
    )
    receipt_file.write_bytes(b"old" * 30_000)
    old = time.time() - 7_200
    os.utime(receipt_file, (old, old))
    monkeypatch.setattr(psutil, "pid_exists", lambda _pid: False)
    monkeypatch.setattr(
        "tools.dev.diagnostics.windows_process_observer."
        "_active_or_unknown_diagnostic_sessions",
        lambda _root: ({became_active}, {}),
    )

    receipt = prune_diagnostic_receipts(
        root,
        current_session=current,
        max_age_seconds=3_600,
        max_total_bytes=None,
        delete=True,
    )

    assert receipt_file.exists()
    assert receipt["removed_files"] == 0
    assert receipt["failure_counts"] == {
        "retention_session_active_before_delete": 1
    }


def test_diagnostics_root_is_fixed_below_resolved_data_root(tmp_path: Path) -> None:
    data_root = tmp_path / "data"
    diagnostics = data_root / "logs" / "llm-workbench-diagnostics"
    diagnostics.mkdir(parents=True)
    assert _diagnostics_root_from_data_root(data_root) == diagnostics.resolve()

    linked_data_root = tmp_path / "linked-data"
    linked_data_root.mkdir()
    external_logs = tmp_path / "external" / "logs"
    (external_logs / "llm-workbench-diagnostics").mkdir(parents=True)
    try:
        (linked_data_root / "logs").symlink_to(external_logs, target_is_directory=True)
    except OSError:
        pytest.skip("directory symlinks are unavailable on this host")
    with pytest.raises(ValueError, match="escapes runtime root"):
        _diagnostics_root_from_data_root(linked_data_root)


def test_cli_has_no_business_payload_or_identity_selectors() -> None:
    help_text = _parser().format_help()
    for forbidden in (
        "--prompt",
        "--request-id",
        "--execution-ref",
        "--person",
        "--workspace",
        "--token",
        "--command-line",
        "--environment",
    ):
        assert forbidden not in help_text
