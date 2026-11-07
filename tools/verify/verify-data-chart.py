"""Isolated real-renderer check; not a live-model or installed-application test."""

from __future__ import annotations

import argparse
import json
from pathlib import Path
import sys
from types import SimpleNamespace
from uuid import uuid4


ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))

from core.beichen_hub.data_chart_toolkit.provider import DataChartCapabilityProvider
from core.beichen_hub.data_chart_toolkit.service import ChartRuntime, DataChartService
from core.beichen_hub.capabilities.engineering.config import EngineeringConfig
from core.beichen_hub.capabilities.engineering.process import ControlledProcessRunner
from core.beichen_hub.sequence_protocol.data_chart_design import data_chart_protocol_provider
from core.beichen_hub.sequence_protocol.registry import AbilityProtocolRegistry


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--node", type=Path, required=True)
    parser.add_argument("--renderer", type=Path, required=True)
    parser.add_argument("--program-root", type=Path, required=True)
    parser.add_argument("--output-root", type=Path, required=True)
    parser.add_argument("--types", nargs="+", help="Only the named fixture types; omitted means all fourteen.")
    args = parser.parse_args()
    output = args.output_root.absolute()
    output.relative_to(ROOT / ".validation")
    if output.exists():
        parser.error("The diagnostic output directory must be new.")
    runtime = ChartRuntime(args.node.absolute(), args.renderer.absolute(), args.program_root.absolute())
    runtime.require_available()
    output.mkdir(parents=True)
    class DiagnosticRunner(ControlledProcessRunner):
        def run(self, *arguments, **options):
            result = super().run(*arguments, **options)
            if result.exit_code:
                (output / "failed-process.json").write_text(json.dumps(result.to_dict(), ensure_ascii=False, indent=2), encoding="utf-8")
            return result
    service = DataChartService(output, runtime=runtime, runner=DiagnosticRunner(EngineeringConfig()))
    provider = DataChartCapabilityProvider(output, service=service)
    handlers = {entry.definition.capability_id: entry.handler for entry in provider.load()}
    context = SimpleNamespace(run_id="run_" + uuid4().hex, is_cancelled=lambda: False)
    protocols = AbilityProtocolRegistry(providers=(data_chart_protocol_provider(),))
    protocols.start()
    protocol = protocols.get("beichen.data_chart.design")
    stage = handlers[protocol.nodes[0].interface_ref.ref_id]
    report = {"scope": "real fixed renderer and registered protocol/provider, no model or application",
              "status": "failed", "renders": [], "checks": {}}
    try:
        fixtures = ROOT / "tests/beichen_hub/fixtures/data_chart"
        selected_types = set(args.types or [path.stem for path in fixtures.glob("*.json")])
        assert selected_types and selected_types <= {path.stem for path in fixtures.glob("*.json")}
        def step(request):
            return stage.execute({"request": {"session": "primary", **request}}, context)
        navigation = step({"action": "navigate", "trigger": "teaching", "trigger_evidence": "Isolated verification fixture",
                           "need": "Verify the migrated fixed renderer", "expected_gain": "Visible registered chart output"})
        assert len(navigation["navigation"]) == 14
        selected = step({"action": "select", "selection": [{"id": "pie", "branch": "pie.general.v2"}]})
        assert len(selected["forms"]) == 1
        if "pie" in selected_types:
            registration = json.loads((fixtures / "pie.json").read_text(encoding="utf-8"))
            result = step({"action": "submit", "registrations": [registration]})
            if result.get("status") != "completed":
                report["failed_stage_result"] = result
                raise AssertionError("The registered design stage did not complete its fixed render.")
            assert len(result["_response_attachments"]) == 1
            path = Path(result["_response_attachments"][0]["locators"][0]["value"])
            before = path.stat().st_mtime_ns
            repeat = step({"action": "submit", "registrations": [registration]})
            assert repeat["cached"] and path.stat().st_mtime_ns == before
            report["checks"]["three_stages_and_no_redraw"] = True
            report["renders"].append({"type": "pie", "png": str(path)})
        for fixture in sorted(fixtures.glob("*.json")):
            if fixture.stem == "pie" or fixture.stem not in selected_types:
                continue
            value = json.loads(fixture.read_text(encoding="utf-8"))
            rendered = handlers["beichen.data_chart.render"].execute({"registration": value}, context)
            assert rendered["status"] == "completed" and len(rendered["_response_attachments"]) == 1
            report["renders"].append({"type": value["type"], "png": rendered["_response_attachments"][0]["locators"][0]["value"]})
            print("rendered " + value["type"], flush=True)
        no_chart = {"session": "nochart", "action": "navigate", "trigger": "explicit_visual_request",
                    "trigger_evidence": "Review whether a chart is useful", "need": "A short definition", "expected_gain": "None after review"}
        stage.execute({"request": no_chart}, context)
        exited = stage.execute({"request": {"session": "nochart", "action": "exit", "reason": "Natural language is sufficient"}}, context)
        assert exited["charts"] == 0 and "_response_attachments" not in exited
        report["checks"]["zero_chart_exit"] = True
        report["checks"]["selected_types"] = sorted(selected_types)
        assert len(report["renders"]) == len(selected_types)
        report["status"] = "passed"
        return 0
    except Exception as error:
        report["error"] = {"type": type(error).__name__, "code": getattr(error, "code", None), "message": str(error)}
        return 1
    finally:
        protocols.stop()
        (output / "report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
        print(json.dumps({"status": report["status"], "render_count": len(report["renders"]), "report": str(output / "report.json")}))


if __name__ == "__main__":
    raise SystemExit(main())
