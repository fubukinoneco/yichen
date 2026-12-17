"""Real current kernel/sidecar preparation with synthetic HTTP and a native peer."""
import hashlib
import json
import threading

from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGatewayError

from core.yichen_llm_workbench.v2.measurements import MeasuredBudgetVector
from core.yichen_llm_workbench.v2.task_runtime_admission import root_admission_identity
from core.yichen_llm_workbench.v2.task_runtime_attachments import NATIVE_TASK_DRAFT_OPERATION
from core.yichen_llm_workbench.v2.task_tool_transport import NativeTaskToolLoan, PRIVATE_TOOL_REJECTED_BEFORE_ADOPTION
from tests.yichen_llm_workbench.v2.test_managed_runtime import _package_result
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call, _request, _Responder
from tests.yichen_llm_workbench.v2.test_task_tool_prepare import declaration
from tests.yichen_llm_workbench.v2.test_task_tool_transport import submit
from .current_kernel_fixture import current_kernel_fixture
from .test_current_task_flow import proposal_response, response, task_state


class PreparedNativePeer:
    def __init__(self, loan, target):
        self.loan, self.target = loan, target
        self.calls, self.executions = [], []
        self.result = None

    def request(self, **values):
        self.calls.append(values)
        assert values["parent_request_id"] == "llm-workbench-private-tools:" + self.loan.loan_id
        assert values["operation"] == "llm.workbench.private_tools.call"
        payload = values["payload"]
        assert payload["loan_id"] == self.loan.loan_id
        if payload["kind"] == "release":
            assert (payload["reason"], payload["root"] is None) in {
                ("retired", False), ("unadmitted", True)}
            return {"released": True, "loan_id": self.loan.loan_id}
        request = payload["request"]
        if request["operation"] != "execute":
            return {"state": "absent"} if self.result is None else self.result
        assert not self.executions
        self.executions.append(request)
        data = request["arguments"]["value"].encode("utf-8")
        self.target.write_bytes(data)
        result = _package_result(attempt_ref=request["attempt_ref"],
            authority_ref=self.loan.packages[0].binding.host_authority_ref)
        result = result.model_copy(update={"status": "succeeded", "disposition": "applied",
            "result": {"file_ref": "caller-owned:result", "relative_path": self.target.name,
                "sha256": hashlib.sha256(data).hexdigest(), "byte_length": len(data)},
            "cumulative_usage": MeasuredBudgetVector.known_zero(tool_cost_units=1, artifact_bytes=len(data))})
        self.result = {"state": "completed", "response": result.model_dump(mode="json"), "attachments": []}
        return self.result


def native_draft_declaration():
    draft = declaration()
    draft["packages"][0]["tools"][0]["host_operation"] = NATIVE_TASK_DRAFT_OPERATION
    return draft


def test_beichen_ordinary_and_native_draft_share_task_route_but_not_grants(tmp_path, monkeypatch):
    descriptor_ref = None
    ordinary_model_requests = []

    def respond(request):
        state = task_state(request)
        tools = {tool["descriptor_ref"] for tool in state["tools"]}
        if state["goal"] == "Ordinary delegated task":
            ordinary_model_requests.append(tools)
            assert descriptor_ref not in tools
        elif not state["history"]:
            assert descriptor_ref in tools
            return proposal_response({"kind": "progress", "proposal": {"summary": "Write the Task draft",
                "tool_call": {"descriptor_ref": descriptor_ref, "arguments": {"value": "isolated Task draft"}}}})
        return response("Original Beichen task completed.")

    scope = {"person_id": "person-a", "workspace_id": "workspace-a", "instance_id": "beichen-primary"}
    target = tmp_path / "caller-owned-beichen-draft.txt"
    with current_kernel_fixture(tmp_path / "kernel", monkeypatch, respond, sidecar_facade=True) as fixture:
        runtime = fixture.sidecar
        prepare = "beichen.llm_workbench.private_tools.prepare"
        operation = "beichen.llm_workbench.task.submit"
        assert _call(runtime, prepare, {"caller_scope": scope, "declaration": declaration()}).failure
        assert _call(runtime, prepare, {"caller_scope": {**scope, "instance_id": "other"},
            "declaration": native_draft_declaration()}).failure
        prepared = _call(runtime, prepare, {"caller_scope": scope, "declaration": native_draft_declaration()})
        assert prepared.failure is None, prepared.failure
        loan = NativeTaskToolLoan.model_validate_json(json.dumps({"loan_id": "native-beichen-draft",
            "declaration_sha256": prepared.completed["declaration_sha256"], "packages": prepared.completed["packages"]}))
        descriptor_ref = loan.packages[0].profiles[0].descriptor_ref
        peer = PreparedNativePeer(loan, target)
        runtime._host_gateway = peer
        caller = runtime._component_origin_authority.beichen_grant(scope)
        task = {**submit(caller, key="native-beichen-draft").model_dump(mode="json"),
            "external_task_ref": "beichen-task:native-beichen-draft"}
        value = loan.model_dump(mode="json")
        assert "image_delivery_bindings" not in value
        for wrong in ({"caller_scope": {**scope, "workspace_id": "other"}, "task": task, "tool_loan": value},
                      {"caller_scope": scope, "task": {**task, "external_task_ref": None}, "tool_loan": value},
                      {"caller_scope": scope, "task": task, "tool_loan": {**value, "declaration_sha256": "f" * 64}}):
            assert _call(runtime, operation, wrong).failure[0] == PRIVATE_TOOL_REJECTED_BEFORE_ADOPTION
        nested = _call(runtime, operation, {"caller_scope": scope, "task": {**task, "tool_loan": value}})
        assert nested.failure and not peer.calls and not fixture.kernel.coordinator.sessions()

        ordinary = {**task, "caller_idempotency_key": "ordinary-beichen", "external_task_ref": "beichen-task:ordinary",
            "goal": "Ordinary delegated task"}
        plain = _call(runtime, operation, {"caller_scope": scope, "task": ordinary})
        assert plain.failure is None and plain.completed["admitted"]
        admitted = _call(runtime, operation, {"caller_scope": scope, "task": task, "tool_loan": value})
        assert admitted.failure is None and admitted.completed["admitted"]
        assert set(admitted.completed) == set(plain.completed)
        for session in fixture.kernel.coordinator.sessions():
            assert session.done.wait(15)
            session.future.result(timeout=5)
            assert session.terminal_disposition.value == "completed", session.summary
        assert ordinary_model_requests and target.read_text(encoding="utf-8") == "isolated Task draft"
        assert len(peer.executions) == 1
        assert all(item["payload"]["root"]["external_task_ref"] == task["external_task_ref"] for item in peer.calls)
        assert runtime._private_tool_loans._released[loan.loan_id] == (caller, admitted.completed["execution_ref"])


def test_prepared_component_uses_the_original_sidecar_task_and_releases_only_an_unused_duplicate(
    tmp_path, monkeypatch,
):
    descriptor_ref = None

    def respond(request):
        state = task_state(request)
        if not state["history"]:
            assert descriptor_ref in {tool["descriptor_ref"] for tool in state["tools"]}
            return proposal_response({"kind": "progress", "proposal": {"summary": "Write caller output",
                "tool_call": {"descriptor_ref": descriptor_ref, "arguments": {"value": "caller-owned output"}}}})
        return response("Caller output completed.")

    target = tmp_path / "caller-owned-result.txt"
    scope = {"person_id": "person-a", "component_id": "component.test", "instance_id": "instance-a"}
    with current_kernel_fixture(tmp_path / "kernel", monkeypatch, respond, sidecar_facade=True) as fixture:
        prepared = _call(fixture.sidecar, "component.llm_workbench.private_tools.prepare",
            {"caller_scope": scope, "declaration": declaration()})
        assert prepared.failure is None and prepared.completed is not None
        assert fixture.calls == []
        loan = NativeTaskToolLoan.model_validate_json(json.dumps({"loan_id": "native-loan-a",
            "declaration_sha256": prepared.completed["declaration_sha256"],
            "packages": prepared.completed["packages"]}))
        descriptor_ref = loan.packages[0].profiles[0].descriptor_ref
        peer = PreparedNativePeer(loan, target)
        fixture.sidecar._host_gateway = peer
        caller = fixture.sidecar._component_origin_authority.grant(scope)
        task = submit(caller, key="prepared-production-task").model_dump(mode="json")
        admitted = _call(fixture.sidecar, "component.llm_workbench.task.submit",
            {"caller_scope": scope, "task": task, "tool_loan": loan.model_dump(mode="json")})
        assert admitted.failure is None and admitted.completed["admitted"]
        identity = root_admission_identity(caller, task_port_ref=task["task_port_ref"],
            caller_idempotency_key="prepared-production-task")
        root = fixture.kernel.coordinator.get(identity)
        assert root is not None
        assert root.done.wait(20)
        root.future.result(timeout=5)
        assert target.read_bytes() == b"caller-owned output"
        assert len(peer.executions) == 1
        assert loan.loan_id not in fixture.sidecar._private_tool_loans._active
        assert fixture.sidecar._private_tool_loans._released[loan.loan_id] == (caller, admitted.completed["execution_ref"])
        assert list(fixture.data_root.rglob(target.name)) == []
        assert len([call for call in peer.calls if call["payload"]["kind"] == "release"]) == 1
        results = [item.payload for item in fixture.kernel.journal.read(root.execution_id).events
            if item.location.kind == "tool_result"]
        assert len(results) == 1 and results[0]["payload"]["file_ref"] == "caller-owned:result"
        assert results[0]["measurement_provenance"][0]["authority_ref"] == loan.packages[0].binding.host_authority_ref

        duplicate = NativeTaskToolLoan.model_validate_json(json.dumps({
            **loan.model_dump(mode="json"), "loan_id": "native-loan-b"}))
        unused = PreparedNativePeer(duplicate, target)
        fixture.sidecar._host_gateway = unused
        repeated = _call(fixture.sidecar, "component.llm_workbench.task.submit",
            {"caller_scope": scope, "task": task, "tool_loan": duplicate.model_dump(mode="json")})
        assert repeated.failure is None
        assert repeated.completed["execution_ref"] == admitted.completed["execution_ref"]
        assert len(peer.executions) == 1 and unused.executions == []
        assert len(unused.calls) == 1
        assert unused.calls[0]["payload"] == {"kind": "release", "loan_id": "native-loan-b",
            "reason": "unadmitted", "root": None}
        assert target.read_bytes() == b"caller-owned output"


def test_private_retirement_retry_keeps_the_original_kernel_predicate_and_exact_caller(
    tmp_path, monkeypatch,
):
    finish = threading.Event()

    def respond(_):
        assert finish.wait(15), "release the original synthetic model"
        return response("No private execution was needed.")

    class BusyNativePeer:
        busy = True

        def __init__(self):
            self.calls = []

        def request(self, **values):
            payload = values["payload"]
            assert payload["kind"] == "release" and payload["reason"] == "retired"
            self.calls.append(payload)
            if self.busy:
                raise SidecarHostGatewayError("llm.workbench.private_tool.resource_operations_pending")
            return {"released": True, "loan_id": payload["loan_id"]}

    scope = {"person_id": "person-a", "component_id": "component.test", "instance_id": "instance-a"}
    with current_kernel_fixture(tmp_path / "kernel", monkeypatch, respond, sidecar_facade=True) as fixture:
        prepared = _call(fixture.sidecar, "component.llm_workbench.private_tools.prepare",
            {"caller_scope": scope, "declaration": declaration()})
        loan = NativeTaskToolLoan.model_validate_json(json.dumps({"loan_id": "retirement-loan-a",
            "declaration_sha256": prepared.completed["declaration_sha256"],
            "packages": prepared.completed["packages"]}))
        peer = BusyNativePeer()
        fixture.sidecar._host_gateway = peer
        caller = fixture.sidecar._component_origin_authority.grant(scope)
        task = submit(caller, key="private-retirement-retry").model_dump(mode="json")
        try:
            admitted = _call(fixture.sidecar, "component.llm_workbench.task.submit",
                {"caller_scope": scope, "task": task, "tool_loan": loan.model_dump(mode="json")})
            execution_ref = admitted.completed["execution_ref"]
            payload = {"caller_scope": scope, "loan_id": loan.loan_id, "execution_ref": execution_ref}
            operation = "component.llm_workbench.private_tools.retirement.reconcile"
            still_running = _call(fixture.sidecar, operation, payload)
            assert still_running.failure is None and still_running.completed["released"] is False
            assert peer.calls == [], "a maintenance request must not bypass original retirement"
            for wrong in [{**payload, "execution_ref": "task:" + "f" * 64},
                    {**payload, "loan_id": "other-loan"},
                    {**payload, "caller_scope": {**scope, "instance_id": "another-instance"}}]:
                assert _call(fixture.sidecar, operation, wrong).failure is not None
            finish.set()
            identity = root_admission_identity(caller, task_port_ref=task["task_port_ref"],
                caller_idempotency_key=task["caller_idempotency_key"])
            root = fixture.kernel.coordinator.get(identity)
            assert root.done.wait(15)
            root.future.result(timeout=5)
            assert peer.calls and root.execution_id in fixture.kernel._task_tool_attachments
            assert fixture.sidecar._private_tool_loans._active[loan.loan_id].released is False
            peer.busy = False
            retried = _call(fixture.sidecar, operation, payload)
            assert retried.failure is None and retried.completed == {"schema_version": "1.0",
                "loan_id": loan.loan_id, "execution_ref": execution_ref, "released": True}
            count = len(peer.calls)
            assert _call(fixture.sidecar, operation, payload).completed == retried.completed
            assert len(peer.calls) == count, "a known release receipt does not call cleanup again"
            assert not fixture.kernel._task_tool_attachments and not fixture.kernel._task_tool_overlays
            assert loan.loan_id not in fixture.sidecar._private_tool_loans._active
        finally:
            finish.set()


def test_private_cancel_notification_follows_the_real_receipt_and_does_not_mix_two_parents(
    tmp_path, monkeypatch,
):
    entered, finish = threading.Event(), threading.Event()
    descriptor_ref = None
    cancel_responder = _Responder()

    def respond(request):
        state = task_state(request)
        if not state["history"]:
            return proposal_response({"kind": "progress", "proposal": {"summary": "Use the original caller tool",
                "tool_call": {"descriptor_ref": descriptor_ref, "arguments": {"value": state["goal"]}}}})
        return response("Original caller completed.")

    class NativePeer:
        def __init__(self, loans):
            self.loans, self.calls = loans, []
            self.drop_cancel_ack = True

        def request(self, **values):
            payload = values["payload"]
            self.calls.append(payload)
            if payload["kind"] == "release":
                return {"released": True, "loan_id": payload["loan_id"]}
            if payload["kind"] == "cancelled":
                assert cancel_responder.completed is not None, "public cancellation must be delivered first"
                assert payload["loan_id"] == "cancel-parent-a"
                assert payload["root_cancelled"]
                assert payload["execution_ids"] == [payload["root"]["root_execution_id"]]
                if self.drop_cancel_ack:
                    self.drop_cancel_ack = False
                    raise SidecarHostGatewayError("lost_private_cancel_ack")
                return {"cancelled": True, "loan_id": payload["loan_id"]}
            tool = payload["request"]
            if tool["operation"] != "execute":
                return {"state": "absent"}
            if payload["loan_id"] == "cancel-parent-a":
                entered.set()
                assert finish.wait(15), "allow the original in-flight call to settle"
            package = self.loans[payload["loan_id"]].packages[0]
            result = _package_result(attempt_ref=tool["attempt_ref"], authority_ref=package.binding.host_authority_ref)
            return {"state": "completed", "response": result.model_dump(mode="json"), "attachments": []}

    with current_kernel_fixture(tmp_path / "kernel", monkeypatch, respond,
            sidecar_facade=True, runtime_concurrency=2) as fixture:
        scopes = [{"person_id": "person-a", "component_id": "component.test", "instance_id": instance}
            for instance in ("cancel-instance-a", "cancel-instance-b")]
        prepared = _call(fixture.sidecar, "component.llm_workbench.private_tools.prepare",
            {"caller_scope": scopes[0], "declaration": declaration()}).completed
        descriptor_ref = prepared["packages"][0]["profiles"][0]["descriptor_ref"]
        loans = {name: NativeTaskToolLoan.model_validate_json(json.dumps({"loan_id": name,
            "declaration_sha256": prepared["declaration_sha256"], "packages": prepared["packages"]}))
            for name in ("cancel-parent-a", "cancel-parent-b")}
        peer = NativePeer(loans)
        fixture.sidecar._host_gateway = peer
        roots, admitted = [], []
        try:
            for index, (scope, name) in enumerate(zip(scopes, loans, strict=True)):
                caller = fixture.sidecar._component_origin_authority.grant(scope)
                task = submit(caller, key=name).model_dump(mode="json")
                task["goal"] = name
                result = _call(fixture.sidecar, "component.llm_workbench.task.submit",
                    {"caller_scope": scope, "task": task, "tool_loan": loans[name].model_dump(mode="json")})
                assert result.failure is None and result.completed["admitted"]
                admitted.append(result.completed)
                roots.append(fixture.kernel.coordinator.get(root_admission_identity(caller,
                    task_port_ref=task["task_port_ref"], caller_idempotency_key=name)))
                if index == 0:
                    assert entered.wait(10)
            assert roots[1].done.wait(15)
            roots[1].future.result(timeout=5)
            assert not roots[0].done.is_set(), "the other parent completes while A alone waits"
            fixture.sidecar.handle(_request("component.llm_workbench.task.cancel", {
                "caller_scope": scopes[0], "task": {"schema_version": "2.0", "operation": "llm.task.cancel",
                    "caller_idempotency_key": "cancel-original-a", "execution_ref": admitted[0]["execution_ref"],
                    "reason": "cancel the first original parent"}}), cancel_responder, None)
            assert cancel_responder.failure is None
            assert cancel_responder.completed["disposition"] == "cancelling"
            assert fixture.sidecar._private_tool_loans._pending_cancellations
            observed = _call(fixture.sidecar, "component.llm_workbench.task.get", {"caller_scope": scopes[0],
                "task": {"schema_version": "2.0", "operation": "llm.task.get", "execution_ref": admitted[0]["execution_ref"]}})
            assert observed.failure is None
            assert not fixture.sidecar._private_tool_loans._pending_cancellations
            assert len([call for call in peer.calls if call["kind"] == "cancelled"]) == 2
            finish.set()
            assert roots[0].done.wait(15)
            roots[0].future.result(timeout=5)
            assert roots[0].terminal_disposition.value == "cancelled"
            assert roots[1].terminal_disposition.value == "completed"
            assert [call["loan_id"] for call in peer.calls if call["kind"] == "attempt"
                and call["request"]["operation"] == "execute"] == ["cancel-parent-a", "cancel-parent-b"]
        finally:
            finish.set()
