"""On-demand monitor for a YiChen desktop build via the native control bridge.

This monitor is intentionally pull-based: every invocation reads the bridge
once (fresh endpoint discovery, because the port/token rotate per app start)
and prints a compact result. It never polls, never sleeps, and keeps running
state nowhere, so calling it costs only the data you asked for.

Usage:
    python build_monitor.py [--build-root <build-dir>] snapshot
    python build_monitor.py [--build-root <build-dir>] diag [--limit N] [--severity info|warning|error] [--code CODE]
    python build_monitor.py [--build-root <build-dir>] tasks [--limit N]
    python build_monitor.py [--build-root <build-dir>] task --execution-ref <task_ref>
    python build_monitor.py [--build-root <build-dir>] instances [--instance-id <id>]
    python build_monitor.py [--build-root <build-dir>] workbench|activity|ready|status|control
    python build_monitor.py [--build-root <build-dir>] raw <bridge-operation> [args...]

`snapshot` is the default command. `raw` passes through to bridge_client.py so
every bridge operation remains reachable from one entry point.
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
from datetime import datetime
from pathlib import Path
from typing import Any
from urllib.parse import quote, urlencode

import bridge_client


DEFAULT_BUILD_ROOT = Path(r"I:\yichen\dist\yichen-v0.2-windows-x64\yichen-v0.2-windows-x64")
ENDPOINT_RELATIVE = Path("data") / "system" / "agent-bridge" / "endpoint.json"


def _epoch_ms_to_time(value: Any) -> str:
    if not isinstance(value, (int, float)):
        return "-"
    return datetime.fromtimestamp(value / 1000).strftime("%H:%M:%S")


def _load_endpoint(build_root: Path) -> tuple[dict[str, Any], Path]:
    endpoint_file = build_root / ENDPOINT_RELATIVE
    if not endpoint_file.is_file():
        raise RuntimeError(
            f"endpoint missing: {endpoint_file} (desktop app not running or wrong build root)"
        )
    return bridge_client._read_endpoint(endpoint_file), endpoint_file


def _call(endpoint: dict[str, Any], method: str, path: str) -> dict[str, Any]:
    return bridge_client._request(endpoint, method, path)


def _print_json(value: Any) -> None:
    print(json.dumps(value, ensure_ascii=False, indent=2))


def _summarize_diagnostics(entries: list[dict[str, Any]]) -> dict[str, Any]:
    counts: dict[str, int] = {"total": len(entries)}
    for entry in entries:
        severity = entry.get("severity", "unknown")
        counts[severity] = counts.get(severity, 0) + 1
        result = entry.get("result", "unknown")
        counts[f"result:{result}"] = counts.get(f"result:{result}", 0) + 1
    return counts


def _print_diag_entry(entry: dict[str, Any]) -> None:
    marker = {
        "error": "E",
        "warning": "W",
        "info": "I",
    }.get(entry.get("severity", ""), "?")
    cause = entry.get("cause_code")
    suffix = f" cause={cause}" if cause else ""
    print(
        f"[{_epoch_ms_to_time(entry.get('recorded_at_unix_ms'))}] {marker} "
        f"{entry.get('result', '?')} {entry.get('code', '?')} "
        f"({entry.get('subsystem', '?')}/{entry.get('phase', '?')}){suffix}"
    )


def _cmd_snapshot(endpoint: dict[str, Any], endpoint_file: Path, as_json: bool) -> int:
    status = _call(endpoint, "GET", "/api/agent/v1/status")["data"]
    workbench = _call(endpoint, "GET", "/api/agent/v1/workbench/diagnostics")["data"]
    diag = _call(endpoint, "GET", "/api/agent/v1/diagnostics?limit=20")["data"]
    tasks = _call(endpoint, "GET", "/api/agent/v1/workbench/tasks?limit=5")["data"]
    instances = _call(endpoint, "GET", "/api/agent/v1/components/instances")["data"]
    activity = _call(endpoint, "GET", "/api/agent/v1/resource/index/activity")["data"]
    ready = _call(endpoint, "GET", "/api/agent/v1/resource/index/ready")["data"]

    if as_json:
        _print_json(
            {
                "endpoint_file": str(endpoint_file),
                "status": status,
                "workbench": workbench,
                "diagnostics": diag,
                "tasks": tasks,
                "components": instances,
                "activity": activity,
                "ready": ready,
            }
        )
        return 0

    print(f"build: {endpoint_file.parents[3]}")
    data_root = status.get("data_root", "-").lstrip("\\\\?\\")
    print(
        f"desktop: pid={status.get('pid')} "
        f"data_root={data_root}"
    )
    print(
        f"workbench: health={workbench.get('health')} phase={workbench.get('phase')} "
        f"desired={workbench.get('desired')} pid={workbench.get('pid')} "
        f"restarts={workbench.get('restart_attempts_in_window')} "
        f"last_exit={workbench.get('last_exit') or '-'}"
    )
    failures = workbench.get("recent_task_failures") or {}
    print(f"recent task failures: {len(failures.get('failures') or [])}")

    counts = _summarize_diagnostics(diag.get("entries") or [])
    clamped = " (clamped)" if diag.get("cursor_was_clamped") else ""
    print(
        f"diagnostics: {counts['total']}{clamped} "
        f"info={counts.get('info', 0)} warning={counts.get('warning', 0)} "
        f"error={counts.get('error', 0)}"
    )
    problems = [
        entry
        for entry in diag.get("entries") or []
        if entry.get("severity") in ("warning", "error")
        or entry.get("result") == "failed"
    ]
    for entry in problems[:10]:
        _print_diag_entry(entry)

    activity_summary: dict[str, Any] = {
        "has_active_work": (activity.get("outcome") or {}).get("data", {}).get(
            "has_active_work"
        )
    }
    batches = activity.get("agent_observability") or []
    failed_batches = [b for b in batches if b.get("batch_status") == "failed"]
    activity_summary["batches"] = len(batches)
    activity_summary["failed_batches"] = len(failed_batches)
    if failed_batches:
        activity_summary["first_error_code"] = failed_batches[0].get("first_error_code")
    print(
        "index activity: "
        + " ".join(f"{key}={value}" for key, value in activity_summary.items())
    )
    print(
        f"index ready: scope_generation={(ready.get('scope') or {}).get('generation')} "
        f"scheme_rev={ready.get('scheme_revision')} binding_rev={ready.get('binding_revision')} "
        f"resources={len(ready.get('resources') or [])}"
    )
    print(f"components: instances={len(instances.get('instances') or [])}")

    _print_workbench_tasks(tasks)
    return 0


def _cmd_diag(endpoint: dict[str, Any], args: argparse.Namespace) -> int:
    query = []
    if args.limit is not None:
        query.append(f"limit={args.limit}")
    if args.cursor:
        query.append(f"cursor={args.cursor}")
    if args.code:
        query.append(f"code={args.code}")
    if args.severity:
        query.append(f"severity={args.severity}")
    path = "/api/agent/v1/diagnostics" + (f"?{'&'.join(query)}" if query else "")
    data = _call(endpoint, "GET", path)["data"]
    if args.json:
        _print_json(data)
        return 0
    entries = data.get("entries") or []
    counts = _summarize_diagnostics(entries)
    print(
        f"{counts['total']} entries: "
        f"info={counts.get('info', 0)} warning={counts.get('warning', 0)} "
        f"error={counts.get('error', 0)} next_cursor={data.get('next_cursor') or '-'}"
    )
    for entry in entries:
        _print_diag_entry(entry)
    return 0


def _cmd_tasks(endpoint: dict[str, Any], args: argparse.Namespace) -> int:
    query = urlencode({key: value for key, value in {
        "limit": args.limit, "cursor": args.cursor,
    }.items() if value is not None})
    path = "/api/agent/v1/workbench/tasks" + (f"?{query}" if query else "")
    data = _call(endpoint, "GET", path)["data"]
    if args.json:
        _print_json(data)
        return 0
    _print_workbench_tasks(data)
    return 0


def _print_workbench_tasks(data: dict[str, Any]) -> None:
    tasks = data.get("tasks") or []
    print(f"{len(tasks)} tasks (next_cursor={data.get('next_cursor') or '-'})")
    for task in tasks:
        state = task.get("terminal_disposition") or task.get("phase") or task.get("lifecycle_state", "?")
        started = _epoch_ms_to_time(task.get("created_at_unix_ms"))
        finished = _epoch_ms_to_time(task.get("finalized_at_unix_ms"))
        print(f"  {task.get('execution_ref', '?')} {state} {started}->{finished}")


def _cmd_instances(endpoint: dict[str, Any], args: argparse.Namespace) -> int:
    path = "/api/agent/v1/components/instances"
    if args.instance_id:
        path += f"?instance_id={args.instance_id}"
    data = _call(endpoint, "GET", path)["data"]
    if args.json:
        _print_json(data)
        return 0
    instances = data.get("instances") or []
    print(f"{len(instances)} instances")
    for instance in instances:
        print(
            f"  {instance.get('instance_id', '?')} "
            f"observed={instance.get('observed')} desired={instance.get('desired')} "
            f"lifecycle={instance.get('lifecycle')} rev={instance.get('revision')}"
        )
    return 0


def _cmd_single(endpoint: dict[str, Any], path: str, label: str, as_json: bool) -> int:
    data = _call(endpoint, "GET", path)
    if as_json:
        _print_json(data)
    else:
        print(f"{label}: {json.dumps(data['data'], ensure_ascii=False, indent=2)}")
    return 0


def _cmd_raw(build_root: Path, args: argparse.Namespace) -> int:
    if not args.bridge_operation:
        raise RuntimeError("raw requires a bridge operation (e.g. stage2-status)")
    endpoint_file = build_root / ENDPOINT_RELATIVE
    if not endpoint_file.is_file():
        raise RuntimeError(f"endpoint missing: {endpoint_file}")
    command = [
        sys.executable,
        str(Path(__file__).with_name("bridge_client.py")),
        "--endpoint-file",
        str(endpoint_file),
        args.bridge_operation,
        *args.bridge_args,
    ]
    result = subprocess.run(command)
    return result.returncode


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--build-root",
        type=Path,
        default=DEFAULT_BUILD_ROOT,
        help="build directory containing data/system/agent-bridge/endpoint.json",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="print raw JSON instead of the compact summary",
    )
    subparsers = parser.add_subparsers(dest="command")

    snapshot_parser = subparsers.add_parser("snapshot", help="compact status overview")
    snapshot_parser.add_argument("--json", action="store_true", help=argparse.SUPPRESS)
    snapshot_parser.set_defaults(handler=_cmd_snapshot)

    diag_parser = subparsers.add_parser("diag", help="diagnostics ledger")
    diag_parser.add_argument("--json", action="store_true", help=argparse.SUPPRESS)
    diag_parser.add_argument("--limit", type=int)
    diag_parser.add_argument("--cursor")
    diag_parser.add_argument("--code")
    diag_parser.add_argument("--severity", choices=["info", "warning", "error"])
    diag_parser.set_defaults(handler=_cmd_diag)

    tasks_parser = subparsers.add_parser("tasks", help="V2 workbench tasks")
    tasks_parser.add_argument("--json", action="store_true", help=argparse.SUPPRESS)
    tasks_parser.add_argument("--limit", type=int)
    tasks_parser.add_argument("--cursor")
    tasks_parser.set_defaults(handler=_cmd_tasks)

    task_parser = subparsers.add_parser("task", help="single V2 task status")
    task_parser.add_argument("--json", action="store_true", help=argparse.SUPPRESS)
    task_parser.add_argument("--execution-ref", required=True)
    task_parser.set_defaults(handler=lambda endpoint, args: _cmd_single(
        endpoint,
        f"/api/agent/v1/workbench/task?execution_ref={quote(args.execution_ref, safe='')}",
        "task",
        args.json,
    ))

    instances_parser = subparsers.add_parser("instances", help="component instances")
    instances_parser.add_argument("--json", action="store_true", help=argparse.SUPPRESS)
    instances_parser.add_argument("--instance-id")
    instances_parser.set_defaults(handler=_cmd_instances)

    for name, label in (
        ("workbench", "workbench"),
        ("activity", "index activity"),
        ("ready", "index ready"),
        ("status", "status"),
        ("control", "control"),
    ):
        sub = subparsers.add_parser(name, help=f"read {label}")
        sub.add_argument("--json", action="store_true", help=argparse.SUPPRESS)
        sub.set_defaults(handler=lambda endpoint, args, name=name, label=label: _cmd_single(
            endpoint,
            {
                "workbench": "/api/agent/v1/workbench/diagnostics",
                "activity": "/api/agent/v1/resource/index/activity",
                "ready": "/api/agent/v1/resource/index/ready",
                "status": "/api/agent/v1/status",
                "control": "/api/agent/v1/control",
            }[name],
            label,
            args.json,
        ))

    raw_parser = subparsers.add_parser("raw", help="passthrough to bridge_client.py")
    raw_parser.add_argument("bridge_operation")
    raw_parser.add_argument("bridge_args", nargs=argparse.REMAINDER)
    raw_parser.set_defaults(handler=lambda endpoint, args: None)

    parser.set_defaults(handler=_cmd_snapshot)
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = _build_parser()
    args = parser.parse_args(argv)
    try:
        if args.command == "raw":
            return _cmd_raw(args.build_root, args)
        endpoint, endpoint_file = _load_endpoint(args.build_root)
        if args.command is None or args.command == "snapshot":
            return _cmd_snapshot(endpoint, endpoint_file, args.json)
        return getattr(args, "handler")(endpoint, args)
    except RuntimeError as error:
        print(f"monitor error: {error}", file=sys.stderr)
        return 2
    except OSError as error:
        print(f"monitor error: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    try:
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
        sys.stderr.reconfigure(encoding="utf-8", errors="replace")
    except Exception:
        pass
    raise SystemExit(main())
