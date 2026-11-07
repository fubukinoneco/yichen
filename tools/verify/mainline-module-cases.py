"""Read-only native evidence for manually exercised mainline module cases.

This helper never starts the app, grants a LocalFiles view, sends a media
command, or inspects a private JS runtime. A completed coordinator receipt is
not proof of visible decoding, playback progress, or exit-time lease cleanup.
"""

from __future__ import annotations

import argparse
from collections import Counter
import importlib.util
import json
from pathlib import Path
import re
import sys
import time
from typing import Any


ROOT = Path(__file__).resolve().parents[2]
CASES = ("local-files-media", "resource-double-click")
CONTROL = "/api/agent/v1/control"
RESOURCE_USE = "/api/agent/v1/resource/use"
LOCAL_BROWSE = "/api/agent/v1/local-files/browse-diagnostics"
READ_PATHS = frozenset((CONTROL, RESOURCE_USE, LOCAL_BROWSE))
IDENTIFIER = re.compile(r"[A-Za-z0-9_.:-]{1,128}\Z")
DIGEST = re.compile(r"[0-9a-f]{64}\Z")
PHASES = frozenset(("prepared", "committing", "opening", "queued", "completed", "failed", "cancelled"))
ROUTES = frozenset(("component", "module", "browser", "unsupported"))
GAPS = (
    "resource_list_has_no_use_id_or_target_correlation",
    "module_runtime_and_media_element_state_not_exposed",
    "completed_is_not_visible_decode_or_playback_progress",
    "exit_time_source_lease_cleanup_not_observable",
    "cross_capture_owner_and_source_build_identity_not_exposed",
)


class EvidenceError(RuntimeError):
    pass


def _require(value: bool) -> None:
    if not value:
        raise EvidenceError("module_cases.projection_invalid")


def _integer(value: Any, minimum: int = 0) -> int:
    _require(type(value) is int and minimum <= value <= 2**64 - 1)
    return value


def _identifier(value: Any, *, nullable: bool = False) -> str | None:
    if nullable and value is None:
        return None
    _require(isinstance(value, str) and IDENTIFIER.fullmatch(value) is not None)
    return value


def _optional_integer(value: Any) -> int | None:
    return None if value is None else _integer(value)


def _result(response: Any) -> dict[str, Any]:
    _require(isinstance(response, dict) and response.get("ok") is True and "error" not in response)
    keys = [key for key in ("data", "result") if key in response]
    _require(len(keys) == 1 and isinstance(response[keys[0]], dict))
    return response[keys[0]]


def _resource_projection(value: dict[str, Any]) -> dict[str, Any]:
    _require(type(value.get("schema_version")) is int and value["schema_version"] == 1)
    rows = value.get("operations")
    _require(isinstance(rows, list) and len(rows) <= 50)
    projected = []
    for row in rows:
        _require(isinstance(row, dict) and row.get("contract_version") == 2)
        _require(row.get("route") in ROUTES and row.get("phase") in PHASES)
        capabilities = row.get("capabilities")
        _require(isinstance(capabilities, list) and len(capabilities) <= 64)
        projected.append({
            "contract_version": 2,
            "pipeline_id": _identifier(row.get("pipeline_id")),
            "route": row["route"], "phase": row["phase"],
            "module_id": _identifier(row.get("module_id"), nullable=True),
            "component_id": _identifier(row.get("component_id"), nullable=True),
            "instance_id": _identifier(row.get("instance_id"), nullable=True),
            "capabilities": [_identifier(item) for item in capabilities],
            "error_code": _identifier(row.get("error_code"), nullable=True),
            "created_at_unix_ms": _integer(row.get("created_at_unix_ms")),
            "updated_at_unix_ms": _integer(row.get("updated_at_unix_ms")),
        })
    return {"availability": "available", "operations": projected,
            "list_at_capacity": len(projected) == 50, "history_complete": False}


def _browse_projection(value: dict[str, Any]) -> dict[str, Any]:
    _require(value.get("capacity") == 256 and value.get("history_complete") is False)
    _require(type(value.get("domain_present")) is bool)
    rows = value.get("events")
    _require(isinstance(rows, list) and len(rows) <= 256 and value.get("retained_scope_events") == len(rows))
    events = []
    previous = 0
    for row in rows:
        _require(isinstance(row, dict))
        sequence = _integer(row.get("sequence"), 1)
        _require(sequence > previous)
        previous = sequence
        correlation = row.get("view_correlation")
        _require(correlation is None or isinstance(correlation, str) and DIGEST.fullmatch(correlation) is not None)
        _require(type(row.get("continuation")) is bool)
        _require(row.get("list_present") is None or type(row.get("list_present")) is bool)
        events.append({
            "sequence": sequence, "request": _integer(row.get("request"), 1),
            "stage": _identifier(row.get("stage")), "phase": _identifier(row.get("phase")),
            "checkpoint": _identifier(row.get("checkpoint")),
            "error_class": _identifier(row.get("error_class")),
            "monotonic_ms": _integer(row.get("monotonic_ms")),
            "unix_time_ms": _optional_integer(row.get("unix_time_ms")),
            "request_elapsed_ms": _integer(row.get("request_elapsed_ms")),
            "view_correlation": correlation,
            "page_generation": _optional_integer(row.get("page_generation")),
            "worker_generation": _identifier(row.get("worker_generation"), nullable=True),
            "requested_rows": _optional_integer(row.get("requested_rows")),
            "continuation": row["continuation"], "slot": _optional_integer(row.get("slot")),
            "row_count": _optional_integer(row.get("row_count")),
            "denied_count": _optional_integer(row.get("denied_count")), "list_present": row.get("list_present"),
        })
    oldest = events[0]["sequence"] if events else None
    newest = events[-1]["sequence"] if events else None
    _require(value.get("oldest_sequence") == oldest and value.get("newest_sequence") == newest)
    return {"availability": "available", "domain_present": value["domain_present"],
            "history_complete": False, "oldest_sequence": oldest, "newest_sequence": newest, "events": events}


def _bridge_client() -> Any:
    path = ROOT / "core/beichen_hub/tools/agent_control/bridge_client.py"
    spec = importlib.util.spec_from_file_location("mainline_module_case_bridge_client", path)
    if spec is None or spec.loader is None:
        raise EvidenceError("module_cases.bridge_client_unavailable")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _safe_error(error: Exception) -> str:
    code = str(error)
    return code if IDENTIFIER.fullmatch(code) and code.startswith(("agent.", "local_files.", "module_cases.")) else "module_cases.observation_unavailable"


def capture(case_id: str, endpoint_file: Path, *, bridge: Any = None) -> dict[str, Any]:
    _require(case_id in CASES)
    bridge = bridge if bridge is not None else _bridge_client()
    endpoint = bridge._read_endpoint(endpoint_file)
    pid = _integer(endpoint.get("pid"), 1)
    started = time.time_ns() // 1_000_000

    def read(path: str, project: Any) -> dict[str, Any]:
        _require(path in READ_PATHS)
        try:
            return project(_result(bridge._request(endpoint, "GET", path)))
        except Exception as error:
            return {"availability": "unavailable", "error_code": _safe_error(error)}

    def control(value: dict[str, Any]) -> dict[str, Any]:
        rows = value.get("endpoints")
        _require(isinstance(rows, list) and len(rows) <= 512)
        advertised = [path for path in sorted(READ_PATHS) if any(
            isinstance(row, dict) and row.get("method") == "GET" and row.get("path") == path for row in rows)]
        return {"availability": "available", "advertised_read_paths": advertised}

    observations = {"control": read(CONTROL, control), "resource_use": read(RESOURCE_USE, _resource_projection)}
    if case_id == "local-files-media":
        observations["local_files_browse"] = read(LOCAL_BROWSE, _browse_projection)
    # Never publish a mixed-process capture or persist the endpoint/token.
    current = bridge._read_endpoint(endpoint_file)
    if any(current.get(key) != endpoint.get(key) for key in ("port", "token", "pid")):
        raise EvidenceError("module_cases.endpoint_changed")
    return {"schema_version": 1, "case_id": case_id, "source": "existing_authenticated_native_get_only",
            "endpoint_pid": pid, "capture_started_at_unix_ms": started,
            "capture_finished_at_unix_ms": time.time_ns() // 1_000_000,
            "observations": observations, "gaps": list(GAPS), "end_to_end_verdict": "not_proven"}


def _validate_capture(value: Any) -> dict[str, Any]:
    _require(isinstance(value, dict) and type(value.get("schema_version")) is int and value["schema_version"] == 1 and value.get("case_id") in CASES)
    _integer(value.get("endpoint_pid"), 1)
    _integer(value.get("capture_started_at_unix_ms"))
    _require(_integer(value.get("capture_finished_at_unix_ms")) >= value["capture_started_at_unix_ms"])
    observations = value.get("observations")
    _require(isinstance(observations, dict))
    safe_observations = {}
    for key, project in (("resource_use", _resource_projection), ("local_files_browse", _browse_projection)):
        if key == "local_files_browse" and value["case_id"] != "local-files-media":
            continue
        observation = observations.get(key)
        _require(isinstance(observation, dict) and observation.get("availability") in ("available", "unavailable"))
        if observation["availability"] == "available":
            if key == "resource_use":
                safe_observations[key] = project({"schema_version": 1, "operations": observation.get("operations")})
            else:
                _require(isinstance(observation.get("events"), list))
                safe_observations[key] = project({"capacity": 256, "retained_scope_events": len(observation["events"]), **observation})
        else:
            safe_observations[key] = {"availability": "unavailable"}
    return {"schema_version": 1, "case_id": value["case_id"], "endpoint_pid": value["endpoint_pid"],
            "capture_started_at_unix_ms": value["capture_started_at_unix_ms"],
            "capture_finished_at_unix_ms": value["capture_finished_at_unix_ms"], "observations": safe_observations}


def compare(before: dict[str, Any], after: dict[str, Any]) -> dict[str, Any]:
    before, after = _validate_capture(before), _validate_capture(after)
    _require(before["case_id"] == after["case_id"])
    report: dict[str, Any] = {"schema_version": 1, "case_id": before["case_id"], "end_to_end_verdict": "not_proven",
        "individual_ui_action_correlation": "not_proven", "gaps": list(GAPS),
        "required_visual_evidence": ["actual_source_selection", "visible_decoded_content", "playback_time_advances",
                                     "one_session_across_display_modes", "view_close_and_explicit_instance_end"]}
    if before["endpoint_pid"] != after["endpoint_pid"] or after["capture_started_at_unix_ms"] < before["capture_finished_at_unix_ms"]:
        report["comparison"] = "incomparable_process_or_clock_window"
        return report
    report["comparison"] = "same_pid_only_not_owner_or_build_proof"
    old, new = before["observations"]["resource_use"], after["observations"]["resource_use"]
    if old["availability"] != "available" or new["availability"] != "available":
        report["resource_receipt"] = {"status": "unavailable"}
    else:
        counts = Counter(json.dumps(row, sort_keys=True) for row in old["operations"])
        changed = []
        for row in new["operations"]:
            key = json.dumps(row, sort_keys=True)
            if counts[key]:
                counts[key] -= 1
            elif row["route"] == "module" and row["module_id"] == "system.multimedia":
                changed.append(row)
        status = "not_observed" if not changed else "ambiguous" if len(changed) > 1 else (
            "failed" if changed[0]["phase"] == "failed" else "observed" if changed[0]["phase"] == "completed" else "not_completed")
        report["resource_receipt"] = {"status": status, "new_or_changed_projection_rows": changed,
            "meaning": "coordinator_projection_delta_not_exact_user_action", "history_complete": False}
    if before["case_id"] == "local-files-media":
        old, new = before["observations"]["local_files_browse"], after["observations"]["local_files_browse"]
        if old["availability"] != "available" or new["availability"] != "available":
            report["local_files_browse"] = {"status": "unavailable"}
        elif (new["newest_sequence"] or 0) < (old["newest_sequence"] or 0):
            report["local_files_browse"] = {"status": "incomparable_ring_or_scope_changed"}
        else:
            events = [row for row in new["events"] if row["sequence"] > (old["newest_sequence"] or 0)]
            report["local_files_browse"] = {"status": "observed" if events else "not_observed", "events": events,
                "history_complete": False, "meaning": "browse_only_not_media_open_or_decode_receipt",
                "errors": sorted({row["error_class"] for row in events if row["phase"] == "result" and row["error_class"] != "ok"})}
    return report


def plan(case_id: str) -> dict[str, Any]:
    _require(case_id in CASES)
    steps = (["In the authenticated source app, open Local Files and choose a real drive/root and directory.",
              "Capture baseline; use a real WAV/MP4 file title or Open With Multimedia action in that same browse view.",
              "Observe the multimedia window and advancing playback time; capture after without changing identity."]
             if case_id == "local-files-media" else
             ["In the authenticated source app, open the actual resource manager and locate an already indexed WAV/MP4 item.",
              "Capture baseline; double-click exactly one resource item using the original UI.",
              "Wait for the real multimedia window and advancing playback time; capture after without changing identity."])
    return {"case_id": case_id, "steps": steps, "capture_is_read_only": True, "gaps": list(GAPS),
            "forbidden_shortcuts": ["private_runtime_injection", "fabricated_view_entry_revision", "direct_path_or_url_open", "bridge_commit_as_ui_playback_proof"]}


def _read_capture(path: Path) -> dict[str, Any]:
    with path.open("rb") as stream:
        data = stream.read(1024 * 1024 + 1)
    _require(len(data) <= 1024 * 1024)
    return _validate_capture(json.loads(data))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    instructions = commands.add_parser("plan")
    instructions.add_argument("--case", choices=CASES, required=True)
    observe = commands.add_parser("capture")
    observe.add_argument("--case", choices=CASES, required=True)
    observe.add_argument("--endpoint-file", type=Path, required=True)
    observe.add_argument("--output", type=Path, required=True)
    delta = commands.add_parser("compare")
    delta.add_argument("--before", type=Path, required=True)
    delta.add_argument("--after", type=Path, required=True)
    delta.add_argument("--output", type=Path, required=True)
    args = parser.parse_args(argv)
    try:
        if args.command == "plan":
            value = plan(args.case)
        elif args.command == "capture":
            value = capture(args.case, args.endpoint_file)
        else:
            value = compare(_read_capture(args.before), _read_capture(args.after))
        if args.command != "plan":
            args.output.parent.mkdir(parents=True, exist_ok=True)
            with args.output.open("x", encoding="utf-8") as stream:
                json.dump(value, stream, ensure_ascii=True, indent=2)
                stream.write("\n")
            print(json.dumps({"written": True, "end_to_end_verdict": value["end_to_end_verdict"]}))
        else:
            print(json.dumps(value, ensure_ascii=True, indent=2))
        return 0
    except FileExistsError:
        print(json.dumps({"written": False, "error_code": "module_cases.output_exists"}))
        return 1
    except Exception as error:
        print(json.dumps({"written": False, "error_code": _safe_error(error)}))
        return 1


if __name__ == "__main__":
    sys.exit(main())
