from __future__ import annotations

import argparse
import json
import os
import platform
import sys
import time
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

from .assets import LocalLlmAssetCatalog, LocalLlmAssetError
from .server import LocalLlamaServerError, LocalLlamaServerSession
from .windows_process import available_physical_memory, process_exists


TRIAL_CASES = (
    {
        "case_id": "cpuz_application",
        "expected_category": "application",
        "facts": {
            "resource_name": "cpuz",
            "boundary": "directory",
            "entry_names": ["cpuz_x64.exe", "cpuz.ini", "readme.txt"],
            "extensions": [".exe", ".ini", ".txt"],
            "size_bytes": 5242880,
        },
    },
    {
        "case_id": "paper_document",
        "expected_category": "document",
        "facts": {
            "resource_name": "database_workflow_paper.pdf",
            "boundary": "file",
            "entry_names": ["database_workflow_paper.pdf"],
            "extensions": [".pdf"],
            "size_bytes": 7340032,
        },
    },
    {
        "case_id": "music_album",
        "expected_category": "audio",
        "facts": {
            "resource_name": "Original Soundtrack",
            "boundary": "directory",
            "entry_names": ["01.flac", "02.flac", "cover.jpg", "album.cue"],
            "extensions": [".flac", ".jpg", ".cue"],
            "size_bytes": 734003200,
        },
    },
)


def run_trial(
    resource_root: Path,
    *,
    model_ids: list[str],
    cycles: int,
    threads: int,
    context_size: int,
    sleep_idle_seconds: int,
) -> dict[str, Any]:
    catalog = LocalLlmAssetCatalog.from_resource_root(resource_root)
    catalog.verify_runtime(strict_hash=True)
    catalog.verify_notices(strict_hash=True)
    report: dict[str, Any] = {
        "schema_version": "1.0",
        "trial": "local_cpu_lifecycle",
        "started_at": datetime.now(UTC).isoformat(),
        "environment": {
            "platform": platform.platform(),
            "python": sys.version.split()[0],
            "logical_cpu_count": os.cpu_count(),
            "threads": threads,
            "context_size": context_size,
            "sleep_idle_seconds": sleep_idle_seconds,
        },
        "runtime": {
            "runtime_id": catalog.manifest.runtime.runtime_id,
            "version": catalog.manifest.runtime.version,
            "commit": catalog.manifest.runtime.commit,
        },
        "models": [],
    }
    for model_id in model_ids:
        catalog.verify_model(model_id, strict_hash=True)
        model = catalog.model(model_id)
        model_result: dict[str, Any] = {
            "model_id": model.model_id,
            "display_name": model.display_name,
            "file_size_bytes": model.file.size,
            "quantization": model.quantization,
            "cycles": [],
        }
        for cycle_index in range(cycles):
            case = TRIAL_CASES[cycle_index % len(TRIAL_CASES)]
            cycle = _run_cycle(
                catalog,
                model_id,
                cycle_index=cycle_index + 1,
                case=case,
                threads=threads,
                context_size=context_size,
                sleep_idle_seconds=sleep_idle_seconds,
                observe_soft_unload=cycle_index == 0,
            )
            model_result["cycles"].append(cycle)
        report["models"].append(model_result)
    report["completed_at"] = datetime.now(UTC).isoformat()
    return report


def _run_cycle(
    catalog: LocalLlmAssetCatalog,
    model_id: str,
    *,
    cycle_index: int,
    case: dict[str, Any],
    threads: int,
    context_size: int,
    sleep_idle_seconds: int,
    observe_soft_unload: bool,
) -> dict[str, Any]:
    cycle: dict[str, Any] = {
        "cycle": cycle_index,
        "case_id": case["case_id"],
        "expected_category": case["expected_category"],
        "available_memory_before_bytes": available_physical_memory(),
        "soft_unload_observed": observe_soft_unload,
    }
    session = LocalLlamaServerSession(
        catalog,
        model_id,
        threads=threads,
        context_size=context_size,
        sleep_idle_seconds=sleep_idle_seconds,
    )
    pid: int | None = None
    try:
        cycle["load_seconds"] = session.start()
        pid = session.pid
        cycle["pid"] = pid
        cycle["memory_ready"] = session.memory().payload()
        first = session.classify(case["facts"])
        cycle["first_classification"] = first
        cycle["classification_matches_expected"] = (
            first["classification"]["category"] == case["expected_category"]
        )
        cycle["memory_after_first_classification"] = session.memory().payload()
        if observe_soft_unload:
            cycle["sleep_transition_seconds"] = session.wait_until_sleeping(
                timeout_seconds=max(30.0, sleep_idle_seconds + 15.0)
            )
            cycle["memory_sleep_0s"] = session.memory().payload()
            time.sleep(1.0)
            cycle["memory_sleep_1s"] = session.memory().payload()
            time.sleep(4.0)
            cycle["memory_sleep_5s"] = session.memory().payload()
            time.sleep(25.0)
            cycle["memory_sleep_30s"] = session.memory().payload()
            wake_started = time.perf_counter()
            wake = session.classify(case["facts"])
            cycle["wake_seconds"] = time.perf_counter() - wake_started
            cycle["wake_classification"] = wake
            cycle["memory_after_wake"] = session.memory().payload()
        cycle["stop"] = session.close()
    except (LocalLlmAssetError, LocalLlamaServerError, OSError, RuntimeError) as error:
        cycle["error"] = {
            "code": getattr(error, "code", "llm.local.trial_failed"),
            "type": type(error).__name__,
            "detail": str(error)[:500],
        }
        cycle["diagnostics"] = session.diagnostics()[-40:]
        cycle["stop"] = session.close()
    time.sleep(1.0)
    cycle["pid_alive_after_1s"] = process_exists(pid) if pid is not None else None
    cycle["available_memory_after_1s_bytes"] = available_physical_memory()
    time.sleep(4.0)
    cycle["pid_alive_after_5s"] = process_exists(pid) if pid is not None else None
    cycle["available_memory_after_5s_bytes"] = available_physical_memory()
    return cycle


def _parse_arguments() -> argparse.Namespace:
    project_root = Path(__file__).resolve().parents[3]
    parser = argparse.ArgumentParser(
        description="Run an isolated local CPU model load and unload trial."
    )
    parser.add_argument("--resource-root", type=Path, default=project_root)
    parser.add_argument(
        "--model",
        action="append",
        dest="models",
        required=True,
        help="Pinned model ID; may be repeated.",
    )
    parser.add_argument("--cycles", type=int, default=3)
    parser.add_argument("--threads", type=int, default=min(8, os.cpu_count() or 4))
    parser.add_argument("--context-size", type=int, default=2048)
    parser.add_argument("--sleep-idle-seconds", type=int, default=5)
    parser.add_argument("--output", type=Path)
    return parser.parse_args()


def main() -> int:
    arguments = _parse_arguments()
    if arguments.cycles < 1 or arguments.cycles > 5:
        raise SystemExit("--cycles must be between 1 and 5")
    models = arguments.models
    output = arguments.output
    if output is None:
        stamp = datetime.now().strftime("%Y%m%d-%H%M%S")
        output = (
            arguments.resource_root
            / "runtime_state"
            / "local_llm_benchmark"
            / f"local-cpu-trial-{stamp}.json"
        )
    report = run_trial(
        arguments.resource_root.resolve(),
        model_ids=models,
        cycles=arguments.cycles,
        threads=arguments.threads,
        context_size=arguments.context_size,
        sleep_idle_seconds=arguments.sleep_idle_seconds,
    )
    output = output.resolve()
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(
        json.dumps(report, ensure_ascii=False, indent=2, allow_nan=False) + "\n",
        encoding="utf-8",
    )
    print(
        json.dumps({"status": "completed", "report": str(output)}, ensure_ascii=False)
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
