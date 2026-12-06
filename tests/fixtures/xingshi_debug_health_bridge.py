"""Stdio-only real health/debug/journal boundary for the Rust bridge test."""
from __future__ import annotations

import json
from pathlib import Path
import sys
import threading
from types import SimpleNamespace

from core.beichen_hub.application import BeichenApplication, RuntimeHubSettingsStore
from core.beichen_hub.runtime_evidence import RuntimeEvidenceService
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime
from core.beichen_hub.xingshi_graph.config import XingshiConfig


class Response:
    def __init__(self) -> None:
        self.result = None
        self.failure = None

    def complete(self, value) -> None:
        self.result = value

    def fail(self, code, **kwargs) -> None:
        self.failure = code


def application_for_test(directory: Path) -> BeichenApplication:
    application = object.__new__(BeichenApplication)
    application.hub_settings = RuntimeHubSettingsStore(directory / "hub_settings.json")
    settings = application.hub_settings.load_module01_runtime()
    application._module01_runtime = settings
    application._module01_agent_base = settings.agent
    application._module01_responsibility_base = settings.responsibility
    application._module01_runtime_lock = threading.RLock()
    application._xingshi_formal_health_lock = threading.RLock()
    application._xingshi_formal_health_report = None
    application._xingshi_formal_health_received_at_unix_ms = None
    application._xingshi_debug_host_seen = False
    application._xingshi_debug_host_applied_revision = None
    application._xingshi_debug_host_ack_observed_at_unix_ms = None
    application._xingshi_debug_drop_counts = {}
    application.runtime_evidence = RuntimeEvidenceService(
        config=XingshiConfig(data_directory=str(directory / "runtime_evidence"))
    )
    application.runtime_evidence.set_debug_enabled(settings.xingshi_debug.details_enabled)
    return application


def journal_snapshot(journal) -> dict:
    # Wait for the real asynchronous writer, not a substituted append method.
    journal._debug_queue.join()
    files = sorted(journal.directory.glob("system_events_*.jsonl"))
    records = []
    for path in files:
        for line in path.read_text(encoding="utf-8").splitlines():
            record = json.loads(line)
            if record.get("record_kind") == "debug":
                records.append(record)
    return {"files": [path.name for path in files], "records": records,
            "retention_days": journal.health()["retention_days"]}


def main() -> None:
    directory = Path(sys.argv[1]).resolve()
    application = application_for_test(directory)
    runtime = object.__new__(SidecarApplicationRuntime)
    runtime.application = application
    journal = application.runtime_evidence.system_event_journal
    journal.start()
    try:
        for line in sys.stdin:
            command = json.loads(line)
            action = command["action"]
            if action == "health":
                response = Response()
                runtime._handle_xingshi_formal_health_update(
                    SimpleNamespace(payload=command["request"]), response
                )
                if response.failure is not None:
                    raise RuntimeError(response.failure)
                result = {"response": response.result,
                          "sync": application.xingshi_debug_sync_state()}
            elif action == "settings":
                application.update_module01_runtime_policy(
                    expected_revision=application.module01_runtime_settings().revision,
                    agent_updates={}, responsibility_updates={},
                    xingshi_debug_updates={"details_enabled": command["enabled"]},
                )
                result = {"settings": application.xingshi_debug_channel_settings(),
                          "sync": application.xingshi_debug_sync_state()}
            elif action in {"journal", "finish"}:
                result = journal_snapshot(journal)
            else:
                raise ValueError("unsupported fixture action")
            print(json.dumps(result, ensure_ascii=True), flush=True)
            if action == "finish":
                break
    finally:
        journal.stop()


if __name__ == "__main__":
    main()
