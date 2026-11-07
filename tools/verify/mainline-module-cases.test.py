"""Isolated projection/transport tests; never connect to a running app."""

from __future__ import annotations

from copy import deepcopy
import importlib.util
import io
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch


SPEC = importlib.util.spec_from_file_location("mainline_module_cases", Path(__file__).with_name("mainline-module-cases.py"))
assert SPEC is not None and SPEC.loader is not None
cases = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(cases)


def operation(phase="completed", *, instance="multimedia-1", updated=20):
    return {"contract_version": 2, "pipeline_id": "media.video", "route": "module", "phase": phase,
            "module_id": "system.multimedia", "component_id": None, "instance_id": instance,
            "capabilities": ["video"], "error_code": "media.decode_failed" if phase == "failed" else None,
            "created_at_unix_ms": 10, "updated_at_unix_ms": updated}


def event(sequence, *, error="ok"):
    return {"sequence": sequence, "request": 1, "stage": "qualify", "phase": "result", "checkpoint": "current_scope_after",
            "monotonic_ms": 20, "unix_time_ms": 30, "request_elapsed_ms": 1, "view_correlation": "a" * 64,
            "page_generation": 2, "worker_generation": "worker-1", "requested_rows": 1, "continuation": False,
            "slot": None, "row_count": 1, "denied_count": 0, "list_present": None, "error_class": error}


def browse(events=()):
    return {"capacity": 256, "domain_present": True, "history_complete": False, "retained_scope_events": len(events),
            "oldest_sequence": events[0]["sequence"] if events else None,
            "newest_sequence": events[-1]["sequence"] if events else None, "events": list(events)}


def fake_bridge(*, operations=(), events=(), error_path=None, changed=False):
    endpoint = {"port": 12345, "pid": 9876, "token": "a" * 64}
    calls = []
    reads = 0

    def read_endpoint(_path):
        nonlocal reads
        reads += 1
        return {**endpoint, "token": "b" * 64} if changed and reads > 1 else dict(endpoint)

    def request(_endpoint, method, path, *body):
        calls.append((method, path, body))
        if path == error_path:
            raise RuntimeError("private raw path C:\\secret\\owner-file token=" + "a" * 64)
        data = ({"endpoints": [{"method": "GET", "path": path} for path in cases.READ_PATHS], "token": "private-control-token"}
                if path == cases.CONTROL else {"schema_version": 1, "operations": list(operations)}
                if path == cases.RESOURCE_USE else browse(events))
        return {"ok": True, "data": data}

    return SimpleNamespace(_read_endpoint=read_endpoint, _request=request, calls=calls)


def snapshot(*, operations=(), events=(), case_id="resource-double-click", start=100, pid=9876):
    value = cases.capture(case_id, Path("not-read-by-fake"), bridge=fake_bridge(operations=operations, events=events))
    value.update(endpoint_pid=pid, capture_started_at_unix_ms=start, capture_finished_at_unix_ms=start + 1)
    return value


class ModuleCasesTests(unittest.TestCase):
    def test_capture_is_get_only_bounded_and_drops_extra_authority(self):
        row = {**operation(), "use_id": "private-use", "target": {"path": "C:\\private"}, "token": "private-token", "url": "https://private"}
        trace = {**event(1), "view_ref": "private-view", "entry_ref": "private-entry", "revision": "private-revision"}
        bridge = fake_bridge(operations=[row], events=[trace])
        value = cases.capture("local-files-media", Path("not-read"), bridge=bridge)
        self.assertEqual(bridge.calls, [("GET", cases.CONTROL, ()), ("GET", cases.RESOURCE_USE, ()), ("GET", cases.LOCAL_BROWSE, ())])
        encoded = json.dumps(value)
        for private in ("private-use", "private-token", "private-view", "private-entry", "private-revision", "C:\\private", "https://private"):
            self.assertNotIn(private, encoded)
        self.assertNotIn("token", encoded)
        self.assertEqual(value["end_to_end_verdict"], "not_proven")

    def test_resource_case_does_not_touch_local_files_and_unavailable_is_not_empty_success(self):
        bridge = fake_bridge(error_path=cases.RESOURCE_USE)
        value = cases.capture("resource-double-click", Path("unused"), bridge=bridge)
        self.assertEqual(len(bridge.calls), 2)
        self.assertEqual(value["observations"]["resource_use"], {"availability": "unavailable", "error_code": "module_cases.observation_unavailable"})
        self.assertNotIn("secret", json.dumps(value))
        report = cases.compare(value, {**value, "capture_started_at_unix_ms": value["capture_finished_at_unix_ms"]})
        self.assertEqual(report["resource_receipt"]["status"], "unavailable")

    def test_endpoint_changes_never_publish_mixed_process_capture(self):
        with self.assertRaisesRegex(cases.EvidenceError, "endpoint_changed"):
            cases.capture("local-files-media", Path("unused"), bridge=fake_bridge(changed=True))

    def test_original_endpoint_validator_rejects_invalid_token_before_transport(self):
        bridge = cases._bridge_client()
        with TemporaryDirectory() as directory, patch.object(bridge, "_request") as request:
            endpoint = Path(directory) / "endpoint.json"
            endpoint.write_text(json.dumps({"port": 12345, "pid": 9876, "token": "A" * 64}), encoding="utf-8")
            with self.assertRaisesRegex(RuntimeError, "agent.endpoint_invalid"):
                cases.capture("resource-double-click", endpoint, bridge=bridge)
            request.assert_not_called()

    def test_completed_delta_is_observation_not_decode_or_exact_action_proof(self):
        report = cases.compare(snapshot(operations=[operation("opening")]), snapshot(operations=[operation()], start=200))
        self.assertEqual(report["resource_receipt"]["status"], "observed")
        self.assertEqual(report["end_to_end_verdict"], "not_proven")
        self.assertEqual(report["individual_ui_action_correlation"], "not_proven")
        self.assertIn("exit_time_source_lease_cleanup_not_observable", report["gaps"])
        self.assertIn("playback_time_advances", report["required_visual_evidence"])

    def test_delta_preserves_duplicates_and_distinguishes_ambiguity_failure_and_pending(self):
        before = snapshot(operations=[operation()])
        for rows, expected in (([operation()], "not_observed"), ([operation(), operation()], "observed"),
                               ([operation(), operation(), operation()], "ambiguous"),
                               ([operation("failed")], "failed"), ([operation("opening")], "not_completed")):
            with self.subTest(expected=expected, count=len(rows)):
                self.assertEqual(cases.compare(before, snapshot(operations=rows, start=200))["resource_receipt"]["status"], expected)

    def test_browse_observation_does_not_claim_media_open_and_ring_reset_is_incomparable(self):
        before = snapshot(case_id="local-files-media", events=[event(4)])
        after = snapshot(case_id="local-files-media", events=[event(4), event(5, error="local_files.denied")], start=200)
        report = cases.compare(before, after)
        observed = report["local_files_browse"]
        self.assertEqual([row["sequence"] for row in observed["events"]], [5])
        self.assertEqual(observed["errors"], ["local_files.denied"])
        self.assertEqual(observed["meaning"], "browse_only_not_media_open_or_decode_receipt")
        self.assertFalse(observed["history_complete"])
        reset = snapshot(case_id="local-files-media", events=[event(1)], start=200)
        self.assertEqual(cases.compare(before, reset)["local_files_browse"]["status"], "incomparable_ring_or_scope_changed")

    def test_unknown_versions_oversize_pages_and_bad_sequences_fail_closed(self):
        with self.assertRaises(cases.EvidenceError):
            cases._resource_projection({"schema_version": 1, "operations": [operation()] * 51})
        with self.assertRaises(cases.EvidenceError):
            cases._resource_projection({"schema_version": 1, "operations": [{**operation(), "contract_version": 3}]})
        with self.assertRaises(cases.EvidenceError):
            cases._resource_projection({"schema_version": True, "operations": []})
        with self.assertRaises(cases.EvidenceError):
            cases._browse_projection(browse([event(2), event(2)]))
        with self.assertRaises(cases.EvidenceError):
            cases._browse_projection(browse([event(index + 1) for index in range(257)]))
        with self.assertRaises(cases.EvidenceError):
            cases.compare({**snapshot(), "schema_version": 2}, snapshot(start=200))
        with self.assertRaises(cases.EvidenceError):
            cases._result({"ok": True, "data": {}, "result": {}})

    def test_compare_reprojects_untrusted_capture_files_instead_of_copying_extra_fields(self):
        before = snapshot()
        after = deepcopy(snapshot(operations=[operation()], start=200))
        after["observations"]["resource_use"]["operations"][0]["target"] = {"path": "private-source-path"}
        after["observations"]["resource_use"]["operations"][0]["token"] = "private-token"
        report = cases.compare(before, after)
        self.assertNotIn("private-", json.dumps(report))
        self.assertEqual(cases._safe_error(RuntimeError("a" * 64)), "module_cases.observation_unavailable")

    def test_process_clock_and_case_mismatches_are_not_success(self):
        before = snapshot()
        for after in (snapshot(start=200, pid=9877), snapshot(start=99)):
            self.assertEqual(cases.compare(before, after)["comparison"], "incomparable_process_or_clock_window")
        with self.assertRaises(cases.EvidenceError):
            cases.compare(before, snapshot(case_id="local-files-media", start=200))

    def test_cli_keeps_existing_evidence_and_plan_needs_no_app(self):
        with TemporaryDirectory() as directory, patch.object(cases, "capture", return_value=snapshot()), patch("sys.stdout", new_callable=io.StringIO) as stdout:
            output = Path(directory) / "existing.json"
            output.write_text("original evidence", encoding="utf-8")
            result = cases.main(["capture", "--case", "resource-double-click", "--endpoint-file", "unused", "--output", str(output)])
            self.assertEqual(result, 1)
            self.assertEqual(output.read_text(encoding="utf-8"), "original evidence")
            self.assertNotIn(str(output), stdout.getvalue())
        for case_id in cases.CASES:
            plan = cases.plan(case_id)
            self.assertTrue(plan["capture_is_read_only"])
            self.assertIn("fabricated_view_entry_revision", plan["forbidden_shortcuts"])


if __name__ == "__main__":
    unittest.main()
