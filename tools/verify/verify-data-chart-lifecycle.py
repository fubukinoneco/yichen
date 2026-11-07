"""Bounded isolated chart lifecycle evidence, without an App identity or model."""
from __future__ import annotations

import argparse
import gc
import json
import sys
import threading
import time
from pathlib import Path
from types import SimpleNamespace
from uuid import uuid4

import psutil

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))

from core.beichen_hub.data_chart_toolkit.service import ChartRuntime, DataChartService
from core.beichen_hub.errors import HUB_ENGINEERING_PROCESS_CANCELLED, HubRuntimeError


class OwnedObservation:
    def __init__(self, cancel: threading.Event | None = None):
        self.parent = psutil.Process()
        self.cancel = cancel
        self.stop = threading.Event()
        self.known: dict[tuple[int, float], str] = {}
        self.errors: list[str] = []
        self.peak_bytes = 0
        self.peak_processes = 0
        self.browser_seen = False
        self.thread = threading.Thread(target=self.sample, daemon=True)

    def sample(self):
        while not self.stop.is_set():
            total = 0
            count = 0
            try:
                children = self.parent.children(recursive=True)
            except psutil.Error as error:
                self.errors.append(type(error).__name__)
                return
            for child in children:
                try:
                    identity = (child.pid, child.create_time())
                    name = child.name()
                    self.known[identity] = name
                    total += child.memory_info().rss
                    count += 1
                    if name.lower() in {"msedge.exe", "msedgewebview2.exe"}:
                        self.browser_seen = True
                        if self.cancel is not None:
                            self.cancel.set()
                except psutil.NoSuchProcess:
                    pass
                except psutil.Error as error:
                    self.errors.append(type(error).__name__)
            self.peak_bytes = max(self.peak_bytes, total)
            self.peak_processes = max(self.peak_processes, count)
            self.stop.wait(0.025)

    def live(self):
        remaining = []
        for (pid, created), name in self.known.items():
            try:
                process = psutil.Process(pid)
                if process.create_time() == created and process.is_running():
                    remaining.append({"pid": pid, "created": created, "name": name})
            except psutil.NoSuchProcess:
                pass
            except psutil.Error as error:
                self.errors.append(type(error).__name__)
        return remaining

    def finish(self):
        self.stop.set()
        self.thread.join(timeout=2)
        deadline = time.monotonic() + 10
        remaining = self.live()
        while remaining and time.monotonic() < deadline:
            time.sleep(0.05)
            remaining = self.live()
        return {"observed_processes": len(self.known),
                "observed_process_names": sorted(set(self.known.values())),
                "peak_processes": self.peak_processes,
                "peak_tree_working_set_bytes": self.peak_bytes, "browser_seen": self.browser_seen,
                "remaining_owned_processes": remaining, "observation_errors": sorted(set(self.errors)),
                "observer_finished": not self.thread.is_alive()}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--program-root", type=Path, required=True)
    parser.add_argument("--output-root", type=Path, required=True)
    args = parser.parse_args()
    output = args.output_root.absolute()
    output.relative_to(ROOT / ".validation")
    if output.exists():
        parser.error("The evidence directory must be new.")
    program = args.program_root.absolute()
    runtime = ChartRuntime(program / "runtime/data-chart/node/node.exe",
                           program / "runtime/data-chart/yichen-data-chart-renderer.exe", program)
    runtime.require_available()
    output.mkdir(parents=True)
    service = DataChartService(output, runtime=runtime)
    report = {"scope": "own short-lived chart process tree; no App, identity, model or global enumeration",
              "status": "failed", "calls": [], "host_idle_rss_bytes": [],
              "limits": "Three normal samples do not prove a long-duration memory bound."}
    try:
        context = SimpleNamespace(run_id="run_" + uuid4().hex, is_cancelled=lambda: False)
        report["host_idle_rss_bytes"].append(psutil.Process().memory_info().rss)
        for chart_type in ("pie", "class", "pie", "cancel"):
            fixture = "pie" if chart_type == "cancel" else chart_type
            registration = json.loads((ROOT / f"tests/beichen_hub/fixtures/data_chart/{fixture}.json")
                                      .read_text(encoding="utf-8"))
            cancellation = threading.Event() if chart_type == "cancel" else None
            observed = OwnedObservation(cancellation)
            if cancellation is not None:
                # A separate run cannot be mistaken for recovery of an old task.
                context = SimpleNamespace(run_id="run_" + uuid4().hex, is_cancelled=cancellation.is_set)
            observed.thread.start()
            call = {"type": chart_type, "result": "failed"}
            try:
                result = service.execute("render", {"registration": registration}, context)
                assert cancellation is None, "Cancellation never reached the real browser phase."
                assert result["status"] == "completed" and len(result["images"]) == 1
                call["result"] = "completed"
                call["image"] = result["images"][0]["png"]
            except HubRuntimeError as error:
                call["error_code"] = error.code
                call["error_message"] = error.message
                # The service already sanitizes renderer details; raw streams stay private.
                call["error_details"] = error.details
                assert cancellation is not None and cancellation.is_set()
                assert error.code == HUB_ENGINEERING_PROCESS_CANCELLED
                call["result"] = "cancelled"
            finally:
                call["processes"] = observed.finish()
                report["calls"].append(call)
            assert call["processes"]["observer_finished"]
            assert call["processes"]["browser_seen"]
            assert not call["processes"]["observation_errors"]
            assert not call["processes"]["remaining_owned_processes"]
            gc.collect()
            report["host_idle_rss_bytes"].append(psutil.Process().memory_info().rss)
            print(json.dumps({"type": chart_type, "result": call["result"], "owned_remaining": 0}), flush=True)
        report["status"] = "passed"
        return 0
    except Exception as error:
        report["error"] = {"type": type(error).__name__, "message": str(error)}
        return 1
    finally:
        (output / "report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
        print(json.dumps({"status": report["status"], "report": str(output / "report.json")}))


if __name__ == "__main__":
    raise SystemExit(main())
