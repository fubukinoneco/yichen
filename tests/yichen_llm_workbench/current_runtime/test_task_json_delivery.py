"""Current kernel with a synthetic private native peer; no real provider or file loan."""
import threading

import pytest

from core.yichen_llm_workbench.v2.measurements import MeasuredBudgetVector
from core.yichen_llm_workbench.v2.task_tool_transport import (
    PRIVATE_TOOL_HOST_OPERATION,
    PRIVATE_TOOL_HOST_ROUTE_PREFIX,
    build_sidecar_task_tool_attachment,
)
from tests.yichen_llm_workbench.v2.test_managed_runtime import _package_result
from tests.yichen_llm_workbench.v2.test_task_tool_transport import native_loan, submit
from .current_kernel_fixture import current_kernel_fixture
from .test_current_task_flow import proposal_response, response, task_state
from .test_task_runtime_attachments import root_for


class PrivateJsonPeer:
    def __init__(self, declaration, *, outcome):
        self.declaration, self.outcome = declaration, outcome
        self.settled, self.calls, self.executions = threading.Event(), [], []
        self.file_result = {"file_ref": "caller-file:existing", "relative_path": "owned.bin", "revision": 1}

    def request(self, **values):
        self.calls.append(values)
        assert values["operation"] == PRIVATE_TOOL_HOST_OPERATION
        assert values["parent_request_id"] == PRIVATE_TOOL_HOST_ROUTE_PREFIX + self.declaration.loan_id
        payload = values["payload"]
        if payload["kind"] == "release":
            assert payload["reason"] == "retired" and payload["root"] is not None
            return {"released": True, "loan_id": self.declaration.loan_id}
        request = payload["request"]
        if request["operation"] == "query" and not self.executions:
            return {"state": "absent"}
        if request["operation"] == "execute":
            self.executions.append(request)
        elif self.outcome != "known" and not self.settled.is_set():
            return {"state": "absent"}
        result = _package_result(attempt_ref=request["attempt_ref"],
            authority_ref=self.declaration.packages[0].binding.host_authority_ref)
        changes = dict(status="failed", disposition="validation_failed", effect=False, effect_ref=None,
            result=self.file_result, cumulative_usage=MeasuredBudgetVector.known_zero(tool_cost_units=1))
        if self.outcome != "known" and not self.settled.is_set():
            changes.update(
                measurement_responsibility_receipt_ref=result.receipt_ref,
                cumulative_usage=MeasuredBudgetVector.unknown_all())
            if self.outcome == "business_unknown":
                changes.update(status="outcome_unknown", disposition="outcome_unknown", executed=None,
                    outcome_known=False, effect=None, responsibility_receipt_ref=result.receipt_ref)
        return {"state": "completed", "response": result.model_copy(update=changes).model_dump(mode="json"),
            "attachments": []}


@pytest.mark.parametrize("outcome", ["known", "business_unknown", "measurement_unknown"])
def test_json_only_private_loan_uses_current_kernel_and_keeps_unknown_until_real_settlement(
    tmp_path, monkeypatch, outcome,
):
    declaration = native_loan()
    descriptor_ref = declaration.packages[0].profiles[0].descriptor_ref
    peer = PrivateJsonPeer(declaration, outcome=outcome)
    unknown = outcome != "known"
    caller_file = tmp_path / "caller-owned" / "owned.bin"
    caller_file.parent.mkdir()
    caller_file.write_bytes(b"unshared caller-owned binary bytes")

    def respond(request):
        state = task_state(request)
        if not state["history"]:
            assert descriptor_ref in {item["descriptor_ref"] for item in state["tools"]}
            return proposal_response({"kind": "progress", "proposal": {"summary": "Use the borrowed caller tool.",
                "tool_call": {"descriptor_ref": descriptor_ref,
                    "arguments": {"base_revision": 1, "action": {"file_ref": "caller-file:existing"}}}}})
        return response("Caller tool result received.")

    with current_kernel_fixture(tmp_path / "kernel", monkeypatch, respond) as fixture:
        task = submit(fixture.task_grant, key="private-json")
        loan = build_sidecar_task_tool_attachment(gateway=peer, native_loan=declaration,
            caller=fixture.task_grant, request=task)
        admitted = fixture.host.dispatch_trusted_host_task(caller=fixture.task_grant,
            payload=task.model_dump(mode="json"), tool_attachment=loan)
        root = root_for(fixture, "private-json")
        try:
            assert root.done.wait(20)
            root.future.result(timeout=5)
            assert len(peer.executions) == 1
            assert peer.executions[0]["current_owner_epoch"] == root.owner.snapshot().version.owner_epoch
            assert peer.executions[0].get("effect_receipt_ref") is None
            assert caller_file.read_bytes() == b"unshared caller-owned binary bytes"
            results = [item.payload for item in fixture.kernel.journal.read(root.execution_id).events
                if item.location.kind == "tool_result"]
            assert len(results) == 1
            assert results[0]["payload"] == peer.file_result
            assert results[0]["result_ref"] == "result-" + peer.executions[0]["attempt_ref"]
            assert results[0]["receipt_ref"] == "receipt-" + peer.executions[0]["attempt_ref"]
            assert results[0]["measurement_provenance"][0]["authority_ref"] == declaration.packages[0].binding.host_authority_ref
            assert results[0]["outcome_known"] is (outcome != "business_unknown")
            assert results[0]["measurement_responsibility_receipt_ref"] == (results[0]["receipt_ref"] if unknown else None)
            assert results[0]["cumulative_usage"]["tool_cost_units"]["state"] == ("unknown" if unknown else "known")
            assert results[0]["error"]["details"]["disposition"] == (
                "outcome_unknown" if outcome == "business_unknown" else "validation_failed")
            attempts = [item for item in peer.calls if item["payload"]["kind"] == "attempt"]
            assert all(item["payload"]["root"] == {
                "root_execution_id": root.execution_id, "public_execution_ref": admitted.execution_ref,
                "external_task_ref": None,
            } for item in attempts)
            if unknown:
                assert root.owner.snapshot().open_attempt_count > 0
                assert not loan.released
                assert not fixture.kernel.release_retired_root_inputs(root)
                assert all(item["payload"]["kind"] != "release" for item in peer.calls)
                pulled = fixture.task.call({"schema_version": "2.0", "operation": "llm.task.terminal-report.pull",
                    "execution_ref": admitted.execution_ref, "limit": 1})
                original = pulled.reports[0]
                ack = fixture.task.call({"schema_version": "2.0", "operation": "llm.task.terminal-report.ack",
                    "caller_idempotency_key": "private-json-ack", "report_ref": pulled.reports[0].report_ref,
                    "disposition": "accepted"})
                assert ack.error is None and not loan.released
                peer.settled.set()
                with root.changed:
                    assert root.changed.wait_for(lambda: root.owner.snapshot().status.value == "retired", timeout=15)
                fixture.kernel.release_retired_root_inputs(root)
                assert root.report == original
                assert any(item["payload"]["request"]["operation"] == "reconcile"
                    for item in peer.calls if item["payload"]["kind"] == "attempt")
            assert loan.released
            assert len(peer.executions) == 1
            assert len([item for item in peer.calls if item["payload"]["kind"] == "release"]) == 1
        finally:
            peer.settled.set()
