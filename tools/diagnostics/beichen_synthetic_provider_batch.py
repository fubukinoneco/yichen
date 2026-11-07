"""Opt-in owned AgentRunner checkpoint. Default mode never dispatches a model."""
from __future__ import annotations

import argparse
import json
import sys
import time
from pathlib import Path
from uuid import uuid4

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))

from tests.fixtures.beichen_bounded_provider_runtime import (
    FixtureError, Limits, build_runtime,
)


PROMPTS = {
    "smoke": "Synthetic provider checkpoint. Reply with exactly: SYNTHETIC_OK. Do not call tools.",
    "guides": (
        "Read-only synthetic checkpoint. Use normal progressive tool disclosure to find "
        "and read beichen.sequence.authoring_guide and beichen.xingshi.operating_guide. "
        "Describe each guide in one sentence. Only discover, describe and read. Do not "
        "create, register, execute protocols, modify files, memories, settings or databases. "
        "Stop and report a missing capability instead of repeating attempts."
    ),
}
NATIVE_CHECKPOINT = "author_package_business"


def run_checkpoint(runtime, guard, owned_root: Path, channel_id: str,
                   model_id: str, checkpoint: str):
    from core.beichen_hub import BeichenApplication, LLMCoreMaintenanceConfig, NativeFrontendAdapter
    from core.beichen_hub.personality_model import PersonalityModelBinding

    application = None
    run_id = None
    try:
        application = BeichenApplication(
            project_root=owned_root, core_runtime=runtime,
            maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
        )
        revision = application.personality_model.snapshot().revision or 0
        switched = application.personality_model.switch_model(
            PersonalityModelBinding(channel_id=channel_id, model_id=model_id),
            expected_revision=revision,
        )
        if switched.kind.value not in {"activated", "unchanged"}:
            raise FixtureError("fixture.personality_route_unavailable")
        application.start()
        request_id = "provider-fixture-" + uuid4().hex
        submitted = NativeFrontendAdapter(application).submit_message(
            text=PROMPTS[checkpoint], channel_id=channel_id, model_id=model_id,
            session_id=request_id, external_event_id=request_id,
        )
        run_id = submitted["run_id"]
        deadline = time.monotonic() + guard.limits.run_seconds
        terminal = {"completed", "failed", "cancelled", "timed_out"}
        while True:
            state = application.runtime.get_run(run_id)
            status = state.status.value
            if status in terminal:
                break
            if status in {"waiting_for_input", "waiting_for_confirmation"} or time.monotonic() >= deadline:
                application.runtime.cancel_run(run_id, reason="synthetic_checkpoint_stop")
                status = "cancel_requested"
                break
            time.sleep(0.2)
        records = application.xingshi_graph.trace_for_run(run_id, limit=128)
        return {"checkpoint": checkpoint, "request_id": request_id, "run_id": str(run_id),
                "run_status": status, "trace_categories": sorted({record.category.value for record in records}),
                "budget": guard.snapshot(),
                "scope": "owned_agent_runner_not_native_migration_app",
                "tool_coverage": "inspect_original_owned_receipts_not_model_claims"}
    except BaseException:
        raise FixtureError("fixture.checkpoint_failed") from None
    finally:
        if application is not None:
            try:
                if run_id is not None:
                    application.runtime.cancel_run(run_id, reason="synthetic_fixture_cleanup")
                application.stop()
            except BaseException:
                raise FixtureError("fixture.cleanup_failed") from None


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source-config", type=Path, required=True)
    parser.add_argument("--owned-root", type=Path, required=True)
    parser.add_argument("--channel-id", required=True)
    parser.add_argument("--model-id", required=True)
    parser.add_argument("--checkpoint", choices=(*PROMPTS, NATIVE_CHECKPOINT), default="smoke")
    parser.add_argument("--closure-mode", choices=("fake", "live"), default="fake")
    parser.add_argument("--execute-live", action="store_true")
    args = parser.parse_args(argv)
    runtime = None
    try:
        if args.owned_root.exists():
            raise FixtureError("fixture.owned_root_must_be_new")
        args.owned_root.mkdir(parents=True)
        if args.checkpoint == NATIVE_CHECKPOINT:
            if args.execute_live:
                raise FixtureError("fixture.closure_requires_separate_native_gate")
            from tests.fixtures.beichen_provider_closure_packet import prepare_packet
            packet = prepare_packet(args.owned_root, args.source_config,
                                    args.channel_id, args.model_id,
                                    live=args.closure_mode == "live")
            report = {"mode": "packet_only", "checkpoint": NATIVE_CHECKPOINT,
                      "packet_path": str(args.owned_root.resolve() / "closure-packet.json"),
                      "native_filter": packet["native_filter"], "limits": packet["limits"],
                      "provider_calls": 0, "source_configuration_read": False,
                      "execution": packet["execution"], "scope": packet["scope"]}
            (args.owned_root / "safe-report.json").write_text(
                json.dumps(report, ensure_ascii=True, indent=2), encoding="utf-8")
            print(json.dumps(report, ensure_ascii=True))
            return 0
        limits = Limits(calls=4, calls_per_run=4, runs=1, output_total=4000)
        runtime, guard = build_runtime(args.source_config, args.owned_root,
                                       args.channel_id, args.model_id, limits)
        report = {"mode": "preflight", "provider": "volcengine",
                  "budget": guard.snapshot(), "provider_calls": 0}
        if args.execute_live:
            report = run_checkpoint(runtime, guard, args.owned_root,
                                    args.channel_id, args.model_id, args.checkpoint)
        (args.owned_root / "safe-report.json").write_text(
            json.dumps(report, ensure_ascii=True, indent=2), encoding="utf-8")
        print(json.dumps(report, ensure_ascii=True))
        return 0 if report.get("run_status", "completed") == "completed" else 2
    except BaseException:
        print('{"error":"fixture.batch_failed","details_suppressed":true}')
        return 2
    finally:
        if runtime is not None:
            try:
                runtime.stop()
                runtime.manager.close()
            except BaseException:
                pass


if __name__ == "__main__":
    raise SystemExit(main())
