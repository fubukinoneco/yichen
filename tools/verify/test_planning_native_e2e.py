"""Pure protocol/fence tests. These never establish real native acceptance."""

from __future__ import annotations

import ast
import contextlib
import copy
import importlib.util
import io
import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock


MODULE_PATH = Path(__file__).with_name("planning-native-e2e.py")
SPEC = importlib.util.spec_from_file_location("planning_native_e2e", MODULE_PATH)
assert SPEC is not None and SPEC.loader is not None
native = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(native)


def response(request, data=None, error_code=None):
    trace = {
        "trace_id": request["trace"]["trace_id"], "span_id": "2222222222222222",
        "parent_span_id": request["trace"]["span_id"],
    }
    outcome = {"status": "succeeded", "data": data if data is not None else {}}
    if error_code is not None:
        outcome = {"status": "failed", "error": {
            "code": error_code, "trace_id": trace["trace_id"], "category": "conflict",
            "message_key": "error." + error_code, "retryability": "after_condition",
            "severity": "warning", "current_revision": 3,
        }}
    return {"ok": True, "data": {
        "protocol_version": {"major": 0, "minor": 1}, "command_id": request["command_id"],
        "trace": trace, "outcome": outcome,
    }}


class FakeBridge:
    def __init__(self, handler=None):
        self.calls = []
        self.handler = handler or (lambda request: response(request))

    def _read_endpoint(self, path):
        return {"port": 1, "token": "a" * 64}

    def _request(self, endpoint, method, path, body=None):
        self.calls.append((method, path, body))
        return self.handler(body)


class FailureAssertions:
    def assert_failure(self, code, callable_value, *args, **kwargs):
        with self.assertRaises(native.ContractFailure) as captured:
            callable_value(*args, **kwargs)
        self.assertEqual(captured.exception.code, code)


class ProtocolTests(FailureAssertions, unittest.TestCase):
    def test_request_uses_complete_envelope_and_distinct_correlation_ids(self):
        first = native.command_envelope("planning.task.create", {"mutation_id": "m1", "title": "Test"})
        second = native.command_envelope("planning.task.create", first["payload"])
        self.assertEqual(first["protocol_version"], {"major": 0, "minor": 1})
        self.assertEqual(set(first), {"protocol_version", "trace", "command_id", "command", "payload"})
        self.assertRegex(first["trace"]["trace_id"], r"^[0-9a-f]{32}$")
        self.assertRegex(first["trace"]["span_id"], r"^[0-9a-f]{16}$")
        self.assertNotEqual(first["command_id"], second["command_id"])
        self.assertNotEqual(first["command_id"], first["payload"]["mutation_id"])
        self.assertNotEqual(first["trace"]["trace_id"], second["trace"]["trace_id"])
        first["payload"]["title"] = "Changed"
        self.assertEqual(second["payload"]["title"], "Test")

    def test_only_36_canonical_native_commands_are_eligible(self):
        self.assertEqual(len(native.READ_COMMANDS | native.WRITE_COMMANDS), 36)
        for command in ("yichen.planning.task.create", "planning.reminder.claim", "planning.finance.sql", "beichen.conversation.send"):
            self.assert_failure("planning_native.command_forbidden", native.command_envelope, command, {})

    def test_basic_root_request_uses_contract_kinds_filter(self):
        tree = ast.parse(MODULE_PATH.read_text(encoding="utf-8"))
        basic = next(node for node in ast.walk(tree) if isinstance(node, ast.FunctionDef) and node.name == "basic")
        calls = [
            node for node in ast.walk(basic)
            if isinstance(node, ast.Call) and len(node.args) >= 2
            and isinstance(node.args[0], ast.Constant) and node.args[0].value == "planning.items.list"
        ]
        self.assertEqual(len(calls), 1)
        payload = ast.literal_eval(calls[0].args[1])
        self.assertEqual(payload, {
            "page": {"limit": 100},
            "filters": {"kinds": ["task"], "archive": "active", "roots_only": True},
        })

    def test_task_rejections_use_verified_domain_error_codes(self):
        tree = ast.parse(MODULE_PATH.read_text(encoding="utf-8"))
        acceptance = next(node for node in ast.walk(tree) if isinstance(node, ast.ClassDef) and node.name == "Acceptance")
        actual = {
            node.args[2].value: (node.args[0].value, node.args[3].value)
            for node in ast.walk(acceptance)
            if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute) and node.func.attr == "reject"
            and len(node.args) >= 4 and isinstance(node.args[2], ast.Constant)
            and isinstance(node.args[2].value, str)
            and (node.args[2].value.startswith("task.") or node.args[2].value == "repeat.event_not_checkable")
        }
        expected = {
            "task.parent_not_directly_checkable": ("planning.task.complete", "planning.state_conflict"),
            "task.stale": ("planning.task.update", "planning.revision_conflict"),
            "task.cycle_rejected": ("planning.task.update", "planning.request_invalid"),
            "repeat.event_not_checkable": ("planning.task.complete", "planning.item_kind_mismatch"),
        }
        self.assertEqual(actual, expected)
        for name, (command, code) in expected.items():
            with self.subTest(rejection=name):
                records = []
                client = native.NativeClient(FakeBridge(lambda request: response(request, error_code=code)), Path("endpoint.json"), records)
                error = client.call(command, {}, expected_error=actual[name][1])
                self.assertEqual(error["code"], code)
                self.assertEqual(records[0]["error_code"], code)

    def test_native_client_reuses_discovered_bridge_interface_and_post_body(self):
        bridge = FakeBridge(lambda request: response(request, {"receipt": None}))
        records = []
        client = native.NativeClient(bridge, Path("endpoint.json"), records)
        self.assertEqual(client.call("planning.operation.get", {"mutation_id": "m1"}), {"receipt": None})
        self.assertEqual(bridge.calls[0][:2], ("POST", "/api/agent/v1/planning/command"))
        body = bridge.calls[0][2]
        self.assertEqual(body["command"], "planning.operation.get")
        self.assertEqual(body["payload"], {"mutation_id": "m1"})
        self.assertEqual(records[0]["command_id"], body["command_id"])
        self.assertEqual(records[0]["status"], "succeeded")
        self.assertNotIn("a" * 64, json.dumps(records))
        self.assertNotIn("token", json.dumps(records))

    def test_http_wrapper_cannot_be_confused_with_typed_envelope(self):
        request = native.command_envelope("planning.item.get", {"item_id": "item1"})
        good = response(request)
        for value in (good["data"], {"ok": True, "result": good["data"]}, {"ok": True, "data": good["data"], "error": {}}):
            self.assert_failure("planning_native.http_wrapper_invalid", native.unwrap_response, value, request)

    def test_response_version_command_and_child_trace_are_correlated(self):
        request = native.command_envelope("planning.item.get", {"item_id": "item1"})
        cases = [
            ("planning_native.response_version_mismatch", "protocol_version", {"major": False, "minor": 1}),
            ("planning_native.response_version_mismatch", "protocol_version", {"major": 0, "minor": 2}),
            ("planning_native.response_command_mismatch", "command_id", "wrong-command"),
            ("planning_native.response_trace_invalid", "trace", {"trace_id": "0" * 32, "span_id": "2" * 16}),
            ("planning_native.response_trace_mismatch", "trace", {"trace_id": request["trace"]["trace_id"], "span_id": "2" * 16, "parent_span_id": "3" * 16}),
        ]
        for code, field, replacement in cases:
            value = response(request)
            value["data"][field] = replacement
            self.assert_failure(code, native.unwrap_response, value, request)

    def test_failed_outcome_preserves_safe_code_revision_and_error_trace(self):
        bridge = FakeBridge(lambda request: response(request, error_code="planning.revision_conflict"))
        records = []
        client = native.NativeClient(bridge, Path("endpoint.json"), records)
        error = client.call("planning.task.complete", {}, expected_error="planning.revision_conflict")
        self.assertEqual(error["current_revision"], 3)
        self.assertEqual(records[0]["error_code"], "planning.revision_conflict")
        request = native.command_envelope("planning.task.complete", {})
        invalid = response(request, error_code="planning.revision_conflict")
        invalid["data"]["outcome"]["error"]["trace_id"] = "f" * 32
        self.assert_failure("planning_native.error_trace_mismatch", native.unwrap_response, invalid, request)

    def test_native_kind_and_reference_errors_preserve_safe_classification(self):
        for code in ("planning.item_kind_mismatch", "planning.reference_not_found", "planning.reference_archived"):
            with self.subTest(code=code):
                records = []
                bridge = FakeBridge(lambda request: response(request, error_code=code))
                client = native.NativeClient(bridge, Path("endpoint.json"), records)
                error = client.call("planning.task.complete", {}, expected_error=code)
                self.assertEqual(error["code"], code)
                self.assertEqual(records[0]["error_code"], code)
                self.assertEqual(native.safe_evidence({"error_code": code}), {"error_code": code})
                self.assertEqual(native.safe_code(code + ":private-detail"), "planning_native.server_error_unclassified")
        self.assertEqual(native.safe_code("planning.kind_mismatch"), "planning_native.server_error_unclassified")

    def test_malformed_or_unexpected_outcome_is_not_accepted(self):
        request = native.command_envelope("planning.inspect", {})
        for outcome in ({"status": "completed", "data": {}}, {"status": "succeeded", "data": [], "error": {}}, {"status": "failed", "error": {"code": "planning.request_invalid"}}):
            value = response(request)
            value["data"]["outcome"] = outcome
            with self.assertRaises(native.ContractFailure):
                native.unwrap_response(value, request)
        client = native.NativeClient(FakeBridge(), Path("endpoint.json"), [])
        self.assert_failure("planning_native.expected_rejection_missing", client.call, "planning.task.create", {}, expected_error="planning.request_invalid")

    def test_verify_phase_cannot_issue_mutations_even_from_a_modified_state(self):
        bridge = FakeBridge()
        client = native.NativeClient(bridge, Path("endpoint.json"), [], read_only=True)
        self.assert_failure("planning_native.persistence_write_forbidden", client.call, "planning.task.create", {})
        self.assertEqual(bridge.calls, [])

    def test_safe_failure_projection_never_logs_arbitrary_messages_or_bearers(self):
        private = "never-print-this-token-or-credential"
        error = RuntimeError(private)
        self.assertEqual(native.safe_code(str(error)), "planning_native.server_error_unclassified")
        self.assertNotIn(private, json.dumps(native.safe_diagnostic(error)))
        values = native.safe_evidence({"change_cursor": private, "current_revision": private, "currencies": [private, "USD"], "error_code": private})
        self.assertNotIn(private, json.dumps(values))
        self.assertEqual(values["currencies"], ["USD"])
        client = native.NativeClient(FakeBridge(lambda request: response(request, {"receipt": {"token": private}})), Path("endpoint.json"), [])
        self.assert_failure("planning_native.response_sensitive_field", client.call, "planning.operation.get", {})

    def test_uncertain_mutation_does_not_retry_or_generate_a_new_key(self):
        calls = []

        class Client:
            def call(self, command, payload):
                calls.append((command, copy.deepcopy(payload)))
                if command == "planning.task.create":
                    raise native.ContractFailure("agent.request_timeout")
                return {"receipt": None}

        state = {"run_id": "1" * 32, "attempts": [], "receipts": []}
        report = {"assertions": []}
        acceptance = native.Acceptance(Client(), Path("unused.json"), state, report)
        with mock.patch.object(acceptance, "checkpoint"):
            self.assert_failure("agent.request_timeout", acceptance.write, "planning.task.create", {"title": "Test"}, "uncertain.create", ["T01"])
        self.assertEqual([value[0] for value in calls], ["planning.task.create", "planning.operation.get"])
        self.assertEqual(calls[0][1]["mutation_id"], calls[1][1]["mutation_id"])
        self.assertEqual(len(state["attempts"]), 1)
        self.assertEqual(state["attempts"][0]["status"], "failed_or_uncertain")

    def test_persistence_requires_a_prepared_run_and_another_native_pid(self):
        bridge = FakeBridge()
        client = native.NativeClient(bridge, Path("endpoint.json"), [], read_only=True)
        state = {"status": "prepared", "prepare_pid": 17, "snapshots": []}
        report = {"assertions": []}
        acceptance = native.Acceptance(client, Path("unused.json"), state, report)
        self.assert_failure("planning_native.assertion_failed.persist.new_native_process", acceptance.verify_persistence, {"pid": 17})
        self.assertEqual(bridge.calls, [])
        state["status"] = "running"
        self.assert_failure("planning_native.assertion_failed.persist.prepared_state", acceptance.verify_persistence, {"pid": 18})

    def test_coverage_explicitly_reports_partial_native_evidence(self):
        report = {"status": "prepared_awaiting_external_restart", "phase": "prepare", "report_path": "report.json", "requests": [], "assertions": [{"acceptance_ids": ["T03"], "status": "pass"}]}
        native.report_summary(report)
        self.assertEqual(report["acceptance_coverage"]["T03"]["status"], "partial_native_evidence")
        self.assertNotIn("N04", report["acceptance_coverage"])

    def test_removed_reminder_commands_are_not_eligible(self):
        for suffix in ("create", "update", "list", "dismiss", "snooze", "missed.ack", "claim"):
            command = "planning.reminder." + suffix
            self.assertNotIn(command, native.READ_COMMANDS | native.WRITE_COMMANDS)
            self.assertNotIn(command, native.SNAPSHOT_KEYS)
            self.assert_failure("planning_native.command_forbidden", native.command_envelope, command, {})

    def test_removed_alarm_phases_are_rejected_before_candidate_access(self):
        self.assertEqual(native.phase_state_mode("prepare"), native.phase_state_mode("verify-persistence"))
        for phase in ("live-reminder", "prepare-missed", "verify-missed"):
            with self.assertRaises(KeyError):
                native.phase_state_mode(phase)
            with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as captured:
                native.main([phase, "--data-root", "unused", "--state", "unused.json", "--report", "unused-report.json"])
            self.assertEqual(captured.exception.code, 2)


class FenceTests(FailureAssertions, unittest.TestCase):
    def setUp(self):
        temporary_root = native.PROJECT_ROOT / ".tmp"
        temporary_root.mkdir(exist_ok=True)
        self.temporary = tempfile.TemporaryDirectory(prefix="planning-native-protocol-", dir=temporary_root)
        self.addCleanup(self.temporary.cleanup)
        self.project = Path(self.temporary.name)
        self.candidate = self.project / "build" / "planning-protocol-only"
        self.data = self.candidate / "data"
        self.endpoint = self.data / "system" / "agent-bridge" / "endpoint.json"
        self.endpoint.parent.mkdir(parents=True)
        self.endpoint.write_text("{}", encoding="utf-8")
        self.marker = self.candidate / "LOCAL-TEST.txt"
        self.marker.write_text("Protocol fixture, not candidate evidence.\n", encoding="utf-8")
        self.manifest = self.candidate / "yichen-release-manifest.json"
        self.manifest.write_text(json.dumps({"distribution": "portable-test-candidate", "temporary_auth_bypass_capable": True}), encoding="utf-8")

    def test_candidate_root_is_explicit_and_never_searches_formal_locations(self):
        self.assertEqual(native.require_candidate(self.data, self.project), (self.data, self.endpoint))
        self.assert_failure("planning_native.candidate_path_forbidden", native.require_candidate, self.project / "runtime_state", self.project)
        self.assert_failure("planning_native.candidate_path_forbidden", native.require_candidate, self.project / "build" / "yichen-official" / "data", self.project)
        self.assert_failure("planning_native.candidate_path_forbidden", native.require_candidate, self.project / "build" / "planning-protocol-only" / "other", self.project)

    def test_candidate_requires_local_test_manifest_marker_and_its_endpoint(self):
        self.marker.unlink()
        self.assert_failure("planning_native.local_test_marker_missing", native.require_candidate, self.data, self.project)
        self.marker.write_text("Protocol fixture\n", encoding="utf-8")
        self.manifest.write_text(json.dumps({"distribution": "official", "temporary_auth_bypass_capable": False}), encoding="utf-8")
        self.assert_failure("planning_native.candidate_profile_forbidden", native.require_candidate, self.data, self.project)
        self.manifest.write_text(json.dumps({"distribution": "portable-test-candidate", "temporary_auth_bypass_capable": True}), encoding="utf-8")
        self.endpoint.unlink()
        self.assert_failure("planning_native.endpoint_link_or_missing", native.require_candidate, self.data, self.project)

    def test_links_are_rejected_before_bridge_credentials_are_read(self):
        original = native.is_link
        with mock.patch.object(native, "is_link", side_effect=lambda path: path == self.endpoint or original(path)):
            self.assert_failure("planning_native.endpoint_link_or_missing", native.require_candidate, self.data, self.project)
        with mock.patch.object(native, "is_link", side_effect=lambda path: path == self.data or original(path)):
            self.assert_failure("planning_native.candidate_link_or_missing", native.require_candidate, self.data, self.project)

    def test_reports_and_checkpoints_must_stay_outside_candidate_data(self):
        allowed = self.project / ".var" / "planning" / "report.json"
        self.assertEqual(native.require_evidence_path(allowed, self.project), allowed)
        for path in (self.data / "report.json", self.project / "build" / "report.json", self.project.parent / "report.json"):
            self.assert_failure("planning_native.evidence_path_forbidden", native.require_evidence_path, path, self.project)
        self.assert_failure("planning_native.evidence_json_required", native.require_evidence_path, self.project / ".tmp" / "report.txt", self.project)

    def test_directory_binding_uses_real_filesystem_identity(self):
        self.assertTrue(native.same_directory_identity(self.data, self.data))
        other = self.project / "different-directory"
        other.mkdir()
        self.assertFalse(native.same_directory_identity(other, self.data))
        self.assertFalse(native.same_directory_identity(self.project / "missing", self.data))
        self.assertFalse(native.same_directory_identity(self.endpoint, self.data))

    @unittest.skipUnless(os.name == "nt", "Windows verbatim paths require Windows")
    def test_windows_verbatim_status_path_binds_to_the_same_directory(self):
        verbatim = Path("\\\\?\\" + str(self.data.resolve()))
        self.assertTrue(native.same_directory_identity(verbatim, self.data))
        self.assertNotEqual(native.normalized_path(verbatim), native.normalized_path(self.data))
        other = self.project / "different-directory"
        other.mkdir()
        self.assertFalse(native.same_directory_identity(Path("\\\\?\\" + str(other.resolve())), self.data))

    def test_identity_errors_never_fall_back_to_equal_path_text(self):
        with mock.patch.object(Path, "samefile", side_effect=PermissionError("blocked")):
            self.assertFalse(native.same_directory_identity(self.data, self.data))
        with mock.patch.object(Path, "samefile", return_value=False):
            self.assertFalse(native.same_directory_identity(self.data, self.data))
        with mock.patch.object(Path, "is_dir", side_effect=OSError("blocked")):
            self.assertFalse(native.same_directory_identity(self.data, self.data))

    def test_native_status_root_mismatch_fails_before_any_planning_command(self):
        report_path = native.PROJECT_ROOT / ".tmp" / self.project.name / "status-failure.json"
        state_path = native.PROJECT_ROOT / ".tmp" / self.project.name / "state.json"
        bridge = FakeBridge(lambda request: {"ok": True, "data": {"pid": 17, "data_root": str(self.project / "do-not-read-this-formal-root")}})
        with mock.patch.object(native, "require_candidate", return_value=(self.data, self.endpoint)), mock.patch.object(native, "load_bridge", return_value=bridge), contextlib.redirect_stdout(io.StringIO()) as output:
            code = native.main(["prepare", "--data-root", str(self.data), "--state", str(state_path), "--report", str(report_path)])
        self.assertEqual(code, 1)
        self.assertEqual(json.loads(output.getvalue())["error_code"], "planning_native.status_data_root_mismatch")
        self.assertEqual([value[:2] for value in bridge.calls], [("GET", "/api/agent/v1/status")])
        self.assertFalse(state_path.exists())
        self.assertNotIn("token", report_path.read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()
